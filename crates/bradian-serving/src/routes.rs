//! HTTP routes under `/api/analytics/v1`.

use std::sync::atomic::{AtomicU64, Ordering};

use axum::extract::{Path, State};
use axum::middleware;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use bradian_core::{BradianResult, Value};
use bradian_planner::dsl::QueryRequest;
use bradian_planner::plan::{LogicalPlan, PlanContext, PlanOptions};
use bradian_planner::runner::QueryExecutor;
use bradian_runtime::budget::ExecContext;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::ApiErrorResponse;
use crate::state::{QueryHistoryEntry, SharedState};

/// ADR 0473 — typed JSON 400 body on query-
/// string deserialize failure. axum's built-in
/// `Query` extractor returns plain text on
/// rejection; `TypedQuery` wraps the same
/// `serde_urlencoded` parse but maps errors
/// into our typed `ApiErrorResponse` envelope
/// so callers see a `{code, message}` body
/// matching every other 4xx path.
pub struct TypedQuery<T>(pub T);

#[axum::async_trait]
impl<T, S> axum::extract::FromRequestParts<S> for TypedQuery<T>
where
    T: serde::de::DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiErrorResponse;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        let query = parts.uri.query().unwrap_or("");
        match serde_urlencoded::from_str::<T>(query) {
            Ok(value) => Ok(Self(value)),
            Err(err) => {
                // ADR 0476 — did-you-mean on
                // unknown-field 400s. Parse the
                // serde error to extract the
                // unknown field + its "expected
                // one of" list, compute the
                // nearest edit-distance match
                // and append a hint.
                let raw = err.to_string();
                let message = match suggest_field_hint(&raw) {
                    Some(hint) => format!("invalid query string: {raw} (did you mean `{hint}`?)"),
                    None => format!("invalid query string: {raw}"),
                };
                Err(ApiErrorResponse {
                    status: StatusCode::BAD_REQUEST,
                    body: crate::error::ApiError::new("bad_request", message),
                })
            }
        }
    }
}

/// ADR 0476 — parse a serde-deny-unknown
/// error message and compute a did-you-mean
/// suggestion.
///
/// Expected shape:
/// ```text
/// unknown field `princpal`, expected one of
///   `limit`, `principal`, `action`, ...
/// ```
///
/// Returns the closest expected field to
/// the unknown, by case-insensitive
/// Levenshtein distance ≤ 2. Returns `None`
/// when the message isn't the deny-unknown
/// shape or no field is close enough.
fn suggest_field_hint(err: &str) -> Option<String> {
    let unknown = backtick_after(err, "unknown field")?;
    let expected_raw = after(err, "expected one of")?;
    let expected: Vec<String> = expected_raw.split(',')
        .filter_map(|chunk| {
            let s = chunk.trim();
            let s = s.strip_prefix('`').unwrap_or(s);
            let s = s.strip_suffix('`').unwrap_or(s);
            if s.is_empty() { None } else { Some(s.to_string()) }
        })
        .collect();
    let unknown_lc = unknown.to_lowercase();
    expected.iter()
        .filter_map(|cand| {
            let d = levenshtein(&unknown_lc, &cand.to_lowercase());
            if d <= 2 { Some((d, cand.clone())) } else { None }
        })
        .min_by_key(|(d, _)| *d)
        .map(|(_, c)| c)
}

/// Return the backticked token right after
/// `needle` in `haystack`. `None` if the
/// needle isn't present or no backtick pair
/// follows.
fn backtick_after(haystack: &str, needle: &str) -> Option<String> {
    let rest = haystack.split_once(needle)?.1;
    let after_tick = rest.split_once('`')?.1;
    let (field, _) = after_tick.split_once('`')?;
    Some(field.to_string())
}

/// Return everything in `haystack` after
/// `needle`. `None` if the needle isn't
/// present.
fn after<'a>(haystack: &'a str, needle: &str) -> Option<&'a str> {
    haystack.split_once(needle).map(|(_, rest)| rest)
}

/// Classic Levenshtein edit distance.
/// Short strings (≤ 32 chars each);
/// the allocation is bounded.
fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() { return b.len(); }
    if b.is_empty() { return a.len(); }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr: Vec<usize> = vec![0; b.len() + 1];
    for (i, ac) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, bc) in b.iter().enumerate() {
            let cost = if ac == bc { 0 } else { 1 };
            curr[j + 1] = (curr[j] + 1)              // insert
                .min(prev[j + 1] + 1)                // delete
                .min(prev[j] + cost);                // sub
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

static QUERY_SEQ: AtomicU64 = AtomicU64::new(1);

/// Canonical API router. Mounts the DAP analytical endpoints plus the DHIS2
/// compatibility routes. Add the admin UI with [`router_with_static_ui`].
pub fn router(state: SharedState) -> Router {
    api_router(state)
}

pub fn api_router(state: SharedState) -> Router {
    Router::new()
        .route("/api/analytics/v1/engine/health", get(engine_health))
        .route("/api/analytics/v1/catalog", get(catalog_summary))
        .route("/api/analytics/v1/freshness", post(freshness))
        .route("/api/analytics/v1/query", post(run_query))
        .route("/api/analytics/v1/query/explain", post(explain_query))
        .route("/api/analytics/v1/drilldown", post(drilldown))
        .route("/api/analytics/v1/ingest", post(ingest_batch))
        .route("/api/analytics/v1/data-products", get(list_data_products).post(register_data_product))
        .route("/api/analytics/v1/data-products/:id", get(get_data_product).delete(delete_data_product))
        .route("/api/analytics/v1/jobs", get(list_jobs).post(submit_async_query))
        .route("/api/analytics/v1/jobs/:id", get(get_job))
        .route("/api/analytics/v1/jobs/:id/cancel", post(cancel_job))
        // ADR 0387 — tail the audit JSONL. Admin-only
        // read; limited to a bounded `limit` so an
        // operator can't accidentally page in a 10 GB
        // log.
        .route("/api/analytics/v1/audit/tail", get(audit_tail))
        // ADR 0393 — browser-reachable Bradian SQL
        // execution. Routes through the shared
        // `SqlEngine` the wire protocol uses; the typed
        // response mirrors `WireMessage::RowSet /
        // Command / ErrorMsg` as JSON.
        .route("/api/wire/v1/execute", post(wire_execute))
        // ADR 0394 — cancel an in-flight execute by the
        // request_id the client supplied on the Execute
        // POST. Admin-only (bootstrap-admin bearer);
        // the scan aborts at the next row-metering
        // checkpoint.
        .route("/api/wire/v1/cancel", post(wire_cancel))
        // ADR 0395 — stream the response as NDJSON
        // frames so a browser sees the header + first
        // rows before the scan serializes in full.
        // Memory-pressure + cancel-in-flight +
        // deadline + audit all plumb identically to
        // /execute; only the response transport
        // differs.
        .route("/api/wire/v1/stream", post(wire_stream))
        .merge(crate::dhis2_compat::dhis2_routes())
        // Protect every analytical and DHIS2 endpoint before applying the public health route.
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::auth::require_bootstrap_admin,
        ))
        .route("/healthz", get(healthz))
        // ADR 0169 — Prometheus scrape endpoint. Public by
        // convention; renders ADR 0125 text format. Follow-up
        // ADR can gate behind a scrape-token header when the
        // network identity story lands.
        .route("/metrics", get(metrics_endpoint))
        .with_state(state)
}

async fn metrics_endpoint(State(state): State<SharedState>) -> impl IntoResponse {
    // ADR 0386 — concatenate the analytical registry's
    // Prometheus exposition with the wire-server's
    // exposition when one is attached. A blank line
    // between the two bodies keeps scraper parsers
    // happy. Content-Type is the same for both halves.
    let mut body = state.metrics.render_prometheus();
    if let Some(wire) = state.wire_server.read().as_ref() {
        if !body.is_empty() && !body.ends_with('\n') {
            body.push('\n');
        }
        body.push_str(&wire.stats_prometheus());
    }
    // ADR 0424 — append the SPIFFE rejection
    // counter. Independent of the wire-server
    // exposition because the counter lives on the
    // HTTP auth middleware, not the TCP wire.
    if !body.is_empty() && !body.ends_with('\n') {
        body.push('\n');
    }
    let spiffe_rejected = state.spiffe_rejected_total
        .load(std::sync::atomic::Ordering::SeqCst);
    body.push_str(&format!(
        "# HELP bradian_spiffe_rejected_total requests rejected by the ADR 0422 SPIFFE strict-mode gate\n\
         # TYPE bradian_spiffe_rejected_total counter\n\
         bradian_spiffe_rejected_total {spiffe_rejected}\n"));
    // ADR 0425 — fail-soft suppression counter.
    // Independent from the rejection counter so
    // operators can compare the two to gauge how
    // much pressure they'd absorb if they flipped
    // to strict mode (ADR 0422).
    let spiffe_suppressed = state.spiffe_suppressed_total
        .load(std::sync::atomic::Ordering::SeqCst);
    body.push_str(&format!(
        "# HELP bradian_spiffe_suppressed_total URIs dropped by the ADR 0418 fail-soft trust-domain gate (request still served)\n\
         # TYPE bradian_spiffe_suppressed_total counter\n\
         bradian_spiffe_suppressed_total {spiffe_suppressed}\n"));
    // ADR 0441 — bearer/role counters. Mirror of
    // the SPIFFE counters above so dashboards can
    // compare the three auth-rejection paths side
    // by side.
    let bearer_unauthorized = state.bearer_unauthorized_total
        .load(std::sync::atomic::Ordering::SeqCst);
    body.push_str(&format!(
        "# HELP bradian_bearer_unauthorized_total ADR 0440 401 responses (missing or invalid bearer)\n\
         # TYPE bradian_bearer_unauthorized_total counter\n\
         bradian_bearer_unauthorized_total {bearer_unauthorized}\n"));
    // ADR 0459 — sub-counters splitting the
    // aggregate. missing + invalid =
    // bearer_unauthorized_total (invariant).
    let bearer_missing = state.bearer_unauthorized_missing_total
        .load(std::sync::atomic::Ordering::SeqCst);
    body.push_str(&format!(
        "# HELP bradian_bearer_unauthorized_missing_total ADR 0459 slice of _total: no Authorization header\n\
         # TYPE bradian_bearer_unauthorized_missing_total counter\n\
         bradian_bearer_unauthorized_missing_total {bearer_missing}\n"));
    let bearer_invalid = state.bearer_unauthorized_invalid_total
        .load(std::sync::atomic::Ordering::SeqCst);
    body.push_str(&format!(
        "# HELP bradian_bearer_unauthorized_invalid_total ADR 0459 slice of _total: wrong token\n\
         # TYPE bradian_bearer_unauthorized_invalid_total counter\n\
         bradian_bearer_unauthorized_invalid_total {bearer_invalid}\n"));
    let forbidden_non_admin = state.forbidden_non_admin_total
        .load(std::sync::atomic::Ordering::SeqCst);
    body.push_str(&format!(
        "# HELP bradian_forbidden_non_admin_total ADR 0440 403 responses for principals with a non-admin role\n\
         # TYPE bradian_forbidden_non_admin_total counter\n\
         bradian_forbidden_non_admin_total {forbidden_non_admin}\n"));
    // ADR 0460 — counter for the ADR 0453
    // match-any-SAN fallback. High rate =
    // proxy is consistently putting a
    // non-trusted SAN first.
    let spiffe_rewrote = state.spiffe_rewrote_principal_uri_total
        .load(std::sync::atomic::Ordering::SeqCst);
    body.push_str(&format!(
        "# HELP bradian_spiffe_rewrote_principal_uri_total ADR 0453 match-any fallback rewrites of principal_uri from primary to secondary SAN\n\
         # TYPE bradian_spiffe_rewrote_principal_uri_total counter\n\
         bradian_spiffe_rewrote_principal_uri_total {spiffe_rewrote}\n"));
    // ADR 0464 — slice of spiffe_rejected_total:
    // 403s specifically for ADR 0463 fail-closed
    // empty allow-list.
    let spiffe_empty = state.spiffe_allow_list_empty_total
        .load(std::sync::atomic::Ordering::SeqCst);
    body.push_str(&format!(
        "# HELP bradian_spiffe_allow_list_empty_total ADR 0463 fail-closed rejections (URI forwarded, allow-list empty); slice of _rejected_total\n\
         # TYPE bradian_spiffe_allow_list_empty_total counter\n\
         bradian_spiffe_allow_list_empty_total {spiffe_empty}\n"));
    // ADR 0465 — strict-mode slice of
    // spiffe_rejected_total. Completes the
    // partition: strict + empty = aggregate.
    let spiffe_strict = state.spiffe_rejected_strict_total
        .load(std::sync::atomic::Ordering::SeqCst);
    body.push_str(&format!(
        "# HELP bradian_spiffe_rejected_strict_total ADR 0422 strict-mode rejections (URI didn't match configured allow-list); slice of _rejected_total\n\
         # TYPE bradian_spiffe_rejected_strict_total counter\n\
         bradian_spiffe_rejected_strict_total {spiffe_strict}\n"));
    // ADR 0477 — observability for the
    // /audit/tail endpoint itself. Lets
    // operators detect dashboard hot-looping
    // or SIEM over-pull before the audit log
    // becomes the hot spot.
    let audit_tail_requests = state.audit_tail_requests_total
        .load(std::sync::atomic::Ordering::SeqCst);
    body.push_str(&format!(
        "# HELP bradian_audit_tail_requests_total ADR 0477 count of /audit/tail GETs (every call, including 0-entry returns)\n\
         # TYPE bradian_audit_tail_requests_total counter\n\
         bradian_audit_tail_requests_total {audit_tail_requests}\n"));
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, crate::wire::PROMETHEUS_CONTENT_TYPE)],
        body,
    )
}

/// ADR 0387 + 0388 — query string for the audit-tail
/// route. `limit` is clamped to `[1, 1000]`; the three
/// optional filters narrow the window server-side so
/// the response always contains at most `limit`
/// matching rows (not `limit` raw lines of which
/// most get discarded).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditTailParams {
    pub limit: Option<usize>,
    /// ADR 0388 — exact-match principal filter.
    pub principal: Option<String>,
    /// ADR 0470 — comma-separated principal
    /// union. Lets operators pull activity
    /// for a short list of identities
    /// (`principal_in=alice,bob,carol`)
    /// without multiple tail calls.
    /// Preserves single-value `principal`
    /// for one-shot queries.
    pub principal_in: Option<String>,
    /// ADR 0471 — symmetric negation of
    /// `principal_in`. EXCLUDES entries
    /// whose `principal_id` is in the set.
    /// Every audit entry has a
    /// principal_id, so no absence-is-pass
    /// case.
    pub principal_not_in: Option<String>,
    /// ADR 0388 — exact-match action filter
    /// (`execute_rows`, `session_cancel`, etc.).
    pub action: Option<String>,
    /// ADR 0468 — comma-separated action
    /// union. Lets operators pull all
    /// SPIFFE audit entries at once
    /// (`action_in=spiffe_rejected,spiffe_suppressed`)
    /// or every cancellation
    /// (`action_in=session_cancel,execute_error`).
    /// Preserves the ADR 0388 exact-match
    /// `action` for single-value queries.
    pub action_in: Option<String>,
    /// ADR 0469 — symmetric negation of
    /// `action_in`. EXCLUDES entries whose
    /// action is in the configured set.
    /// Every entry has an action field, so
    /// there's no absence-is-pass case —
    /// the filter either matches and
    /// excludes, or doesn't match and keeps.
    pub action_not_in: Option<String>,
    /// ADR 0388 — keep only entries whose
    /// `timestamp_ms >= since_ms`.
    pub since_ms: Option<i64>,
    /// ADR 0396 — backward cursor for "load older".
    /// Keep only entries whose `timestamp_ms <
    /// before_ms` (strictly less than, so the cursor
    /// can be the oldest `timestamp_ms` of the
    /// previous page without duplicating a boundary
    /// row). Combines with `since_ms` as an AND, same
    /// as the other filters.
    pub before_ms: Option<i64>,
    /// ADR 0397 — forward cursor for "load newer".
    /// Keep only entries whose `timestamp_ms >
    /// after_ms` (strictly greater than). When
    /// present, the handler keeps the FIRST `limit`
    /// matching entries (oldest-first within the
    /// newer side), not the trailing `limit`. Pass
    /// the previous response's `newest_ms` back as
    /// `after_ms` to walk forward. Combining with
    /// `before_ms` produces a bounded range; the
    /// handler still keeps the first `limit`.
    pub after_ms: Option<i64>,
    /// ADR 0401 — opaque backward cursor
    /// (base64url-encoded `ts_ms:byte_offset`
    /// tuple). Stricter than `before_ms`: entries
    /// are ordered by `(timestamp_ms,
    /// line_byte_offset)`, so two entries written
    /// in the same millisecond page without
    /// collision. Prefer `before` over `before_ms`
    /// when iterating; the response's
    /// `oldest_cursor` is the token to pass back.
    pub before: Option<String>,
    /// ADR 0401 — opaque forward cursor (same
    /// shape as `before`). Prefer over `after_ms`.
    pub after: Option<String>,
    /// ADR 0420 — exact-match OU filter. Matches
    /// entries whose `principal_ou == Some(ou)`;
    /// entries without an OU (pre-ADR 0416 /
    /// bearer-only requests) are excluded.
    /// Combines with the other filters as AND.
    pub ou: Option<String>,
    /// ADR 0429 — prefix-match filter on
    /// `principal_uri`. Matches entries whose
    /// URI starts with the configured value
    /// (typical use: `spiffe://cluster.local/`
    /// to scope to your trust zone, or
    /// `spiffe://cluster.local/ns/db/` to narrow
    /// further). Entries without a URI are
    /// excluded.
    pub uri_prefix: Option<String>,
    /// ADR 0430 — comma-separated OU union.
    /// `ou_in=analysts,ops` matches entries
    /// whose `principal_ou` is any of the
    /// listed values. Preserves ADR 0420's
    /// exact-match `ou` surface (OUs that can
    /// legitimately contain escaped commas
    /// via RFC 4514 are still filterable
    /// through `ou=`). Whitespace around each
    /// value is trimmed. Empty values are
    /// dropped.
    pub ou_in: Option<String>,
    /// ADR 0431 — comma-separated URI prefix
    /// union. `uri_prefix_in=spiffe://a/,spiffe://b/`
    /// matches entries whose `principal_uri`
    /// starts with ANY of the listed prefixes.
    /// Useful for federation dashboards that
    /// need to accept several trust zones at
    /// once. Preserves ADR 0429's single-value
    /// `uri_prefix`.
    pub uri_prefix_in: Option<String>,
    /// ADR 0432 — comma-separated OU negation.
    /// `ou_not_in=admins,ops` EXCLUDES entries
    /// whose `principal_ou` is any of the listed
    /// values. Entries without an OU are NOT
    /// excluded by this filter alone (absence
    /// can't satisfy a set membership predicate
    /// either way — the matcher treats "not in
    /// set" as pass).
    pub ou_not_in: Option<String>,
    /// ADR 0432 — comma-separated URI prefix
    /// negation. `uri_prefix_not_in=spiffe://evil/`
    /// EXCLUDES entries whose `principal_uri`
    /// starts with any of the listed prefixes.
    /// Entries without a URI are NOT excluded.
    pub uri_prefix_not_in: Option<String>,
    /// ADR 0433 — when `true`, every OU-related
    /// predicate (`ou`, `ou_in`, `ou_not_in`)
    /// uses case-insensitive ASCII comparison.
    /// Defaults to `false` (ADR 0420 / 0430 /
    /// 0432 byte-exact match). LDAP-sourced OUs
    /// vary in case between tools; this lets
    /// operators work past that without
    /// normalising every value.
    pub ou_case_insensitive: Option<bool>,
    /// ADR 0434 — when `true`, exclude entries
    /// whose `principal_ou` is absent. Lets
    /// operators compose "entries that HAVE an
    /// OU and it isn't admins" via
    /// `require_ou=true & ou_not_in=admins`.
    pub require_ou: Option<bool>,
    /// ADR 0434 — when `true`, exclude entries
    /// whose `principal_uri` is absent. Lets
    /// operators drop bearer-only entries from
    /// a SPIFFE-shaped dashboard.
    pub require_uri: Option<bool>,
    /// ADR 0436 — exact-match URI filter.
    /// Matches entries whose `principal_uri ==
    /// Some(uri_eq)`. Avoids the trailing-slash
    /// footgun of using `uri_prefix` for an
    /// exact identity match (e.g.
    /// `spiffe://cluster.local/ns/db/sa/alice`
    /// via `uri_prefix` would also match
    /// `.../alice-admin`; `uri_eq` won't).
    pub uri_eq: Option<String>,
    /// ADR 0437 — exact-match URI negation.
    /// EXCLUDES entries whose `principal_uri`
    /// equals the configured value. Entries
    /// without a URI are NOT excluded (same
    /// absence-is-pass convention as the ADR
    /// 0432 negations).
    pub uri_not_eq: Option<String>,
    /// ADR 0438 — comma-separated union of
    /// exact-match URIs. Entry passes iff
    /// `principal_uri` is present and
    /// byte-exactly equal to one of the
    /// configured values. Symmetric with
    /// ADR 0430 `ou_in` and ADR 0431
    /// `uri_prefix_in`.
    pub uri_eq_in: Option<String>,
    /// ADR 0439 — comma-separated union of
    /// exact-match URI negations. EXCLUDES
    /// entries whose `principal_uri` is
    /// byte-equal to one of the configured
    /// values. Entries without a URI are NOT
    /// excluded (absence-is-pass, matching
    /// ADR 0432 / 0437 negations).
    pub uri_not_eq_in: Option<String>,
    /// ADR 0443 — comma-separated union of
    /// OUs matched across the FULL
    /// `principal_ou_all` set (ADR 0442).
    /// Entry passes iff ANY OU on the cert
    /// is in the configured set. Distinct
    /// from `ou_in` which matches only
    /// `principal_ou` (the first OU).
    /// Honours `ou_case_insensitive` the same
    /// way as every other OU filter.
    pub ou_any_in: Option<String>,
    /// ADR 0444 — cross-OU negation.
    /// EXCLUDES entries where ANY OU in
    /// `principal_ou_all` matches ANY
    /// configured value. Entries with no
    /// OUs are NOT excluded (absence-is-pass,
    /// matching ADR 0432 / 0437 / 0439
    /// negations). Honours
    /// `ou_case_insensitive`.
    pub ou_any_not_in: Option<String>,
    /// ADR 0448 — comma-separated union of
    /// URI prefixes matched across the FULL
    /// `principal_sans` set (ADR 0447).
    /// Entry passes iff ANY SAN on the cert
    /// starts with ANY configured prefix.
    /// Distinct from `uri_prefix_in` which
    /// only matches `principal_uri` (the
    /// first SAN).
    pub uri_any_prefix_in: Option<String>,
    /// ADR 0449 — comma-separated union of
    /// exact URIs matched across the FULL
    /// `principal_sans` set. Entry passes
    /// iff ANY SAN byte-exactly equals ANY
    /// configured value. Symmetric with
    /// `uri_eq_in` which only matches the
    /// FIRST SAN (`principal_uri`).
    pub uri_any_eq_in: Option<String>,
    /// ADR 0450 — cross-SAN prefix
    /// negation. EXCLUDES entries where ANY
    /// SAN starts with ANY configured
    /// prefix. Entries with no SANs are NOT
    /// excluded (absence-is-pass, matching
    /// ADR 0432 / 0437 / 0439 / 0444
    /// negations).
    pub uri_any_prefix_not_in: Option<String>,
    /// ADR 0451 — cross-SAN exact-match
    /// negation. EXCLUDES entries where ANY
    /// SAN byte-equals ANY configured value.
    /// Entries with no SANs are NOT excluded
    /// (absence-is-pass). Last piece of the
    /// cross-SAN filter symmetry matrix.
    pub uri_any_eq_not_in: Option<String>,
    /// ADR 0457 — comma-separated allow-list
    /// prefix set. Entry passes iff its
    /// structured `expected_prefixes`
    /// (ADR 0456) contains ANY configured
    /// value byte-exactly. Lets SIEM
    /// dashboards query "rejections where
    /// cluster-b.local was in the allow-list"
    /// without regexing the `detail` string.
    /// Entries without `expected_prefixes`
    /// (every non-SPIFFE path) fail.
    pub expected_prefix_in: Option<String>,
    /// ADR 0458 — symmetric negation of
    /// `expected_prefix_in`. EXCLUDES
    /// entries whose `expected_prefixes`
    /// contains ANY configured value.
    /// Entries without `expected_prefixes`
    /// (non-SPIFFE paths) pass (absence-is-
    /// pass, matching ADR 0432 / 0437 /
    /// 0439 / 0444 / 0450 negations).
    pub expected_prefix_not_in: Option<String>,
    /// ADR 0466 — comma-separated set of
    /// `cancel_cause` values (ADR 0359
    /// attribution field). Entry passes
    /// iff its `cancel_cause` is present
    /// and byte-exactly equal to one of
    /// the listed values. Lets operators
    /// pull all deadline-cancelled queries
    /// (`cancel_cause_in=deadline`) or all
    /// client-aborted ones
    /// (`cancel_cause_in=client,admin`)
    /// without regexing `detail`.
    pub cancel_cause_in: Option<String>,
    /// ADR 0467 — symmetric negation of
    /// `cancel_cause_in`. EXCLUDES entries
    /// whose `cancel_cause` is in the
    /// configured set. Entries with no
    /// `cancel_cause` (execute_rows,
    /// session_open, etc) pass
    /// (absence-is-pass).
    pub cancel_cause_not_in: Option<String>,
}

/// ADR 0387 — response body: ordered oldest→newest
/// window of the last `limit` audit entries. Entries
/// that fail to parse are skipped with a `parse_errors`
/// count in the envelope so a half-written tail line
/// mid-rotation doesn't fail the whole scrape.
#[derive(Debug, Serialize)]
pub struct AuditTailResponse {
    pub entries: Vec<bradian_security::AuditEntry>,
    pub parse_errors: usize,
    /// ADR 0396 — smallest `timestamp_ms` in the
    /// returned window, when non-empty. The client
    /// passes this back as `before_ms` on the next
    /// "load older" request. `None` on an empty
    /// window (end-of-history under the current
    /// filter).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_ms: Option<i64>,
    /// ADR 0397 — largest `timestamp_ms` in the
    /// returned window, when non-empty. The client
    /// passes this back as `after_ms` on the next
    /// "load newer" request. `None` on an empty
    /// window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newest_ms: Option<i64>,
    /// ADR 0396 + 0397 — whether a matching entry
    /// was dropped at either end of the bounded
    /// window. `true` means "there's at least one
    /// more entry this filter would match beyond
    /// the returned window"; `false` means the
    /// returned window is the complete filter
    /// result (modulo appends after the read
    /// started).
    pub has_more: bool,
    /// ADR 0401 — opaque backward cursor matching
    /// the FIRST entry in `entries`. `None` on an
    /// empty window. Pass back as `before` on the
    /// next "load older" request for collision-safe
    /// pagination through entries that share a
    /// millisecond.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_cursor: Option<String>,
    /// ADR 0401 — opaque forward cursor matching
    /// the LAST entry in `entries`. `None` on an
    /// empty window. Pass back as `after` on the
    /// next "load newer" request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newest_cursor: Option<String>,
    /// ADR 0405 — file-identity marker for the
    /// audit log this response read from. On Unix
    /// it's the inode number; on other platforms
    /// it's `None`. Clients paginating backwards
    /// can compare `generation` across responses to
    /// detect mid-pagination rotation (`logrotate`
    /// renaming audit.log → audit.log.1 and
    /// recreating audit.log); a mismatched value
    /// means the cursor's byte-offset no longer
    /// points at what the client expected and
    /// pagination must be restarted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    /// ADR 0408 — audit file size in bytes at
    /// response time. Siblings `generation`:
    /// `generation` catches rename-based rotation
    /// (new inode), `file_size` catches in-place
    /// truncation (same inode, shrunk length).
    /// Clients comparing across responses detect
    /// truncation when size SHRINKS and reset
    /// pagination. `None` on platforms where the
    /// metadata read failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_size: Option<u64>,
}

async fn audit_tail(
    State(state): State<SharedState>,
    TypedQuery(params): TypedQuery<AuditTailParams>,
) -> Result<Json<AuditTailResponse>, ApiErrorResponse> {
    // ADR 0477 — bump before touching any
    // filter state so dashboards see every
    // call, including the ones that go on to
    // return 0 entries.
    state.audit_tail_requests_total
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    // ADR 0475 — the cap used to be hardcoded
    // to 1000; now it's a runtime-tunable
    // setting on ServerState (default 1000 for
    // backward-compat). Operators with large
    // audit logs can raise it; operators with
    // tight memory can lower it.
    let limit_cap = state.audit_tail_limit_max();
    let limit = params.limit.unwrap_or(100).clamp(1, limit_cap);
    let path = state.audit_log_path.read().clone();
    let Some(path) = path else {
        return Ok(Json(AuditTailResponse {
            entries: Vec::new(), parse_errors: 0,
            oldest_ms: None, newest_ms: None, has_more: false,
            oldest_cursor: None, newest_cursor: None,
            generation: None,
            file_size: None,
        }));
    };
    // ADR 0401 — parse opaque cursors before
    // building the filter bag. Malformed cursor →
    // 400 so the caller sees the problem instead
    // of silently getting the wrong page.
    let before_cursor = match params.before.as_deref().map(decode_cursor) {
        None       => None,
        Some(Ok(c))  => Some(c),
        Some(Err(e)) => return Err(ApiErrorResponse {
            status: StatusCode::BAD_REQUEST,
            body: crate::error::ApiError::new("audit_tail_bad_cursor",
                format!("malformed `before` cursor: {e}")),
        }),
    };
    let after_cursor = match params.after.as_deref().map(decode_cursor) {
        None       => None,
        Some(Ok(c))  => Some(c),
        Some(Err(e)) => return Err(ApiErrorResponse {
            status: StatusCode::BAD_REQUEST,
            body: crate::error::ApiError::new("audit_tail_bad_cursor",
                format!("malformed `after` cursor: {e}")),
        }),
    };
    // ADR 0388 — fold filters into a single predicate
    // the tail helper applies to each parsed entry.
    let filters = AuditTailFilters {
        principal: params.principal,
        principal_in: params.principal_in.map(|csv| csv.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>())
            .filter(|v| !v.is_empty()),
        principal_not_in: params.principal_not_in.map(|csv| csv.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>())
            .filter(|v| !v.is_empty()),
        action:    params.action,
        action_in: params.action_in.map(|csv| csv.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>())
            .filter(|v| !v.is_empty()),
        action_not_in: params.action_not_in.map(|csv| csv.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>())
            .filter(|v| !v.is_empty()),
        since_ms:  params.since_ms,
        before_ms: params.before_ms,
        after_ms:  params.after_ms,
        before_cursor,
        after_cursor,
        ou:         params.ou,
        uri_prefix: params.uri_prefix,
        ou_in:      params.ou_in.map(|csv| csv.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>())
            .filter(|v| !v.is_empty()),
        uri_prefix_in: params.uri_prefix_in.map(|csv| csv.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>())
            .filter(|v| !v.is_empty()),
        ou_not_in: params.ou_not_in.map(|csv| csv.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>())
            .filter(|v| !v.is_empty()),
        uri_prefix_not_in: params.uri_prefix_not_in.map(|csv| csv.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>())
            .filter(|v| !v.is_empty()),
        ou_case_insensitive: params.ou_case_insensitive.unwrap_or(false),
        require_ou:          params.require_ou.unwrap_or(false),
        require_uri:         params.require_uri.unwrap_or(false),
        uri_eq:              params.uri_eq,
        uri_not_eq:          params.uri_not_eq,
        uri_eq_in: params.uri_eq_in.map(|csv| csv.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>())
            .filter(|v| !v.is_empty()),
        uri_not_eq_in: params.uri_not_eq_in.map(|csv| csv.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>())
            .filter(|v| !v.is_empty()),
        ou_any_in: params.ou_any_in.map(|csv| csv.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>())
            .filter(|v| !v.is_empty()),
        ou_any_not_in: params.ou_any_not_in.map(|csv| csv.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>())
            .filter(|v| !v.is_empty()),
        uri_any_prefix_in: params.uri_any_prefix_in.map(|csv| csv.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>())
            .filter(|v| !v.is_empty()),
        uri_any_eq_in: params.uri_any_eq_in.map(|csv| csv.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>())
            .filter(|v| !v.is_empty()),
        uri_any_prefix_not_in: params.uri_any_prefix_not_in.map(|csv| csv.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>())
            .filter(|v| !v.is_empty()),
        uri_any_eq_not_in: params.uri_any_eq_not_in.map(|csv| csv.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>())
            .filter(|v| !v.is_empty()),
        expected_prefix_in: params.expected_prefix_in.map(|csv| csv.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>())
            .filter(|v| !v.is_empty()),
        expected_prefix_not_in: params.expected_prefix_not_in.map(|csv| csv.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>())
            .filter(|v| !v.is_empty()),
        cancel_cause_in: params.cancel_cause_in.map(|csv| csv.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>())
            .filter(|v| !v.is_empty()),
        cancel_cause_not_in: params.cancel_cause_not_in.map(|csv| csv.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>())
            .filter(|v| !v.is_empty()),
    };
    // ADR 0397 + 0401 — forward paging (either
    // after_ms or after cursor) keeps the FIRST
    // `limit` matching entries; default/backward
    // paging keeps the LAST `limit`.
    let forward = filters.after_ms.is_some() || filters.after_cursor.is_some();
    tokio::task::spawn_blocking(move || tail_audit(&path, limit, &filters, forward))
        .await
        .map_err(|_| ApiErrorResponse {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            body: crate::error::ApiError::new("audit_tail_panic",
                "audit tail task panicked"),
        })?
        .map(Json)
        .map_err(|e| ApiErrorResponse {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            body: crate::error::ApiError::new("audit_tail_io",
                format!("audit tail: {e}")),
        })
}

/// ADR 0388 — flattened filter bag passed to the
/// tail helper. All fields `None` → no filtering,
/// identical to the ADR 0387 shape.
#[derive(Debug, Default)]
struct AuditTailFilters {
    principal:        Option<String>,
    /// ADR 0470 — pre-parsed principal union set.
    principal_in:     Option<Vec<String>>,
    /// ADR 0471 — pre-parsed principal negation set.
    principal_not_in: Option<Vec<String>>,
    action:           Option<String>,
    /// ADR 0468 — pre-parsed action union set.
    action_in:     Option<Vec<String>>,
    /// ADR 0469 — pre-parsed action negation set.
    action_not_in: Option<Vec<String>>,
    since_ms:  Option<i64>,
    before_ms: Option<i64>,
    after_ms:  Option<i64>,
    /// ADR 0401 — opaque cursor filters, stricter
    /// than the ms-only variants. When present we
    /// compare `(timestamp_ms, line_offset)` pairs.
    before_cursor: Option<AuditCursor>,
    after_cursor:  Option<AuditCursor>,
    /// ADR 0420 — OU filter. `Some("analysts")`
    /// only matches entries with
    /// `principal_ou == Some("analysts")`.
    ou:            Option<String>,
    /// ADR 0429 — URI prefix filter.
    uri_prefix:    Option<String>,
    /// ADR 0430 — pre-parsed OU union set.
    ou_in:         Option<Vec<String>>,
    /// ADR 0431 — pre-parsed URI prefix union.
    uri_prefix_in: Option<Vec<String>>,
    /// ADR 0432 — negation sets.
    ou_not_in:         Option<Vec<String>>,
    uri_prefix_not_in: Option<Vec<String>>,
    /// ADR 0433 — case-insensitive flag for all
    /// OU-related predicates. Defaults to false.
    ou_case_insensitive: bool,
    /// ADR 0434 — existence predicates.
    require_ou:  bool,
    require_uri: bool,
    /// ADR 0436 — exact URI match.
    uri_eq:      Option<String>,
    /// ADR 0437 — exact URI negation.
    uri_not_eq:  Option<String>,
    /// ADR 0438 — pre-parsed exact URI union set.
    uri_eq_in:     Option<Vec<String>>,
    /// ADR 0439 — pre-parsed exact URI negation set.
    uri_not_eq_in: Option<Vec<String>>,
    /// ADR 0443 — pre-parsed cross-OU union set.
    ou_any_in:     Option<Vec<String>>,
    /// ADR 0444 — pre-parsed cross-OU negation set.
    ou_any_not_in: Option<Vec<String>>,
    /// ADR 0448 — pre-parsed cross-SAN prefix set.
    uri_any_prefix_in: Option<Vec<String>>,
    /// ADR 0449 — pre-parsed cross-SAN exact set.
    uri_any_eq_in:         Option<Vec<String>>,
    /// ADR 0450 — pre-parsed cross-SAN prefix negation set.
    uri_any_prefix_not_in: Option<Vec<String>>,
    /// ADR 0451 — pre-parsed cross-SAN exact negation set.
    uri_any_eq_not_in:     Option<Vec<String>>,
    /// ADR 0457 — pre-parsed allow-list prefix set.
    expected_prefix_in:     Option<Vec<String>>,
    /// ADR 0458 — pre-parsed allow-list negation set.
    expected_prefix_not_in: Option<Vec<String>>,
    /// ADR 0466 — pre-parsed cancel_cause set.
    cancel_cause_in:        Option<Vec<String>>,
    /// ADR 0467 — pre-parsed cancel_cause negation set.
    cancel_cause_not_in:    Option<Vec<String>>,
}

/// ADR 0401 — opaque pagination cursor. Encoded
/// over the wire as base64url("{ts_ms}:{offset}");
/// kept as a plain pair internally so the
/// strict-less-than / strict-greater-than
/// comparisons are straightforward.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AuditCursor {
    ts_ms:  i64,
    offset: u64,
}

fn encode_cursor(c: AuditCursor) -> String {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    URL_SAFE_NO_PAD.encode(format!("{}:{}", c.ts_ms, c.offset).as_bytes())
}

fn decode_cursor(s: &str) -> Result<AuditCursor, String> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let bytes = URL_SAFE_NO_PAD.decode(s.as_bytes())
        .map_err(|e| format!("not base64url: {e}"))?;
    let decoded = std::str::from_utf8(&bytes)
        .map_err(|e| format!("not UTF-8: {e}"))?;
    let (ts, off) = decoded.split_once(':')
        .ok_or_else(|| "missing ':' separator".to_string())?;
    let ts_ms: i64 = ts.parse().map_err(|e: std::num::ParseIntError|
        format!("ts not an integer: {e}"))?;
    let offset: u64 = off.parse().map_err(|e: std::num::ParseIntError|
        format!("offset not an integer: {e}"))?;
    Ok(AuditCursor { ts_ms, offset })
}

impl AuditTailFilters {
    fn matches(&self, entry: &bradian_security::AuditEntry, offset: u64) -> bool {
        if let Some(p) = &self.principal {
            if &entry.principal_id != p { return false; }
        }
        if let Some(set) = &self.principal_in {
            // ADR 0470 — entry passes iff
            // principal_id is byte-exactly in
            // the configured set.
            if !set.iter().any(|v| v == &entry.principal_id) { return false; }
        }
        if let Some(set) = &self.principal_not_in {
            // ADR 0471 — EXCLUDE if principal_id
            // is byte-exactly in the configured
            // set.
            if set.iter().any(|v| v == &entry.principal_id) { return false; }
        }
        if let Some(a) = &self.action {
            if &entry.action != a { return false; }
        }
        if let Some(set) = &self.action_in {
            // ADR 0468 — entry passes iff its
            // action is byte-exactly in the
            // configured set.
            if !set.iter().any(|v| v == &entry.action) { return false; }
        }
        if let Some(set) = &self.action_not_in {
            // ADR 0469 — EXCLUDE if action is
            // byte-exactly in the configured set.
            if set.iter().any(|v| v == &entry.action) { return false; }
        }
        if let Some(t) = self.since_ms {
            if entry.timestamp_ms < t { return false; }
        }
        if let Some(t) = self.before_ms {
            if entry.timestamp_ms >= t { return false; }
        }
        if let Some(t) = self.after_ms {
            if entry.timestamp_ms <= t { return false; }
        }
        if let Some(c) = self.before_cursor {
            // Strict less-than on (ts, offset).
            if !(entry.timestamp_ms < c.ts_ms
                || (entry.timestamp_ms == c.ts_ms && offset < c.offset))
            { return false; }
        }
        if let Some(c) = self.after_cursor {
            // Strict greater-than on (ts, offset).
            if !(entry.timestamp_ms > c.ts_ms
                || (entry.timestamp_ms == c.ts_ms && offset > c.offset))
            { return false; }
        }
        // ADR 0433 — close over the case flag so
        // each OU comparison uses the operator-
        // chosen semantics.
        let ou_eq = |a: &str, b: &str| -> bool {
            if self.ou_case_insensitive { a.eq_ignore_ascii_case(b) } else { a == b }
        };
        if let Some(ou) = &self.ou {
            match entry.principal_ou.as_deref() {
                Some(o) if ou_eq(o, ou.as_str()) => {}
                _ => return false,
            }
        }
        if let Some(prefix) = &self.uri_prefix {
            match entry.principal_uri.as_deref() {
                Some(u) if u.starts_with(prefix.as_str()) => {}
                _ => return false,
            }
        }
        if let Some(set) = &self.ou_in {
            match entry.principal_ou.as_deref() {
                Some(o) if set.iter().any(|v| ou_eq(v.as_str(), o)) => {}
                _ => return false,
            }
        }
        if let Some(prefixes) = &self.uri_prefix_in {
            match entry.principal_uri.as_deref() {
                Some(u) if prefixes.iter().any(|p| u.starts_with(p.as_str())) => {}
                _ => return false,
            }
        }
        if let Some(set) = &self.ou_not_in {
            if let Some(o) = entry.principal_ou.as_deref() {
                if set.iter().any(|v| ou_eq(v.as_str(), o)) { return false; }
            }
        }
        if let Some(prefixes) = &self.uri_prefix_not_in {
            if let Some(u) = entry.principal_uri.as_deref() {
                if prefixes.iter().any(|p| u.starts_with(p.as_str())) {
                    return false;
                }
            }
        }
        if self.require_ou && entry.principal_ou.is_none() {
            return false;
        }
        if self.require_uri && entry.principal_uri.is_none() {
            return false;
        }
        if let Some(uri) = &self.uri_eq {
            if entry.principal_uri.as_deref() != Some(uri.as_str()) {
                return false;
            }
        }
        if let Some(uri) = &self.uri_not_eq {
            if entry.principal_uri.as_deref() == Some(uri.as_str()) {
                return false;
            }
        }
        if let Some(set) = &self.uri_eq_in {
            match entry.principal_uri.as_deref() {
                Some(u) if set.iter().any(|v| v.as_str() == u) => {}
                _ => return false,
            }
        }
        if let Some(set) = &self.uri_not_eq_in {
            if let Some(u) = entry.principal_uri.as_deref() {
                if set.iter().any(|v| v.as_str() == u) { return false; }
            }
        }
        if let Some(set) = &self.ou_any_in {
            // ADR 0443 — scan the full OU set (ADR
            // 0442). Entry passes iff ANY OU on the
            // cert matches ANY filter value.
            // Honours ou_case_insensitive.
            let hit = entry.principal_ou_all.iter()
                .any(|o| set.iter().any(|v| ou_eq(v.as_str(), o.as_str())));
            if !hit { return false; }
        }
        if let Some(set) = &self.ou_any_not_in {
            // ADR 0444 — EXCLUDE if ANY OU on the
            // cert matches ANY filter value.
            // Absent-OU certs pass (absence-is-pass).
            let hit = entry.principal_ou_all.iter()
                .any(|o| set.iter().any(|v| ou_eq(v.as_str(), o.as_str())));
            if hit { return false; }
        }
        if let Some(prefixes) = &self.uri_any_prefix_in {
            // ADR 0448 — scan the full SAN set (ADR
            // 0447). Entry passes iff ANY SAN on
            // the cert starts with ANY configured
            // prefix. Absent-SAN certs fail
            // (positive filter requires a hit).
            let hit = entry.principal_sans.iter()
                .any(|san| prefixes.iter().any(|p| san.starts_with(p.as_str())));
            if !hit { return false; }
        }
        if let Some(set) = &self.uri_any_eq_in {
            // ADR 0449 — scan the full SAN set for
            // byte-exact membership. URIs are
            // case-sensitive per RFC 3986.
            // Absent-SAN certs fail.
            let hit = entry.principal_sans.iter()
                .any(|san| set.iter().any(|v| v.as_str() == san.as_str()));
            if !hit { return false; }
        }
        if let Some(prefixes) = &self.uri_any_prefix_not_in {
            // ADR 0450 — EXCLUDE if ANY SAN on the
            // cert matches ANY configured prefix.
            // Absent-SAN certs pass
            // (absence-is-pass).
            let hit = entry.principal_sans.iter()
                .any(|san| prefixes.iter().any(|p| san.starts_with(p.as_str())));
            if hit { return false; }
        }
        if let Some(set) = &self.uri_any_eq_not_in {
            // ADR 0451 — EXCLUDE if ANY SAN on the
            // cert byte-equals ANY configured
            // value. Absent-SAN certs pass.
            let hit = entry.principal_sans.iter()
                .any(|san| set.iter().any(|v| v.as_str() == san.as_str()));
            if hit { return false; }
        }
        if let Some(set) = &self.expected_prefix_in {
            // ADR 0457 — entry passes iff its
            // structured expected_prefixes
            // (ADR 0456) contains ANY configured
            // value byte-exactly. Absent-field
            // entries (non-SPIFFE paths) fail.
            let hit = entry.expected_prefixes.iter()
                .any(|p| set.iter().any(|v| v.as_str() == p.as_str()));
            if !hit { return false; }
        }
        if let Some(set) = &self.expected_prefix_not_in {
            // ADR 0458 — EXCLUDE if any configured
            // value is in the entry's allow-list.
            // Absent-field entries pass
            // (absence-is-pass).
            let hit = entry.expected_prefixes.iter()
                .any(|p| set.iter().any(|v| v.as_str() == p.as_str()));
            if hit { return false; }
        }
        if let Some(set) = &self.cancel_cause_in {
            // ADR 0466 — entry passes iff its
            // cancel_cause (ADR 0359) is present
            // AND in the configured set. Entries
            // with no cancel_cause (every non-
            // cancellation path) FAIL (positive
            // filter requires a hit).
            match entry.cancel_cause.as_deref() {
                Some(cc) if set.iter().any(|v| v.as_str() == cc) => {}
                _ => return false,
            }
        }
        if let Some(set) = &self.cancel_cause_not_in {
            // ADR 0467 — EXCLUDE if cancel_cause
            // is present AND in the configured
            // set. Absent-field entries pass
            // (absence-is-pass).
            if let Some(cc) = entry.cancel_cause.as_deref() {
                if set.iter().any(|v| v.as_str() == cc) { return false; }
            }
        }
        true
    }
}

/// ADR 0387 + 0388 — tail the last `limit` entries of
/// the JSONL audit log that MATCH `filters`.
///
/// The naive "keep last N raw lines then filter" would
/// under-fill when the filter drops matches; we instead
/// stream, parse, filter, and keep the trailing `limit`
/// MATCHING entries in a bounded `VecDeque`. Non-fatal
/// parse errors (half-written tail line during
/// rotation) are counted but don't fail the request.
fn tail_audit(
    path: &std::path::Path, limit: usize, filters: &AuditTailFilters,
    forward: bool,
) -> std::io::Result<AuditTailResponse> {
    use std::io::{BufRead, BufReader};
    use std::collections::VecDeque;
    if !path.exists() {
        return Ok(AuditTailResponse {
            entries: Vec::new(), parse_errors: 0,
            oldest_ms: None, newest_ms: None, has_more: false,
            oldest_cursor: None, newest_cursor: None,
            generation: None,
            file_size: None,
        });
    }
    let file = std::fs::File::open(path)?;
    // ADR 0405 — stamp the file identity marker so
    // clients paginating backwards can detect mid-
    // pagination rotation. Unix-only via inode;
    // other platforms get `None`.
    let generation = read_generation(&file);
    // ADR 0408 — file size as a truncation-
    // detection signal. In-place truncate keeps
    // the inode but shrinks `len`, so clients
    // comparing `file_size` across responses
    // detect truncate-in-place where `generation`
    // alone misses it.
    let file_size = file.metadata().ok().map(|m| m.len());
    let mut reader = BufReader::new(file);
    // ADR 0401 — track the byte offset at the start
    // of each line so `(timestamp_ms, offset)`
    // tuples give a total order over entries. Pair
    // offsets with their entries in the bounded
    // window so the response's
    // oldest_cursor/newest_cursor can encode them.
    let mut window: VecDeque<(u64, bradian_security::AuditEntry)> =
        VecDeque::with_capacity(limit);
    let mut parse_errors = 0usize;
    let mut has_more = false;
    let mut offset: u64 = 0;
    let mut buf = String::new();
    loop {
        buf.clear();
        let line_start = offset;
        let bytes_read = reader.read_line(&mut buf)?;
        if bytes_read == 0 { break; }
        offset += bytes_read as u64;
        let trimmed = buf.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() { continue; }
        let entry: bradian_security::AuditEntry = match serde_json::from_str(trimmed) {
            Ok(e)  => e,
            Err(_) => { parse_errors += 1; continue; }
        };
        if !filters.matches(&entry, line_start) { continue; }
        if forward {
            if window.len() == limit {
                has_more = true;
                continue;
            }
            window.push_back((line_start, entry));
        } else {
            if window.len() == limit {
                window.pop_front();
                has_more = true;
            }
            window.push_back((line_start, entry));
        }
    }
    let oldest_cursor = window.front().map(|(off, e)|
        encode_cursor(AuditCursor { ts_ms: e.timestamp_ms, offset: *off }));
    let newest_cursor = window.back().map(|(off, e)|
        encode_cursor(AuditCursor { ts_ms: e.timestamp_ms, offset: *off }));
    let oldest_ms = window.front().map(|(_, e)| e.timestamp_ms);
    let newest_ms = window.back().map(|(_, e)| e.timestamp_ms);
    let entries: Vec<_> = window.into_iter().map(|(_, e)| e).collect();
    Ok(AuditTailResponse {
        entries,
        parse_errors,
        oldest_ms,
        newest_ms,
        has_more,
        oldest_cursor,
        newest_cursor,
        generation,
        file_size,
    })
}

/// ADR 0405 — read the file's inode on Unix as a
/// rotation-detection marker. `logrotate`'s
/// standard flow (`mv audit.log audit.log.1`;
/// recreate `audit.log`) changes the inode of the
/// new file; a client comparing `generation`
/// across pagination requests sees a mismatch and
/// knows to restart. On non-Unix (Windows) the
/// backing API is different and this function
/// returns `None`.
#[cfg(unix)]
fn read_generation(file: &std::fs::File) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    file.metadata().ok().map(|m| m.ino())
}
#[cfg(not(unix))]
fn read_generation(_file: &std::fs::File) -> Option<u64> {
    None
}

// ---------- ADR 0393: HTTP SQL bridge ----------

/// Request body for `POST /api/wire/v1/execute`. The
/// deadline is OPTIONAL — omit it to let the statement
/// run to completion.
#[derive(Debug, Deserialize)]
pub struct WireExecuteRequest {
    pub sql: String,
    /// ADR 0357 — client-side deadline in whole
    /// milliseconds. When present and the SQL does not
    /// complete within the deadline, the handler flips
    /// a shared cancel flag; the scan returns
    /// `Cancelled` at its next row-metering checkpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
    /// ADR 0394 — client-generated cancel handle. When
    /// present, the handler registers the scan's shared
    /// cancel flag under this id in the server-side
    /// `inflight_requests` registry for the duration of
    /// the scan. A separate `POST /api/wire/v1/cancel`
    /// with the same id flips the flag; the scan
    /// aborts at the next row checkpoint with
    /// `cancel_cause: "client"`. Absence disables the
    /// cancel route for this request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct WireCancelRequest {
    pub request_id: String,
}

#[derive(Debug, Serialize)]
pub struct WireCancelResponse {
    /// `true` when the id was registered and the flag
    /// was flipped; `false` when no scan is in flight
    /// under this id (never started, already completed,
    /// or a typo).
    pub cancelled: bool,
}

async fn wire_cancel(
    State(state): State<SharedState>,
    Json(req): Json<WireCancelRequest>,
) -> Json<WireCancelResponse> {
    let cancelled = state.cancel_http_request(&req.request_id);
    Json(WireCancelResponse { cancelled })
}

/// Response body for `POST /api/wire/v1/execute`.
/// Tagged-union mirror of `wire::WireMessage` reply
/// variants with the Execute-path audit fields
/// (`duration_ms`, `duration_us`, `rows_returned`,
/// `bytes_emitted`, `deadline_ms`, `cancel_cause`)
/// surfaced on every variant so a Studio client can
/// render them without a separate /audit/tail fetch.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WireExecuteResponse {
    RowSet {
        columns: Vec<String>,
        column_types: Vec<crate::wire::WireType>,
        rows: Vec<Vec<crate::wire::WireValue>>,
        rows_returned: u64,
        bytes_emitted: u64,
        duration_ms: u64,
        duration_us: u64,
        /// ADR 0398 — microseconds inside
        /// `SqlEngine::execute_with_control`
        /// (subset of `duration_us`).
        phase_engine_us: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        deadline_ms: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        cancel_cause: Option<String>,
    },
    Command {
        affected: u64,
        duration_ms: u64,
        duration_us: u64,
        /// ADR 0398 — microseconds inside the engine.
        phase_engine_us: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        deadline_ms: Option<u64>,
    },
    ErrorMsg {
        code: u32,
        message: String,
        duration_ms: u64,
        duration_us: u64,
        /// ADR 0398 — microseconds inside the engine;
        /// 0 for errors fired before the engine ran
        /// (e.g. pressure_deny with no result set).
        phase_engine_us: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        deadline_ms: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        cancel_cause: Option<String>,
    },
}

async fn wire_execute(
    State(state): State<SharedState>,
    axum::Extension(principal): axum::Extension<bradian_security::Principal>,
    xfcc: Option<axum::Extension<crate::auth::XfccDetails>>,
    Json(req): Json<WireExecuteRequest>,
) -> Result<Json<WireExecuteResponse>, ApiErrorResponse> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use bradian_relational::sql::SqlResultSet;

    let engine = state.sql_engine.read().clone();
    let Some(engine) = engine else {
        return Err(ApiErrorResponse {
            status: StatusCode::SERVICE_UNAVAILABLE,
            body: crate::error::ApiError::new("sql_engine_unavailable",
                "no SqlEngine is attached; call ServerState::attach_sql_engine() at startup"),
        });
    };
    let audit = state.audit.read().clone();
    let deadline_ms = req.deadline_ms;
    let request_id = req.request_id.clone();
    let sql = req.sql;

    // ADR 0351 — shared cancel flag the deadline
    // watcher flips. Same shape the wire handler uses.
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let cancel_cause = Arc::new(parking_lot::Mutex::new(None::<String>));

    // ADR 0394 — register the cancel flag under the
    // client-supplied request_id so a sibling POST to
    // /api/wire/v1/cancel can flip it. Scope the
    // registration to this handler's lifetime via a
    // Drop guard so a panic/abort doesn't leak the
    // entry.
    struct InflightGuard<'a> {
        state: &'a SharedState,
        id: Option<String>,
    }
    impl Drop for InflightGuard<'_> {
        fn drop(&mut self) {
            if let Some(id) = self.id.take() {
                self.state.inflight_requests.lock().remove(&id);
            }
        }
    }
    let _inflight = if let Some(id) = &request_id {
        // Set cancel_cause="client" lazily — the cancel
        // route flips the flag directly, so when the
        // scan returns Cancelled we need to decide if
        // the deadline watcher or the cancel route got
        // there first. Deadline watcher writes "deadline"
        // into cancel_cause. If the flag was flipped
        // externally without a cause write, it's a
        // client cancel.
        state.inflight_requests.lock()
            .insert(id.clone(), cancel_flag.clone());
        InflightGuard { state: &state, id: Some(id.clone()) }
    } else {
        InflightGuard { state: &state, id: None }
    };

    let completed = Arc::new(AtomicBool::new(false));
    let deadline_task = deadline_ms.map(|ms| {
        let completed = completed.clone();
        let flag = cancel_flag.clone();
        let cause = cancel_cause.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
            if !completed.load(Ordering::SeqCst) {
                *cause.lock() = Some("deadline".into());
                flag.store(true, Ordering::SeqCst);
            }
        })
    });

    let start = std::time::Instant::now();
    let control = bradian_relational::runtime_limits::ScanControl
        ::with_shared_cancel(cancel_flag.clone());
    // Run the SQL on the blocking pool so a long scan
    // doesn't tie up a tokio worker.
    let engine_for_blocking = engine.clone();
    let sql_for_blocking = sql.clone();
    // ADR 0398 — measure the engine-only phase around
    // execute_with_control. Doesn't include handler
    // setup (ScanControl build, inflight registration)
    // or response serialization.
    let engine_start = std::time::Instant::now();
    let result = tokio::task::spawn_blocking(move || {
        engine_for_blocking.execute_with_control(&sql_for_blocking, &control)
    }).await
      .map_err(|_| ApiErrorResponse {
          status: StatusCode::INTERNAL_SERVER_ERROR,
          body: crate::error::ApiError::new("wire_execute_panic",
              "wire_execute task panicked"),
      })?;
    let phase_engine_us = engine_start.elapsed().as_micros() as u64;
    let elapsed = start.elapsed();
    let duration_ms = elapsed.as_millis() as u64;
    let duration_us = elapsed.as_micros() as u64;
    completed.store(true, Ordering::SeqCst);
    if let Some(t) = deadline_task { t.abort(); }

    // ADR 0394 — if the flag was flipped but no cause
    // was recorded, the cancel route (not the
    // deadline watcher) did it; attribute to "client".
    {
        let mut cause = cancel_cause.lock();
        if cause.is_none() && cancel_flag.load(Ordering::SeqCst) {
            *cause = Some("client".into());
        }
    }
    let cancel_cause_value = cancel_cause.lock().clone();
    let principal_id = principal.id.clone();
    let (principal_ou_at, principal_ou_all_at, principal_uri_at, principal_sans_at) = match &xfcc {
        Some(axum::Extension(d)) => (d.ou.clone(), d.ou_all.clone(), d.uri.clone(), d.sans.clone()),
        None => (None, Vec::new(), None, Vec::new()),
    };
    let target = audit_target_of(&sql);

    let memory_pressure = state.memory_pressure.read().clone();
    let response = match result {
        Ok(SqlResultSet::Rows { columns, rows, column_types: engine_types }) => {
            let rows: Vec<Vec<crate::wire::WireValue>> = rows.into_iter()
                .map(|r| r.into_iter().map(crate::wire::WireValue::from).collect())
                .collect();
            let bytes_emitted: u64 =
                (columns.iter().map(|c| c.len()).sum::<usize>()
                    + rows.iter().flatten()
                        .map(crate::wire::wire_value_bytes_pub).sum::<usize>()) as u64;
            let rows_returned = rows.len() as u64;
            let column_types: Vec<crate::wire::WireType> =
                if engine_types.len() == columns.len() {
                    engine_types.into_iter()
                        .map(crate::wire::wire_type_from_data_type_pub)
                        .collect()
                } else {
                    crate::wire::infer_column_types_pub(&columns, &rows)
                };
            // ADR 0394 — gate the row set against the
            // optional memory-pressure harness before
            // returning. Mirrors ADR 0337 on the TCP
            // wire path. Refusal → ErrorMsg{code:4}
            // with cancel_cause="pressure_deny" and a
            // pressure_deny audit entry. Successful
            // admit's guard is held until the response
            // is serialized and released on drop.
            let _pressure_guard = match memory_pressure.as_ref() {
                None => None,
                Some(h) => match h.admit(bytes_emitted as usize) {
                    Ok(g) => Some(g),
                    Err(e) => {
                        let msg = format!("{e}");
                        if let Some(log) = &audit {
                            let _ = log.record(&bradian_security::AuditEntry {
                                timestamp_ms: now_ms(),
                                principal_id: principal_id.clone(),
                                action: "pressure_deny".into(),
                                target: target.clone(),
                                plan_fingerprint: None,
                                detail: Some(truncate_sql(&sql)),
                                duration_ms: Some(duration_ms),
                                duration_us: Some(duration_us),
                                rows_returned: None,
                                affected_rows: None,
                                bytes_emitted: Some(bytes_emitted),
                                bytes_by_type: None,
                                cells_by_type: None,
                                deadline_ms,
                                cancel_cause: Some("pressure_deny".into()),
                            phase_engine_us: Some(phase_engine_us),
                                principal_ou: principal_ou_at.clone(),
                                principal_ou_all: principal_ou_all_at.clone(),
                                principal_uri: principal_uri_at.clone(),
                                principal_sans: principal_sans_at.clone(),
                                expected_prefixes: Vec::new(),
                            });
                        }
                        return Ok(Json(WireExecuteResponse::ErrorMsg {
                            code: 4,
                            message: msg,
                            duration_ms, duration_us,
                            deadline_ms,
                            cancel_cause: Some("pressure_deny".into()),
                phase_engine_us,
                        }));
                    }
                },
            };
            if let Some(log) = &audit {
                let _ = log.record(&bradian_security::AuditEntry {
                    timestamp_ms: now_ms(),
                    principal_id: principal_id.clone(),
                    action: "execute_rows".into(),
                    target: target.clone(),
                    plan_fingerprint: None,
                    detail: Some(truncate_sql(&sql)),
                    duration_ms: Some(duration_ms),
                    duration_us: Some(duration_us),
                    rows_returned: Some(rows_returned),
                    affected_rows: None,
                    bytes_emitted: Some(bytes_emitted),
                    bytes_by_type: None,
                    cells_by_type: None,
                    deadline_ms,
                    cancel_cause: None,
                            phase_engine_us: Some(phase_engine_us),
                    principal_ou: principal_ou_at.clone(),
                                principal_ou_all: principal_ou_all_at.clone(),
                    principal_uri: principal_uri_at.clone(),
                    principal_sans: principal_sans_at.clone(),
                    expected_prefixes: Vec::new(),
                });
            }
            WireExecuteResponse::RowSet {
                columns, column_types, rows,
                rows_returned, bytes_emitted,
                duration_ms, duration_us,
                deadline_ms, cancel_cause: None,
                phase_engine_us,
            }
        }
        Ok(SqlResultSet::Command { affected }) => {
            if let Some(log) = &audit {
                let _ = log.record(&bradian_security::AuditEntry {
                    timestamp_ms: now_ms(),
                    principal_id: principal_id.clone(),
                    action: "execute_command".into(),
                    target: target.clone(),
                    plan_fingerprint: None,
                    detail: Some(truncate_sql(&sql)),
                    duration_ms: Some(duration_ms),
                    duration_us: Some(duration_us),
                    rows_returned: None,
                    affected_rows: Some(affected),
                    bytes_emitted: None,
                    bytes_by_type: None,
                    cells_by_type: None,
                    deadline_ms,
                    cancel_cause: None,
                            phase_engine_us: Some(phase_engine_us),
                    principal_ou: principal_ou_at.clone(),
                                principal_ou_all: principal_ou_all_at.clone(),
                    principal_uri: principal_uri_at.clone(),
                    principal_sans: principal_sans_at.clone(),
                    expected_prefixes: Vec::new(),
                });
            }
            WireExecuteResponse::Command {
                affected, duration_ms, duration_us, deadline_ms,
                phase_engine_us,
            }
        }
        Err(e) => {
            let message = format!("{e}");
            let cause = cancel_cause_value.clone();
            // The engine's Cancelled surfaces as an
            // error; stamp cancel_cause so the client
            // can distinguish deadline-fired from
            // ordinary errors.
            if let Some(log) = &audit {
                let _ = log.record(&bradian_security::AuditEntry {
                    timestamp_ms: now_ms(),
                    principal_id: principal_id.clone(),
                    action: "execute_error".into(),
                    target: target.clone(),
                    plan_fingerprint: None,
                    detail: Some(format!("err={message}; sql={}", truncate_sql(&sql))),
                    duration_ms: Some(duration_ms),
                    duration_us: Some(duration_us),
                    rows_returned: None,
                    affected_rows: None,
                    bytes_emitted: None,
                    bytes_by_type: None,
                    cells_by_type: None,
                    deadline_ms,
                    cancel_cause: cause.clone(),
                    phase_engine_us: Some(phase_engine_us),
                    principal_ou: principal_ou_at.clone(),
                                principal_ou_all: principal_ou_all_at.clone(),
                    principal_uri: principal_uri_at.clone(),
                    principal_sans: principal_sans_at.clone(),
                    expected_prefixes: Vec::new(),
                });
            }
            WireExecuteResponse::ErrorMsg {
                code: if cause.as_deref() == Some("deadline") { 5 } else { 1 },
                message,
                duration_ms, duration_us,
                phase_engine_us,
                deadline_ms, cancel_cause: cause,
            }
        }
    };
    Ok(Json(response))
}

// ---------- ADR 0395: NDJSON streaming SQL bridge ----------

/// One frame of the streaming response. Serialized
/// one per line, newline-terminated. `header` always
/// comes first (unless `error` fires before the scan
/// starts); `row` repeats; `end` (or `error`) closes
/// the stream.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WireStreamFrame {
    Header {
        columns: Vec<String>,
        column_types: Vec<crate::wire::WireType>,
        #[serde(skip_serializing_if = "Option::is_none")]
        deadline_ms: Option<u64>,
    },
    Row {
        row: Vec<crate::wire::WireValue>,
    },
    End {
        rows_returned: u64,
        bytes_emitted: u64,
        duration_ms: u64,
        duration_us: u64,
        /// ADR 0398 — microseconds inside the engine.
        phase_engine_us: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        cancel_cause: Option<String>,
    },
    /// Non-SELECT path (INSERT / UPDATE / DELETE /
    /// DDL). No `header`/`row` precedes a `command`
    /// frame.
    Command {
        affected: u64,
        duration_ms: u64,
        duration_us: u64,
        /// ADR 0398 — microseconds inside the engine.
        phase_engine_us: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        deadline_ms: Option<u64>,
    },
    Error {
        code: u32,
        message: String,
        duration_ms: u64,
        duration_us: u64,
        /// ADR 0398 — microseconds inside the engine.
        phase_engine_us: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        deadline_ms: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        cancel_cause: Option<String>,
    },
}

async fn wire_stream(
    State(state): State<SharedState>,
    axum::Extension(principal): axum::Extension<bradian_security::Principal>,
    xfcc: Option<axum::Extension<crate::auth::XfccDetails>>,
    Json(req): Json<WireExecuteRequest>,
) -> Result<axum::response::Response, ApiErrorResponse> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use bradian_relational::sql::SqlResultSet;

    let engine = state.sql_engine.read().clone();
    let Some(engine) = engine else {
        return Err(ApiErrorResponse {
            status: StatusCode::SERVICE_UNAVAILABLE,
            body: crate::error::ApiError::new("sql_engine_unavailable",
                "no SqlEngine is attached; call ServerState::attach_sql_engine() at startup"),
        });
    };
    let audit = state.audit.read().clone();
    let memory_pressure = state.memory_pressure.read().clone();
    let deadline_ms = req.deadline_ms;
    let request_id = req.request_id.clone();
    let sql = req.sql;

    let cancel_flag = Arc::new(AtomicBool::new(false));
    let cancel_cause = Arc::new(parking_lot::Mutex::new(None::<String>));
    let completed = Arc::new(AtomicBool::new(false));

    // Mirror ADR 0394's inflight registry; same Drop
    // guard lifetime as /execute.
    if let Some(id) = &request_id {
        state.inflight_requests.lock()
            .insert(id.clone(), cancel_flag.clone());
    }

    let deadline_task = deadline_ms.map(|ms| {
        let completed = completed.clone();
        let flag = cancel_flag.clone();
        let cause = cancel_cause.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
            if !completed.load(Ordering::SeqCst) {
                *cause.lock() = Some("deadline".into());
                flag.store(true, Ordering::SeqCst);
            }
        })
    });

    let start = std::time::Instant::now();
    let control = bradian_relational::runtime_limits::ScanControl
        ::with_shared_cancel(cancel_flag.clone());
    let engine_for_blocking = engine.clone();
    let sql_for_blocking = sql.clone();
    // ADR 0398 — engine-phase timer around
    // execute_with_control.
    let engine_start = std::time::Instant::now();
    let result = tokio::task::spawn_blocking(move || {
        engine_for_blocking.execute_with_control(&sql_for_blocking, &control)
    }).await
      .map_err(|_| ApiErrorResponse {
          status: StatusCode::INTERNAL_SERVER_ERROR,
          body: crate::error::ApiError::new("wire_stream_panic",
              "wire_stream task panicked"),
      })?;
    let phase_engine_us = engine_start.elapsed().as_micros() as u64;
    let elapsed = start.elapsed();
    let duration_ms = elapsed.as_millis() as u64;
    let duration_us = elapsed.as_micros() as u64;
    completed.store(true, Ordering::SeqCst);
    if let Some(t) = deadline_task { t.abort(); }

    // Unregister the inflight id — same Drop-guard
    // semantics as /execute, done explicitly here
    // since the handler returns a streaming Response
    // (not a Response<T> owned by the function).
    if let Some(id) = &request_id {
        state.inflight_requests.lock().remove(id);
    }
    {
        let mut cause = cancel_cause.lock();
        if cause.is_none() && cancel_flag.load(Ordering::SeqCst) {
            *cause = Some("client".into());
        }
    }
    let cancel_cause_value = cancel_cause.lock().clone();
    let principal_id = principal.id.clone();
    let (principal_ou_at, principal_ou_all_at, principal_uri_at, principal_sans_at) = match &xfcc {
        Some(axum::Extension(d)) => (d.ou.clone(), d.ou_all.clone(), d.uri.clone(), d.sans.clone()),
        None => (None, Vec::new(), None, Vec::new()),
    };
    let target = audit_target_of(&sql);

    // ADR 0395 + 0404 — collect frames as a list;
    // `ndjson_response` yields each as its own HTTP
    // chunk via `Body::from_stream` so the browser
    // can render the header + first rows as each
    // chunk arrives instead of waiting on the full
    // Content-Length. The engine is still
    // materialized (ADR 0399 shim); peak server-side
    // memory is unchanged.
    let mut body: Vec<WireStreamFrame> = Vec::new();
    let push = |body: &mut Vec<WireStreamFrame>, frame: WireStreamFrame| {
        body.push(frame);
    };
    match result {
        Ok(SqlResultSet::Rows { columns, rows, column_types: engine_types }) => {
            let rows: Vec<Vec<crate::wire::WireValue>> = rows.into_iter()
                .map(|r| r.into_iter().map(crate::wire::WireValue::from).collect())
                .collect();
            let bytes_emitted: u64 =
                (columns.iter().map(|c| c.len()).sum::<usize>()
                    + rows.iter().flatten()
                        .map(crate::wire::wire_value_bytes_pub).sum::<usize>()) as u64;
            let rows_returned = rows.len() as u64;
            let column_types: Vec<crate::wire::WireType> =
                if engine_types.len() == columns.len() {
                    engine_types.into_iter()
                        .map(crate::wire::wire_type_from_data_type_pub)
                        .collect()
                } else {
                    crate::wire::infer_column_types_pub(&columns, &rows)
                };
            // ADR 0394 — pressure gate still applies.
            // Refusal replaces the whole stream with
            // a single error frame; no header lands.
            if let Some(h) = &memory_pressure {
                if let Err(e) = h.admit(bytes_emitted as usize) {
                    let msg = format!("{e}");
                    if let Some(log) = &audit {
                        let _ = log.record(&bradian_security::AuditEntry {
                            timestamp_ms: now_ms(),
                            principal_id: principal_id.clone(),
                            action: "pressure_deny".into(),
                            target: target.clone(),
                            plan_fingerprint: None,
                            detail: Some(truncate_sql(&sql)),
                            duration_ms: Some(duration_ms),
                            duration_us: Some(duration_us),
                            rows_returned: None,
                            affected_rows: None,
                            bytes_emitted: Some(bytes_emitted),
                            bytes_by_type: None,
                            cells_by_type: None,
                            deadline_ms,
                            cancel_cause: Some("pressure_deny".into()),
                            phase_engine_us: Some(phase_engine_us),
                            principal_ou: principal_ou_at.clone(),
                                principal_ou_all: principal_ou_all_at.clone(),
                            principal_uri: principal_uri_at.clone(),
                            principal_sans: principal_sans_at.clone(),
                            expected_prefixes: Vec::new(),
                        });
                    }
                    push(&mut body, WireStreamFrame::Error {
                        code: 4,
                        message: msg,
                        duration_ms, duration_us,
                        deadline_ms,
                        cancel_cause: Some("pressure_deny".into()),
                phase_engine_us,
                    });
                    return Ok(ndjson_response(body));
                }
            }
            push(&mut body, WireStreamFrame::Header {
                columns: columns.clone(),
                column_types,
                deadline_ms,
            });
            for row in &rows {
                push(&mut body, WireStreamFrame::Row { row: row.clone() });
            }
            push(&mut body, WireStreamFrame::End {
                rows_returned, bytes_emitted,
                duration_ms, duration_us,
                cancel_cause: None,
                phase_engine_us,
            });
            if let Some(log) = &audit {
                let _ = log.record(&bradian_security::AuditEntry {
                    timestamp_ms: now_ms(),
                    principal_id: principal_id.clone(),
                    action: "execute_rows".into(),
                    target: target.clone(),
                    plan_fingerprint: None,
                    detail: Some(truncate_sql(&sql)),
                    duration_ms: Some(duration_ms),
                    duration_us: Some(duration_us),
                    rows_returned: Some(rows_returned),
                    affected_rows: None,
                    bytes_emitted: Some(bytes_emitted),
                    bytes_by_type: None,
                    cells_by_type: None,
                    deadline_ms,
                    cancel_cause: None,
                            phase_engine_us: Some(phase_engine_us),
                    principal_ou: principal_ou_at.clone(),
                                principal_ou_all: principal_ou_all_at.clone(),
                    principal_uri: principal_uri_at.clone(),
                    principal_sans: principal_sans_at.clone(),
                    expected_prefixes: Vec::new(),
                });
            }
        }
        Ok(SqlResultSet::Command { affected }) => {
            push(&mut body, WireStreamFrame::Command {
                affected, duration_ms, duration_us, deadline_ms,
                phase_engine_us,
            });
            if let Some(log) = &audit {
                let _ = log.record(&bradian_security::AuditEntry {
                    timestamp_ms: now_ms(),
                    principal_id: principal_id.clone(),
                    action: "execute_command".into(),
                    target: target.clone(),
                    plan_fingerprint: None,
                    detail: Some(truncate_sql(&sql)),
                    duration_ms: Some(duration_ms),
                    duration_us: Some(duration_us),
                    rows_returned: None,
                    affected_rows: Some(affected),
                    bytes_emitted: None,
                    bytes_by_type: None,
                    cells_by_type: None,
                    deadline_ms,
                    cancel_cause: None,
                            phase_engine_us: Some(phase_engine_us),
                    principal_ou: principal_ou_at.clone(),
                                principal_ou_all: principal_ou_all_at.clone(),
                    principal_uri: principal_uri_at.clone(),
                    principal_sans: principal_sans_at.clone(),
                    expected_prefixes: Vec::new(),
                });
            }
        }
        Err(e) => {
            let message = format!("{e}");
            let cause = cancel_cause_value.clone();
            if let Some(log) = &audit {
                let _ = log.record(&bradian_security::AuditEntry {
                    timestamp_ms: now_ms(),
                    principal_id: principal_id.clone(),
                    action: "execute_error".into(),
                    target: target.clone(),
                    plan_fingerprint: None,
                    detail: Some(format!("err={message}; sql={}", truncate_sql(&sql))),
                    duration_ms: Some(duration_ms),
                    duration_us: Some(duration_us),
                    rows_returned: None,
                    affected_rows: None,
                    bytes_emitted: None,
                    bytes_by_type: None,
                    cells_by_type: None,
                    deadline_ms,
                    cancel_cause: cause.clone(),
                    phase_engine_us: Some(phase_engine_us),
                    principal_ou: principal_ou_at.clone(),
                                principal_ou_all: principal_ou_all_at.clone(),
                    principal_uri: principal_uri_at.clone(),
                    principal_sans: principal_sans_at.clone(),
                    expected_prefixes: Vec::new(),
                });
            }
            push(&mut body, WireStreamFrame::Error {
                code: if cause.as_deref() == Some("deadline") { 5 } else { 1 },
                message,
                duration_ms, duration_us,
                phase_engine_us,
                deadline_ms, cancel_cause: cause,
            });
        }
    }
    Ok(ndjson_response(body))
}

/// ADR 0404 — turn a materialized frame list into
/// a true chunked-transfer HTTP response. Each
/// frame is serialized to its own `Bytes` chunk and
/// yielded through `futures_util::stream::iter`;
/// axum's `Body::from_stream` writes each chunk
/// independently so a browser renders the header +
/// first rows as they arrive rather than waiting on
/// a full Content-Length.
///
/// Peak server memory is unchanged — the engine
/// still materializes above us (ADR 0399 shim). The
/// benefit is transport: no more "wait for the
/// whole body" latency on large result sets.
fn ndjson_response(frames: Vec<WireStreamFrame>) -> axum::response::Response {
    use axum::http::header;
    use axum::body::Bytes;
    let chunks: Vec<Result<Bytes, std::convert::Infallible>> = frames.into_iter()
        .map(|frame| {
            let mut line = serde_json::to_vec(&frame)
                .expect("WireStreamFrame is Serialize-infallible");
            line.push(b'\n');
            Ok(Bytes::from(line))
        })
        .collect();
    let stream = futures_util::stream::iter(chunks);
    axum::response::Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/x-ndjson")
        .body(axum::body::Body::from_stream(stream))
        .expect("static headers are valid")
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn truncate_sql(sql: &str) -> String {
    const MAX: usize = 400;
    if sql.len() <= MAX { return sql.into(); }
    let mut s = sql[..MAX].to_string();
    s.push('…');
    s
}

fn audit_target_of(sql: &str) -> String {
    // Same first-token heuristic the wire handler uses
    // (ADR 0339 §target field).
    let first = sql.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
    match first.as_str() {
        "select" | "insert" | "update" | "delete"
        | "create" | "drop"   | "alter"  => first,
        _ => "unknown".into(),
    }
}

/// Serve the API alongside a built static UI. `ui_dir` must contain `index.html` plus
/// Vite build output. Non-API paths resolve to `index.html` so SPA routing works.
pub fn router_with_static_ui(state: SharedState, ui_dir: std::path::PathBuf) -> Router {
    let index = ui_dir.join("index.html");
    let fallback = tower_http::services::ServeFile::new(index);
    let static_service = tower_http::services::ServeDir::new(ui_dir)
        .append_index_html_on_directories(true)
        .fallback(fallback);
    api_router(state).fallback_service(static_service)
}

async fn healthz() -> impl IntoResponse {
    (StatusCode::OK, Json(json!({ "status": "ok" })))
}

async fn engine_health(State(state): State<SharedState>) -> impl IntoResponse {
    let partitions = state.engine.list_partitions();
    Json(json!({
        "status": "ok",
        "catalog_revision": state.engine.catalog.revision().to_string(),
        "partitions_open": partitions.len(),
        "query_history_size": state.query_history.read().len(),
    }))
}

async fn catalog_summary(State(state): State<SharedState>) -> impl IntoResponse {
    Json(json!({
        "revision": state.engine.catalog.revision().to_string(),
    }))
}

#[derive(Serialize, Deserialize)]
struct FreshnessParams {
    dataset: String,
    partition: String,
}

async fn freshness(
    State(state): State<SharedState>,
    Json(params): Json<FreshnessParams>,
) -> Result<impl IntoResponse, ApiErrorResponse> {
    let partition = state.engine.get_partition(&params.dataset, &params.partition)?;
    let segments = partition.visible_segments();
    let max_watermark = segments.iter().map(|s| s.watermark_ms).max().unwrap_or(0);
    let data_revision = segments.iter().map(|s| s.data_revision).max().unwrap_or(0);
    Ok(Json(json!({
        "dataset": params.dataset,
        "partition": params.partition,
        "watermark_ms": max_watermark,
        "data_revision": data_revision,
        "segment_count": segments.len(),
    })))
}

#[derive(Serialize, Deserialize, Debug)]
struct QueryEnvelope {
    pub request: QueryRequest,
}

#[derive(Clone, Serialize)]
pub(crate) struct QueryEnvelopeResponse {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    pub provenance: bradian_core::Provenance,
    pub metrics: bradian_runtime::budget::Snapshot,
}

async fn run_query(
    State(state): State<SharedState>,
    Json(envelope): Json<QueryEnvelope>,
) -> Result<impl IntoResponse, ApiErrorResponse> {
    let started = std::time::Instant::now();
    let started_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let response = execute_request(&state, &envelope.request)?;
    let duration_ms = started.elapsed().as_millis() as u64;
    let id = QUERY_SEQ.fetch_add(1, Ordering::Relaxed);
    state.query_history.write().push(QueryHistoryEntry {
        id,
        started_at_ms: started_ms,
        duration_ms,
        scanned_rows: response.metrics.scanned_rows,
        output_rows: response.metrics.output_rows,
    });
    Ok(Json(response))
}

async fn explain_query(
    State(state): State<SharedState>,
    Json(envelope): Json<QueryEnvelope>,
) -> Result<impl IntoResponse, ApiErrorResponse> {
    let plan = build_plan(&state, &envelope.request)?;
    let rev = state.engine.catalog.revision().to_string();
    let plan_doc = bradian_planner::explain::explain(&plan, &rev);
    Ok(Json(plan_doc))
}

#[derive(Serialize, Deserialize, Debug)]
struct DrilldownRequest {
    pub request: QueryRequest,
    #[serde(default)]
    pub drill_filters: Vec<bradian_planner::dsl::FilterSpec>,
    #[serde(default = "default_drill_limit")]
    pub limit: usize,
}

fn default_drill_limit() -> usize {
    1_000
}

async fn drilldown(
    State(state): State<SharedState>,
    Json(body): Json<DrilldownRequest>,
) -> Result<impl IntoResponse, ApiErrorResponse> {
    let mut request = body.request;
    match &mut request {
        QueryRequest::Aggregate(aq) => {
            aq.filters.extend(body.drill_filters);
            aq.limit = Some(body.limit.min(10_000));
        }
        QueryRequest::ProgramIndicator(piq) => {
            piq.filters.extend(body.drill_filters);
            piq.limit = Some(body.limit.min(10_000));
        }
    }
    let response = execute_request(&state, &request)?;
    Ok(Json(response))
}

/// Registered analytical data product. Published alongside a materialised view.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DataProduct {
    pub id: String,
    pub owner: String,
    pub grain: Vec<String>,
    pub measures: Vec<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub consumers: Vec<String>,
    pub freshness_contract: FreshnessContract,
    #[serde(default)]
    pub sample_query: Option<QueryRequest>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FreshnessContract {
    pub max_staleness_seconds: u64,
    pub consistency: bradian_core::ConsistencyMode,
}

async fn list_data_products(State(state): State<SharedState>) -> impl IntoResponse {
    let catalogue = state.data_products.read();
    let out: Vec<DataProduct> = catalogue.values().cloned().collect();
    Json(out)
}

async fn register_data_product(
    State(state): State<SharedState>,
    Json(product): Json<DataProduct>,
) -> Result<impl IntoResponse, ApiErrorResponse> {
    if product.id.is_empty() {
        return Err(bradian_core::BradianError::invalid_value("data product id is required").into());
    }
    state
        .data_products
        .write()
        .insert(product.id.clone(), product.clone());
    Ok(Json(product))
}

async fn get_data_product(
    State(state): State<SharedState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiErrorResponse> {
    state
        .data_products
        .read()
        .get(&id)
        .cloned()
        .map(Json)
        .ok_or_else(|| bradian_core::BradianError::NotFound(format!("data product {id}")).into())
}

async fn delete_data_product(
    State(state): State<SharedState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiErrorResponse> {
    let removed = state.data_products.write().remove(&id);
    if removed.is_none() {
        return Err(bradian_core::BradianError::NotFound(format!("data product {id}")).into());
    }
    Ok(StatusCode::NO_CONTENT)
}

// ── Bulk ingest (used by the DHIS2 analytics-table rebuild) ─────────────────

#[derive(Serialize, Deserialize, Debug)]
pub struct IngestBatchRequest {
    pub dataset: String,
    pub partition: String,
    pub changes: Vec<bradian_ingest::Change>,
}

#[derive(Serialize, Debug)]
pub struct IngestBatchResponse {
    pub applied: u64,
    pub deletes: u64,
    pub dropped_stale: u64,
    pub quarantined: u64,
}

async fn ingest_batch(
    State(state): State<SharedState>,
    Json(body): Json<IngestBatchRequest>,
) -> Result<impl IntoResponse, ApiErrorResponse> {
    // Reach for the matching partition. Operators point DHIS2 at a dataset+partition
    // pair they created through the admin CLI; the ingest endpoint refuses unknown
    // partitions rather than silently creating one (STO-005 version fences live on the
    // partition, not on the ingest envelope).
    let partition = state.engine.get_partition(&body.dataset, &body.partition)?;
    let pk = partition
        .schema()
        .columns
        .iter()
        .take_while(|c| c.name != "value")
        .map(|c| c.name.clone())
        .collect::<Vec<_>>();
    let quarantine = bradian_ingest::QuarantineLog::open(partition.dir())?;
    let ingester = bradian_ingest::Ingester::new(partition.clone(), quarantine, pk);
    let report = ingester.apply_batch(&body.changes)?;
    Ok(Json(IngestBatchResponse {
        applied: report.accepted,
        deletes: report.deletes,
        dropped_stale: report.dropped_stale,
        quarantined: report.quarantined,
    }))
}

// ── Async jobs (API-003) ────────────────────────────────────────────────────

#[derive(Serialize, Deserialize, Debug)]
struct SubmitJobRequest {
    pub request: QueryRequest,
    #[serde(default)]
    pub submitted_by: Option<String>,
    /// Hard cap on the number of output rows the job may stash in its `result` payload.
    /// Jobs that produce more fail with a precise diagnostic instead of landing a
    /// pathologically large JSON blob in the registry. See [`DEFAULT_MAX_EXPORT_ROWS`].
    #[serde(default)]
    pub max_output_rows: Option<usize>,
}

/// Default cap on async-query output size — enough for the typical analytics export,
/// small enough that a misconfigured client cannot OOM the engine via the job registry.
pub const DEFAULT_MAX_EXPORT_ROWS: usize = 100_000;

async fn submit_async_query(
    State(state): State<SharedState>,
    Json(body): Json<SubmitJobRequest>,
) -> Result<impl IntoResponse, ApiErrorResponse> {
    let job_id = format!("job-{}", uuid_like());
    let state_clone = state.clone();
    let request = body.request.clone();
    let cap = body.max_output_rows.unwrap_or(DEFAULT_MAX_EXPORT_ROWS);
    let record = state.jobs.submit(
        job_id.clone(),
        "query",
        body.submitted_by,
        move |_cancel, progress| async move {
            progress.set(json!({"step": "planning", "max_output_rows": cap}));
            let response = tokio::task::spawn_blocking(move || {
                execute_request(&state_clone, &request)
            })
            .await
            .map_err(|e| bradian_core::BradianError::other(format!("spawn_blocking: {e}")))??;
            if response.rows.len() > cap {
                return Err(bradian_core::BradianError::invalid_value(format!(
                    "async query produced {} rows, exceeds max_output_rows={cap}; \
                     narrow the query or raise max_output_rows",
                    response.rows.len()
                )));
            }
            progress.set(json!({"step": "complete", "output_rows": response.metrics.output_rows}));
            serde_json::to_value(response).map_err(bradian_core::BradianError::from)
        },
    );
    Ok((StatusCode::ACCEPTED, Json(record)))
}

async fn list_jobs(State(state): State<SharedState>) -> impl IntoResponse {
    Json(state.jobs.list())
}

async fn get_job(
    State(state): State<SharedState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiErrorResponse> {
    state
        .jobs
        .get(&id)
        .map(Json)
        .ok_or_else(|| bradian_core::BradianError::NotFound(format!("job {id}")).into())
}

async fn cancel_job(
    State(state): State<SharedState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiErrorResponse> {
    state.jobs.cancel(&id)?;
    Ok(Json(json!({"id": id, "status": "CANCELLED"})))
}

fn uuid_like() -> String {
    let ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let salt = std::process::id() as u128;
    let digest = blake3::hash(&(ns ^ salt).to_le_bytes());
    let hex = digest.to_hex();
    hex[..16].to_string()
}

fn build_plan(state: &SharedState, request: &QueryRequest) -> BradianResult<LogicalPlan> {
    let (dataset, partition_id) = match request {
        QueryRequest::Aggregate(aq) => (aq.dataset.as_str().to_string(), aq.partition.clone()),
        QueryRequest::ProgramIndicator(piq) => {
            (piq.program.as_str().to_string(), piq.partition.clone())
        }
    };
    let partition = state.engine.get_partition(&dataset, &partition_id)?;
    let ctx = PlanContext {
        catalog: state.engine.catalog.clone(),
        options: PlanOptions::default(),
    };
    LogicalPlan::build(&ctx, request, partition)
}

pub(crate) fn execute_request(
    state: &SharedState,
    request: &QueryRequest,
) -> BradianResult<QueryEnvelopeResponse> {
    let plan = build_plan(state, request)?;
    let exec = ExecContext::default();
    let result = QueryExecutor::execute(&plan, &exec)?;
    let columns = result
        .batch
        .schema
        .columns
        .iter()
        .map(|c| c.name.clone())
        .collect::<Vec<_>>();
    let mut rows = Vec::with_capacity(result.batch.row_count());
    for r in 0..result.batch.row_count() {
        rows.push(result.batch.row_values(r)?);
    }
    Ok(QueryEnvelopeResponse {
        columns,
        rows,
        provenance: result.provenance,
        metrics: result.metrics,
    })
}
