//! Temporary fail-closed bootstrap administrator gate.
//! This is not a substitute for production identity, RBAC or TLS.
use axum::extract::{Request, State};
use axum::http::{header, HeaderName, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use crate::state::{SharedState, TrustedHeaderFormat};

pub async fn require_bootstrap_admin(
    State(state): State<SharedState>,
    mut request: Request,
    next: Next,
) -> Result<Response, Response> {
    let token = request.headers().get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|value| !value.is_empty());
    // ADR 0440 — bearer-missing and bearer-invalid
    // both map to a typed 401 JSON body
    // ({code:"unauthorized", message}) so clients
    // see the same {code, message} shape as the
    // SPIFFE 403 path (ADR 0427). The two sub-cases
    // get distinct messages so operators can tell
    // "no Authorization header" from "bad token"
    // without introducing a second code the client
    // would have to switch on.
    let mut principal = match token {
        None => {
            // ADR 0441 — bump before returning so
            // dashboards see every missing-bearer
            // attempt.
            // ADR 0459 — also bump the "missing"
            // sub-counter so operators can split
            // probe/health-check noise from
            // credential-scanning.
            state.bearer_unauthorized_total
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            state.bearer_unauthorized_missing_total
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return Err(crate::error::ApiErrorResponse {
                status: StatusCode::UNAUTHORIZED,
                body: crate::error::ApiError::new("unauthorized",
                    "missing Authorization: Bearer <token> header"),
            }.into_response());
        }
        Some(value) => match state.api_tokens.resolve(value) {
            Some(p) => p,
            None    => {
                // ADR 0459 — "invalid bearer"
                // sub-counter + aggregate.
                state.bearer_unauthorized_total
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                state.bearer_unauthorized_invalid_total
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                return Err(crate::error::ApiErrorResponse {
                    status: StatusCode::UNAUTHORIZED,
                    body: crate::error::ApiError::new("unauthorized",
                        "invalid bearer token"),
                }.into_response());
            }
        },
    };
    if !matches!(principal.role, bradian_security::Role::Administrator) {
        // ADR 0440 — non-admin role → typed 403
        // JSON body (matches the SPIFFE 403 shape).
        // ADR 0441 — separate counter from SPIFFE
        // rejections so operators can distinguish
        // the two gates.
        state.forbidden_non_admin_total
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        return Err(crate::error::ApiErrorResponse {
            status: StatusCode::FORBIDDEN,
            body: crate::error::ApiError::new("forbidden",
                "administrator role required"),
        }.into_response());
    }
    // ADR 0400 + 0402 — trusted-upstream mTLS
    // principal override. When configured, read
    // the header per its format and override the
    // principal's id. The admin bearer still
    // gates access.
    let cfg = state.trusted_principal_header.read().clone();
    if let Some(cfg) = cfg {
        if let Ok(name) = HeaderName::try_from(cfg.name.as_str()) {
            if let Some(raw) = request.headers().get(&name)
                .and_then(|v| v.to_str().ok())
            {
                // ADR 0416 — when the format is
                // XfccSubjectCn, pull the full
                // XfccDetails so handlers can surface
                // OU + URI in audit. Other formats
                // only yield CN.
                let (cn, details): (Option<String>, Option<XfccDetails>) = match cfg.format {
                    TrustedHeaderFormat::Raw => {
                        let trimmed = raw.trim();
                        if trimmed.is_empty() { (None, None) }
                        else { (Some(trimmed.to_string()), None) }
                    }
                    TrustedHeaderFormat::XfccSubjectCn => {
                        match parse_xfcc_full(raw) {
                            Some(d) => (Some(d.cn.clone()), Some(d)),
                            None    => (None, None),
                        }
                    }
                    TrustedHeaderFormat::SubjectDnCn => {
                        // ADR 0417 — pull OU alongside
                        // CN. Reuse the `XfccDetails`
                        // storage so handlers extract
                        // from one extension type
                        // regardless of which format
                        // the operator attached.
                        //
                        // ADR 0421 — if a sibling
                        // SAN-URI header is configured,
                        // pick up the URI from THAT
                        // header (nginx's two-header
                        // convention for
                        // ssl-client-s-dn +
                        // ssl-client-san-uri).
                        match parse_subject_dn_full(raw) {
                            Some(d) => {
                                // ADR 0421 single-value / ADR
                                // 0435 multi-value: pick the
                                // FIRST non-empty entry when
                                // nginx forwards a
                                // comma-separated SAN list.
                                // Per nginx convention (if
                                // configured with
                                // `$ssl_client_san`) the
                                // first is the primary
                                // identity.
                                let sans: Vec<String> = state.trusted_san_uri_header.read()
                                    .as_ref()
                                    .and_then(|cfg|
                                        HeaderName::try_from(cfg.name.as_str()).ok()
                                            .and_then(|hn| request.headers().get(&hn).cloned()))
                                    .and_then(|v| v.to_str().ok().map(|s| s.to_string()))
                                    .map(|raw| {
                                        // ADR 0446 — strip
                                        // nginx's type tag per
                                        // entry; ADR 0447 —
                                        // collect ALL non-empty
                                        // entries so audit can
                                        // surface the full SAN
                                        // set.
                                        raw.split(',')
                                            .map(|p| strip_san_type_prefix(p.trim()).to_string())
                                            .filter(|s| !s.is_empty())
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                let uri = sans.first().cloned();
                                (Some(d.cn.clone()),
                                    Some(XfccDetails {
                                        cn: d.cn,
                                        ou: d.ou,
                                        ou_all: d.ou_all,
                                        uri,
                                        sans,
                                    }))
                            }
                            None => (None, None),
                        }
                    }
                };
                if let Some(cn) = cn {
                    principal.id = cn;
                }
                if let Some(mut d) = details {
                    // ADR 0418 — enforce SPIFFE
                    // trust-domain allow-list.
                    // Non-matching URIs are
                    // suppressed from audit so the
                    // log doesn't carry workload
                    // identities from untrusted
                    // zones. CN + OU still apply.
                    // ADR 0462 — compute the effective
                    // allow-list up front. ADR 0454
                    // extras alone can gate when the
                    // primary is cleared at runtime
                    // (ADR 0461 + 0462). Empty list =
                    // gate dormant (no SPIFFE
                    // configured).
                    let primary_trust = state.trusted_spiffe_trust_domain.read().clone();
                    let mut expected_prefixes: Vec<String> = Vec::new();
                    if let Some(trust) = &primary_trust {
                        expected_prefixes.push(format!("spiffe://{trust}/"));
                    }
                    for extra in state.extra_spiffe_trust_domains.read().iter() {
                        expected_prefixes.push(format!("spiffe://{extra}/"));
                    }
                    // ADR 0463 — fail-closed on
                    // empty allow-list when the
                    // opt-in flag is set and the
                    // request carries a forwarded
                    // URI. Rejects before the gate
                    // even considers matching.
                    if expected_prefixes.is_empty()
                        && *state.require_spiffe_allow_list.read()
                        && d.uri.is_some()
                    {
                        // ADR 0424 aggregate + ADR
                        // 0464 dedicated sub-counter.
                        state.spiffe_rejected_total
                            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        state.spiffe_allow_list_empty_total
                            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        if let Some(log) = state.audit.read().clone() {
                            let now_ms = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|dur| dur.as_millis() as i64).unwrap_or(0);
                            let _ = log.record(&bradian_security::AuditEntry {
                                timestamp_ms: now_ms,
                                principal_id: d.cn.clone(),
                                action: "spiffe_rejected".into(),
                                target: "trust-domain".into(),
                                plan_fingerprint: None,
                                detail: Some("empty allow-list (ADR 0463 fail-closed)".into()),
                                duration_ms: None,
                                duration_us: None,
                                rows_returned: None,
                                affected_rows: None,
                                bytes_emitted: None,
                                bytes_by_type: None,
                                cells_by_type: None,
                                deadline_ms: None,
                                cancel_cause: Some("spiffe_mismatch".into()),
                                phase_engine_us: None,
                                principal_ou: d.ou.clone(),
                                principal_ou_all: d.ou_all.clone(),
                                principal_uri: None,
                                principal_sans: Vec::new(),
                                expected_prefixes: Vec::new(),
                            });
                        }
                        return Err(crate::error::ApiErrorResponse {
                            status: StatusCode::FORBIDDEN,
                            body: crate::error::ApiError::new(
                                "spiffe_allow_list_empty",
                                "SPIFFE URI forwarded but no trust-domain allow-list configured"),
                        }.into_response());
                    }
                    if !expected_prefixes.is_empty() {
                        if let Some(uri) = &d.uri {
                            // ADR 0454 — union of primary
                            // + additional trust domains.
                            // Federation deployments can
                            // register one zone per
                            // cluster; a URI matches if
                            // it starts with ANY prefix.
                            let primary_matches = expected_prefixes.iter()
                                .any(|p| uri.starts_with(p.as_str()));
                            // ADR 0452 — when the opt-in
                            // match-any-SAN flag is set, the
                            // gate accepts the request if ANY
                            // SAN in principal_sans (ADR 0447)
                            // starts with ANY trusted prefix.
                            // Default (false) preserves the
                            // original primary-URI-only check.
                            // ADR 0453 — when match-any
                            // accepts via a SECONDARY SAN
                            // (primary didn't match), rewrite
                            // principal_uri to that SAN so
                            // audit records the trusted
                            // identity instead of the
                            // arbitrary first SAN.
                            let any_san_match = if *state.spiffe_trust_match_any_san.read() {
                                d.sans.iter()
                                    .find(|s| expected_prefixes.iter()
                                        .any(|p| s.starts_with(p.as_str())))
                                    .cloned()
                            } else {
                                None
                            };
                            if !primary_matches && any_san_match.is_none() {
                                // ADR 0422 — strict mode
                                // rejects the request;
                                // default (false) drops
                                // the URI and serves.
                                if *state.reject_on_spiffe_mismatch.read() {
                                    // ADR 0424 — bump the
                                    // Prometheus counter
                                    // before writing audit
                                    // + returning 403.
                                    // ADR 0465 — also bump the
                                    // strict-mode sub-counter
                                    // so operators see the
                                    // partition
                                    // strict + empty = aggregate.
                                    state.spiffe_rejected_total
                                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                    state.spiffe_rejected_strict_total
                                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                    // ADR 0423 — preserve a
                                    // server-side trace of
                                    // the rejected request
                                    // BEFORE returning 403,
                                    // so operators can
                                    // investigate / alert.
                                    if let Some(log) = state.audit.read().clone() {
                                        let now_ms = std::time::SystemTime::now()
                                            .duration_since(std::time::UNIX_EPOCH)
                                            .map(|d| d.as_millis() as i64).unwrap_or(0);
                                        let _ = log.record(&bradian_security::AuditEntry {
                                            timestamp_ms: now_ms,
                                            principal_id: d.cn.clone(),
                                            action: "spiffe_rejected".into(),
                                            target: "trust-domain".into(),
                                            plan_fingerprint: None,
                                            detail: Some(
                                                format_rejection_detail(uri, &expected_prefixes)),
                                            duration_ms: None,
                                            duration_us: None,
                                            rows_returned: None,
                                            affected_rows: None,
                                            bytes_emitted: None,
                                            bytes_by_type: None,
                                            cells_by_type: None,
                                            deadline_ms: None,
                                            cancel_cause: Some("spiffe_mismatch".into()),
                                            phase_engine_us: None,
                                            principal_ou: d.ou.clone(),
                                            principal_ou_all: d.ou_all.clone(),
                                            principal_uri: None,
                                            principal_sans: Vec::new(),
                                            expected_prefixes: expected_prefixes.clone(),
                                        });
                                    }
                                    // ADR 0426 — typed JSON
                                    // body alongside the
                                    // 403.
                                    // ADR 0427 — the URI is
                                    // caller-controlled;
                                    // length-cap so a
                                    // 1 MiB header can't
                                    // balloon the error
                                    // body.
                                    let safe_uri = truncate_uri_for_error(uri);
                                    // ADR 0445 — hash the RAW
                                    // (un-truncated) URI so
                                    // operators hashing the
                                    // audited value get the
                                    // same digest. The length-
                                    // capped message stays as-
                                    // is; the hash is a
                                    // separate field that
                                    // never balloons.
                                    return Err(crate::error::ApiErrorResponse {
                                        status: StatusCode::FORBIDDEN,
                                        body: crate::error::ApiError::new(
                                            "spiffe_trust_mismatch",
                                            format_rejection_message(&safe_uri, &expected_prefixes))
                                            .with_uri_hash(uri),
                                    }.into_response());
                                }
                                // ADR 0425 — fail-soft
                                // suppression also bumps a
                                // counter so operators see
                                // when the default mode is
                                // dropping URIs silently.
                                state.spiffe_suppressed_total
                                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                // ADR 0428 — mirror ADR 0423's
                                // per-request audit on the
                                // fail-soft path too, so SIEM
                                // investigation isn't blind to
                                // the specific attempts that
                                // got dropped silently.
                                if let Some(log) = state.audit.read().clone() {
                                    let now_ms = std::time::SystemTime::now()
                                        .duration_since(std::time::UNIX_EPOCH)
                                        .map(|d| d.as_millis() as i64).unwrap_or(0);
                                    let safe_uri = truncate_uri_for_error(uri);
                                    let _ = log.record(&bradian_security::AuditEntry {
                                        timestamp_ms: now_ms,
                                        principal_id: d.cn.clone(),
                                        action: "spiffe_suppressed".into(),
                                        target: "trust-domain".into(),
                                        plan_fingerprint: None,
                                        detail: Some(
                                            format_rejection_detail(&safe_uri, &expected_prefixes)),
                                        duration_ms: None,
                                        duration_us: None,
                                        rows_returned: None,
                                        affected_rows: None,
                                        bytes_emitted: None,
                                        bytes_by_type: None,
                                        cells_by_type: None,
                                        deadline_ms: None,
                                        cancel_cause: Some("spiffe_mismatch".into()),
                                        phase_engine_us: None,
                                        principal_ou: d.ou.clone(),
                                        principal_ou_all: d.ou_all.clone(),
                                        principal_uri: None,
                                        principal_sans: Vec::new(),
                                        expected_prefixes: expected_prefixes.clone(),
                                    });
                                }
                                d.uri = None;
                            } else if let Some(matched) = any_san_match {
                                // ADR 0453 — primary didn't
                                // match but a secondary SAN
                                // did. Rewrite principal_uri
                                // to the matched SPIFFE
                                // identity so audit records
                                // which workload was actually
                                // trusted; principal_sans
                                // (ADR 0447) keeps the full
                                // list for reference.
                                // ADR 0454 — compare against
                                // the union of all trusted
                                // prefixes, not just the
                                // primary.
                                // ADR 0460 — count each
                                // rewrite so dashboards
                                // detect frequent fallback
                                // (= proxy misconfig).
                                if !primary_matches {
                                    d.uri = Some(matched);
                                    state.spiffe_rewrote_principal_uri_total
                                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                }
                            }
                        }
                    }
                    request.extensions_mut().insert(d);
                }
            }
        }
    }
    request.extensions_mut().insert(principal);
    Ok(next.run(request).await)
}

/// ADR 0402 — parse an Envoy-style
/// `x-forwarded-client-cert` header:
///
/// ```text
/// Hash=468ed...;Subject="CN=alice,O=acme,C=US";URI=...
/// ```
///
/// Chained proxies append entries separated by `,`
/// at the TOP level (outside Subject quotes):
///
/// ```text
/// Hash=a;Subject="CN=proxy,C=US", Hash=b;Subject="CN=alice,C=US"
/// ```
///
/// Per the RFC 7239 chain-of-proxies convention,
/// the LAST entry represents the furthest-in-chain
/// (origin client); we take that entry, find its
/// `Subject="..."`, and return the `CN=` value
/// until the next unquoted `,` or end.
///
/// Returns `None` when the header can't be parsed
/// (no Subject, no CN, unterminated quotes, etc.)
/// — the middleware falls back to the bearer-token
/// identity in that case, same as an absent
/// header.
#[allow(dead_code)] // ADR 0416 — the middleware uses parse_xfcc_full now; keep this thin accessor as the backward-compat surface for callers that only want the CN.
pub(crate) fn parse_xfcc_subject_cn(raw: &str) -> Option<String> {
    // Split top-level entries on unquoted ','. We
    // track whether we're inside a double-quoted
    // string so a `,` inside Subject="..." stays
    // with its entry.
    let entries = split_top_level(raw, ',');
    let last = entries.into_iter().last()?;
    // Within an entry, pairs are k=v separated by
    // unquoted ';'.
    let pairs = split_top_level(last.trim(), ';');
    for pair in pairs {
        let (k, v) = pair.split_once('=')?;
        if k.trim().eq_ignore_ascii_case("subject") {
            // Strip surrounding quotes if present.
            let subject = v.trim();
            let subject = subject.strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(subject);
            // Find CN=... until the next unquoted
            // ',' or end. DN components use RFC 4514
            // backslash escapes (CN=Doe\, John); use
            // the escape-aware splitter so an
            // escaped comma stays in its CN.
            for dn_pair in split_dn_components(subject) {
                let (k2, v2) = dn_pair.split_once('=')?;
                if k2.trim().eq_ignore_ascii_case("cn") {
                    let cn = unescape_dn_value(v2.trim());
                    if cn.is_empty() { return None; }
                    return Some(cn);
                }
            }
        }
    }
    None
}

/// ADR 0415 — richer XFCC extract. In addition
/// to the ADR 0402 CN, pull the optional OU
/// (operator role hint — many deployments encode
/// "analyst" / "ops" / "admin" into the cert's
/// OU) and the optional SPIFFE URI (common in
/// Istio / Linkerd / Consul-Connect: the
/// `spiffe://trust-domain/workload-id` identity
/// attached to a workload's cert as a
/// SubjectAltName `URI=...` entry forwarded by
/// Envoy in the `URI=` XFCC key).
///
/// Returns `None` when a valid XFCC with CN
/// can't be parsed (same contract as
/// `parse_xfcc_subject_cn`). Operators who only
/// care about CN keep using the simpler
/// function; the auth middleware reads CN
/// today and future ADRs can thread OU / URI
/// into audit or RBAC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct XfccDetails {
    pub(crate) cn:  String,
    pub(crate) ou:  Option<String>,
    /// ADR 0442 — every OU= RDN in the order
    /// it appeared in the Subject. `ou` above
    /// is the FIRST one (backward-compat);
    /// this list is the complete multi-value
    /// set. Empty when the Subject had none.
    pub(crate) ou_all: Vec<String>,
    pub(crate) uri: Option<String>,
    /// ADR 0447 — every stripped SAN entry
    /// from the nginx sibling header, in
    /// header order. `uri` above is the
    /// FIRST entry (backward-compat).
    /// Empty on the XFCC path (URI= is
    /// single by spec) and when no SAN
    /// header is configured.
    pub(crate) sans: Vec<String>,
}

pub(crate) fn parse_xfcc_full(raw: &str) -> Option<XfccDetails> {
    let entries = split_top_level(raw, ',');
    let last = entries.into_iter().last()?;
    let pairs = split_top_level(last.trim(), ';');
    let mut cn: Option<String> = None;
    let mut ou_all: Vec<String> = Vec::new();
    let mut uri: Option<String> = None;
    for pair in pairs {
        let Some((k_raw, v_raw)) = pair.split_once('=') else { continue };
        let k = k_raw.trim();
        let v = v_raw.trim();
        if k.eq_ignore_ascii_case("subject") {
            let subject = v.strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(v);
            for dn_pair in split_dn_components(subject) {
                let Some((dk, dv)) = dn_pair.split_once('=') else { continue };
                let dk = dk.trim();
                let dv = unescape_dn_value(dv.trim());
                if dv.is_empty() { continue; }
                if dk.eq_ignore_ascii_case("cn") && cn.is_none() {
                    cn = Some(dv);
                } else if dk.eq_ignore_ascii_case("ou") {
                    ou_all.push(dv);
                }
            }
        } else if k.eq_ignore_ascii_case("uri") && uri.is_none() {
            let v = v.strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(v);
            if !v.is_empty() {
                uri = Some(v.to_string());
            }
        }
    }
    cn.map(|cn| {
        let ou = ou_all.first().cloned();
        // ADR 0447 — XFCC URI= is single by
        // spec; sans stays empty here. When
        // the uri is present we mirror it as
        // a one-element sans list so a single
        // audit field reflects the full set
        // regardless of header style.
        let sans = uri.iter().cloned().collect();
        XfccDetails { cn, ou, ou_all, uri, sans }
    })
}

/// ADR 0412 — parse a plain DN like
/// `CN=alice,O=acme,C=US` and return the CN
/// value. Matches nginx's `ssl-client-s-dn`
/// variable default shape. Case-insensitive on the
/// attribute name; whitespace around components
/// is tolerated. Returns `None` when the DN has
/// no CN attribute or the value is empty after
/// trimming.
#[allow(dead_code)] // ADR 0417 — the middleware uses parse_subject_dn_full now; keep this thin accessor as the backward-compat surface for callers that only want the CN.
pub(crate) fn parse_subject_dn_cn(raw: &str) -> Option<String> {
    parse_subject_dn_full(raw).map(|d| d.cn)
}

/// ADR 0417 — richer plain-DN parse. Pulls CN
/// and the optional OU out in a single pass so
/// callers can thread role attribution into
/// audit alongside the CN. Mirrors ADR 0415's
/// `parse_xfcc_full` for the nginx-style
/// `ssl-client-s-dn` input shape.
///
/// nginx doesn't typically forward a
/// SubjectAltName URI in the same header, so no
/// `uri` field — a dedicated ADR can add
/// multi-header support if operators report
/// needing SPIFFE on the nginx path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SubjectDnDetails {
    pub(crate) cn: String,
    pub(crate) ou: Option<String>,
    /// ADR 0442 — every OU= RDN; see
    /// `XfccDetails.ou_all`.
    pub(crate) ou_all: Vec<String>,
}

pub(crate) fn parse_subject_dn_full(raw: &str) -> Option<SubjectDnDetails> {
    let mut cn: Option<String> = None;
    let mut ou_all: Vec<String> = Vec::new();
    for dn_pair in split_dn_components(raw) {
        let Some((k, v)) = dn_pair.split_once('=') else { continue };
        let k = k.trim();
        let v = unescape_dn_value(v.trim());
        if v.is_empty() { continue; }
        if k.eq_ignore_ascii_case("cn") && cn.is_none() {
            cn = Some(v);
        } else if k.eq_ignore_ascii_case("ou") {
            ou_all.push(v);
        }
    }
    cn.map(|cn| {
        let ou = ou_all.first().cloned();
        SubjectDnDetails { cn, ou, ou_all }
    })
}

/// ADR 0413 — split a DN string on top-level
/// commas, honouring RFC 4514 backslash escapes
/// (`\,` and `\"`-inside-value) so an escaped
/// separator stays with its attribute value.
/// Returns borrowed slices into `s`; callers
/// unescape the value separately via
/// `unescape_dn_value`.
///
/// Behaviour:
/// - `CN=alice,O=acme` → `["CN=alice", "O=acme"]`
/// - `CN=Doe\, John,O=acme` →
///   `["CN=Doe\\, John", "O=acme"]`
/// - `CN="alice,bob",O=acme` →
///   `["CN=\"alice,bob\"", "O=acme"]`
///   (quoted strings keep their commas, same as
///   `split_top_level`).
fn split_dn_components(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut start = 0usize;
    let mut in_quote = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            // Skip the escape + escaped byte, whatever
            // it is. RFC 4514 allows \<char> and \XX
            // hex pairs; split-time we only care that
            // the next byte isn't a separator.
            i += 2;
            continue;
        }
        if in_quote {
            if b == b'"' { in_quote = false; }
        } else if b == b'"' {
            in_quote = true;
        } else if b == b',' {
            out.push(&s[start..i]);
            start = i + 1;
        }
        i += 1;
    }
    out.push(&s[start..]);
    out
}

/// ADR 0413 — unescape an RFC 4514 DN value.
/// Collapses `\<char>` → `<char>` and `\XX` →
/// `<hex-byte>` into a plain `String`. Preserves
/// trailing/leading whitespace already trimmed by
/// the caller. Invalid hex pairs round-trip as
/// literal `\` + the two chars so malformed DNs
/// never panic.
fn unescape_dn_value(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            if next.is_ascii_hexdigit() && i + 2 < bytes.len()
                && bytes[i + 2].is_ascii_hexdigit()
            {
                let hi = (next as char).to_digit(16).unwrap() as u8;
                let lo = (bytes[i + 2] as char).to_digit(16).unwrap() as u8;
                out.push((hi * 16 + lo) as char);
                i += 3;
                continue;
            }
            out.push(next as char);
            i += 2;
        } else {
            out.push(b as char);
            i += 1;
        }
    }
    out
}

/// Split `s` on `sep` at the top level, i.e.
/// ignoring occurrences inside `"..."` quoted
/// substrings. Backslash-escape inside a quoted
/// string is honoured so `"a\"b"` is one chunk.
/// ADR 0446 — strip nginx's `$ssl_client_san`
/// type-prefix convention so downstream code
/// sees the bare workload identity.
///
/// nginx typically emits:
///
/// ```text
/// URI:spiffe://cluster.local/ns/db/sa/alice
/// DNS:alice.internal
/// email:alice@acme
/// IP:10.0.0.1
/// ```
///
/// Returns the slice AFTER the first `:`
/// when the leading segment is one of the
/// known SAN-type prefixes
/// (ASCII-case-insensitive). Any other
/// value — including ones with no prefix,
/// or `spiffe://...` (which contains `:`
/// but not a type prefix) — is returned
/// verbatim.
///
/// Whitespace AFTER the stripped prefix is
/// also trimmed so `"URI: spiffe://x"`
/// yields `"spiffe://x"`.
pub(crate) fn strip_san_type_prefix(s: &str) -> &str {
    // Only strip well-known SAN type tokens.
    // "spiffe://..." must NOT be treated as a
    // type prefix even though its leading
    // segment ends in a colon.
    for prefix in ["URI:", "DNS:", "email:", "IP:"] {
        if s.len() >= prefix.len()
            && s[..prefix.len()].eq_ignore_ascii_case(prefix)
        {
            return s[prefix.len()..].trim_start();
        }
    }
    s
}

/// ADR 0427 — clamp a caller-supplied URI
/// before embedding it in an error message.
/// Headers can be up to ~8 KiB in practice;
/// bouncing the whole value back in a response
/// gives an attacker unlimited log-channel
/// amplification. 200 chars is long enough for
/// a real SPIFFE workload ID and a hash prefix
/// but caps worst-case error-body size.
/// ADR 0455 — render the expected-prefix set
/// in audit `detail` fields. Single-element
/// lists keep the ADR 0423/0428 shape
/// (`expected_prefix=spiffe://…/`); multi-element
/// lists enumerate every allow-listed zone
/// (`expected_prefixes=[spiffe://a/,spiffe://b/]`).
/// Backward-compat preserved for single-zone
/// deployments.
fn format_expected_prefixes(prefixes: &[String]) -> String {
    match prefixes.len() {
        0 => "expected_prefixes=[]".into(),
        1 => format!("expected_prefix={}", prefixes[0]),
        _ => format!("expected_prefixes=[{}]", prefixes.join(",")),
    }
}

/// ADR 0455 — compose the audit `detail` string.
/// Shape: `attempted_uri=<uri> <expected_prefixes>`.
fn format_rejection_detail(uri: &str, prefixes: &[String]) -> String {
    format!("attempted_uri={uri} {}", format_expected_prefixes(prefixes))
}

/// ADR 0455 — compose the 403 `message` string.
/// Matches ADR 0427 length-cap semantics; the
/// prefix list is small by construction.
/// Single-prefix path keeps the ADR 0426
/// phrasing byte-for-byte; multi-prefix path
/// names every zone.
fn format_rejection_message(safe_uri: &str, prefixes: &[String]) -> String {
    match prefixes.len() {
        0 => format!("forwarded URI {safe_uri} did not match any expected prefix"),
        1 => format!(
            "forwarded URI {safe_uri} did not match expected prefix {}",
            prefixes[0]),
        _ => format!(
            "forwarded URI {safe_uri} did not match expected prefixes [{}]",
            prefixes.join(",")),
    }
}

fn truncate_uri_for_error(uri: &str) -> String {
    const LIMIT: usize = 200;
    if uri.len() <= LIMIT {
        return uri.to_string();
    }
    // Char-boundary-safe truncate: walk forward
    // until we're at a boundary before LIMIT.
    let mut cut = LIMIT;
    while !uri.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", &uri[..cut])
}

fn split_top_level(s: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut start = 0usize;
    let mut in_quote = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if in_quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2; continue;
            }
            if b == b'"' { in_quote = false; }
        } else if b == b'"' {
            in_quote = true;
        } else if b == sep as u8 {
            out.push(&s[start..i]);
            start = i + 1;
        }
        i += 1;
    }
    out.push(&s[start..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_single_entry_subject_cn() {
        let got = parse_xfcc_subject_cn(
            r#"Hash=468ed;Subject="CN=alice,O=acme,C=US""#);
        assert_eq!(got.as_deref(), Some("alice"));
    }

    #[test]
    fn parse_chain_takes_last_entry() {
        let got = parse_xfcc_subject_cn(
            r#"Hash=a;Subject="CN=proxy,C=US", Hash=b;Subject="CN=bob,C=US""#);
        assert_eq!(got.as_deref(), Some("bob"));
    }

    #[test]
    fn parse_subject_without_cn_returns_none() {
        let got = parse_xfcc_subject_cn(r#"Hash=a;Subject="O=acme,C=US""#);
        assert_eq!(got, None);
    }

    #[test]
    fn parse_empty_header_returns_none() {
        assert_eq!(parse_xfcc_subject_cn(""), None);
    }

    #[test]
    fn parse_cn_with_comma_in_value_stops_at_dn_separator() {
        // The CN itself can't contain a comma in a
        // well-formed DN, but our top-level split
        // tolerates the pattern: `CN=foo` ends
        // when the next unquoted `,` arrives.
        let got = parse_xfcc_subject_cn(
            r#"Subject="CN=alice,OU=engineering""#);
        assert_eq!(got.as_deref(), Some("alice"));
    }

    // ---------- ADR 0415: XFCC full detail ----------

    #[test]
    fn parse_xfcc_full_extracts_cn_ou_uri_from_istio_style_entry() {
        // Envoy/Istio typical cert carries all three.
        let got = parse_xfcc_full(
            r#"Hash=aa;Subject="CN=alice,OU=analysts,O=acme,C=US";URI=spiffe://cluster.local/ns/db/sa/alice"#);
        let d = got.unwrap();
        assert_eq!(d.cn,  "alice");
        assert_eq!(d.ou.as_deref(),  Some("analysts"));
        assert_eq!(d.uri.as_deref(), Some("spiffe://cluster.local/ns/db/sa/alice"));
    }

    #[test]
    fn parse_xfcc_full_without_ou_returns_none_for_ou() {
        let got = parse_xfcc_full(
            r#"Hash=aa;Subject="CN=alice,O=acme,C=US""#);
        let d = got.unwrap();
        assert_eq!(d.cn, "alice");
        assert_eq!(d.ou, None);
        assert_eq!(d.uri, None);
    }

    #[test]
    fn parse_xfcc_full_quoted_uri() {
        let got = parse_xfcc_full(
            r#"Hash=aa;Subject="CN=alice,OU=ops";URI="https://id.example/alice""#);
        let d = got.unwrap();
        assert_eq!(d.uri.as_deref(), Some("https://id.example/alice"));
    }

    #[test]
    fn parse_xfcc_full_chain_takes_last_entry() {
        let got = parse_xfcc_full(
            r#"Hash=a;Subject="CN=proxy,OU=mesh";URI=spiffe://mesh/proxy, Hash=b;Subject="CN=bob,OU=ops";URI=spiffe://mesh/bob"#);
        let d = got.unwrap();
        assert_eq!(d.cn,  "bob");
        assert_eq!(d.ou.as_deref(),  Some("ops"));
        assert_eq!(d.uri.as_deref(), Some("spiffe://mesh/bob"));
    }

    #[test]
    fn parse_xfcc_full_handles_rfc4514_escaped_comma_in_ou() {
        let got = parse_xfcc_full(
            r#"Hash=aa;Subject="CN=alice,OU=Ops\, SRE""#);
        let d = got.unwrap();
        assert_eq!(d.cn,  "alice");
        assert_eq!(d.ou.as_deref(),  Some("Ops, SRE"));
    }

    #[test]
    fn parse_xfcc_full_none_without_cn() {
        assert_eq!(parse_xfcc_full(r#"Hash=aa;Subject="O=acme,OU=ops""#), None);
    }

    // ---------- ADR 0442: multi-OU parsing ----------

    #[test]
    fn parse_xfcc_full_collects_every_ou_in_order() {
        let got = parse_xfcc_full(
            r#"Hash=aa;Subject="CN=alice,OU=analysts,OU=finance,OU=remote""#);
        let d = got.unwrap();
        assert_eq!(d.cn, "alice");
        // Backward-compat: `ou` still returns the first OU.
        assert_eq!(d.ou.as_deref(), Some("analysts"));
        // ADR 0442: full set in Subject order.
        assert_eq!(d.ou_all, vec!["analysts", "finance", "remote"]);
    }

    #[test]
    fn parse_subject_dn_full_collects_every_ou_in_order() {
        let got = parse_subject_dn_full(
            "CN=bob,OU=ops,OU=mesh,OU=prod");
        let d = got.unwrap();
        assert_eq!(d.cn, "bob");
        assert_eq!(d.ou.as_deref(), Some("ops"));
        assert_eq!(d.ou_all, vec!["ops", "mesh", "prod"]);
    }

    #[test]
    fn parse_xfcc_full_single_ou_still_sets_both_fields() {
        // Backward-compat witness: a Subject with a
        // single OU populates `ou` AND a one-element
        // `ou_all`.
        let got = parse_xfcc_full(
            r#"Hash=aa;Subject="CN=carol,OU=analysts""#);
        let d = got.unwrap();
        assert_eq!(d.ou.as_deref(), Some("analysts"));
        assert_eq!(d.ou_all, vec!["analysts"]);
    }

    #[test]
    fn parse_xfcc_full_no_ou_leaves_both_fields_empty() {
        let got = parse_xfcc_full(
            r#"Hash=aa;Subject="CN=dave""#);
        let d = got.unwrap();
        assert!(d.ou.is_none());
        assert!(d.ou_all.is_empty());
    }

    #[test]
    fn parse_xfcc_subject_cn_still_returns_just_the_cn() {
        // Backward-compat: ADR 0402's thin accessor
        // keeps its original signature and
        // behaviour.
        let got = parse_xfcc_subject_cn(
            r#"Hash=aa;Subject="CN=alice,OU=analysts";URI=spiffe://x/alice"#);
        assert_eq!(got.as_deref(), Some("alice"));
    }

    // ---------- ADR 0427: URI length-cap in error message ----------

    #[test]
    fn truncate_uri_passes_short_values_verbatim() {
        let got = truncate_uri_for_error("spiffe://cluster.local/ns/x/sa/y");
        assert_eq!(got, "spiffe://cluster.local/ns/x/sa/y");
    }

    // ---------- ADR 0446: SAN type-prefix stripping ----------

    #[test]
    fn strip_san_type_prefix_handles_known_prefixes() {
        assert_eq!(strip_san_type_prefix("URI:spiffe://cluster.local/x"),
            "spiffe://cluster.local/x");
        assert_eq!(strip_san_type_prefix("DNS:alice.internal"),
            "alice.internal");
        assert_eq!(strip_san_type_prefix("email:alice@acme"),
            "alice@acme");
        assert_eq!(strip_san_type_prefix("IP:10.0.0.1"),
            "10.0.0.1");
    }

    #[test]
    fn strip_san_type_prefix_is_case_insensitive_on_prefix() {
        // Real nginx emits "URI:" but some proxies
        // lowercase or mixed-case; be tolerant.
        assert_eq!(strip_san_type_prefix("uri:spiffe://x"),
            "spiffe://x");
        assert_eq!(strip_san_type_prefix("Uri:spiffe://x"),
            "spiffe://x");
    }

    #[test]
    fn strip_san_type_prefix_leaves_bare_values_verbatim() {
        // Backward compat: existing deployments
        // whose proxy strips the type prefix
        // themselves still work.
        assert_eq!(strip_san_type_prefix("spiffe://cluster.local/x"),
            "spiffe://cluster.local/x");
        assert_eq!(strip_san_type_prefix("alice.internal"),
            "alice.internal");
    }

    #[test]
    fn strip_san_type_prefix_does_not_eat_spiffe_scheme_colon() {
        // Critical: "spiffe://..." has a colon in
        // its leading segment but is NOT a SAN
        // type-tag. Must be left alone.
        let got = strip_san_type_prefix("spiffe://cluster.local/ns/db/sa/alice");
        assert_eq!(got, "spiffe://cluster.local/ns/db/sa/alice");
    }

    #[test]
    fn strip_san_type_prefix_trims_whitespace_after_tag() {
        assert_eq!(strip_san_type_prefix("URI:  spiffe://x"), "spiffe://x");
    }

    #[test]
    fn strip_san_type_prefix_unknown_type_passes_through() {
        // Unknown "FOO:" is NOT a known SAN type;
        // leave it. Prevents accidental mangling
        // of values with a colon-containing
        // leading segment.
        assert_eq!(strip_san_type_prefix("FOO:bar"), "FOO:bar");
    }

    #[test]
    fn truncate_uri_caps_at_200_chars_with_ellipsis() {
        let uri = format!("spiffe://cluster.local/{}", "a".repeat(500));
        let got = truncate_uri_for_error(&uri);
        // Visual char length = 200 (truncated) + 1 ellipsis.
        assert!(got.len() <= 200 + "…".len(),
            "got length {} > 200+ellipsis; result={got:?}", got.len());
        assert!(got.ends_with("…"));
    }

    #[test]
    fn truncate_uri_respects_utf8_char_boundaries() {
        // Fill with 4-byte emoji then truncate.
        let uri = "spiffe://x/".to_string() + &"🦀".repeat(100);
        let got = truncate_uri_for_error(&uri);
        // Should still be valid UTF-8 (no panic
        // on slice) and end with ellipsis.
        assert!(got.ends_with("…"),
            "truncate must terminate cleanly; got {got:?}");
    }

    // ---------- ADR 0417: plain-DN OU extraction ----------

    #[test]
    fn parse_subject_dn_full_extracts_cn_and_ou() {
        let got = parse_subject_dn_full("CN=alice,OU=analysts,O=acme,C=US").unwrap();
        assert_eq!(got.cn, "alice");
        assert_eq!(got.ou.as_deref(), Some("analysts"));
    }

    #[test]
    fn parse_subject_dn_full_without_ou_returns_none_for_ou() {
        let got = parse_subject_dn_full("CN=alice,O=acme,C=US").unwrap();
        assert_eq!(got.cn, "alice");
        assert_eq!(got.ou, None);
    }

    #[test]
    fn parse_subject_dn_full_handles_escaped_comma_in_ou() {
        let got = parse_subject_dn_full(r#"CN=alice,OU=Ops\, SRE,O=acme"#).unwrap();
        assert_eq!(got.ou.as_deref(), Some("Ops, SRE"));
    }

    #[test]
    fn parse_subject_dn_full_without_cn_returns_none() {
        assert_eq!(parse_subject_dn_full("O=acme,OU=ops"), None);
    }

    #[test]
    fn parse_subject_dn_cn_still_returns_just_the_cn() {
        // Backward-compat witness: the thin ADR
        // 0412 accessor keeps its signature even
        // after the richer parser ships.
        assert_eq!(parse_subject_dn_cn("CN=alice,OU=analysts,O=acme").as_deref(),
            Some("alice"));
    }

    // ---------- ADR 0413: RFC 4514 escaped DN parsing ----------

    #[test]
    fn parse_subject_dn_cn_handles_escaped_comma_in_cn() {
        let got = parse_subject_dn_cn(r#"CN=Doe\, John,O=acme,C=US"#);
        assert_eq!(got.as_deref(), Some("Doe, John"));
    }

    #[test]
    fn parse_subject_dn_cn_handles_hex_escape() {
        // \2C is the hex escape for ','
        let got = parse_subject_dn_cn(r#"CN=Doe\2C John,O=acme"#);
        assert_eq!(got.as_deref(), Some("Doe, John"));
    }

    #[test]
    fn parse_xfcc_subject_cn_handles_escaped_comma_in_subject_cn() {
        let got = parse_xfcc_subject_cn(
            r#"Hash=aa;Subject="CN=Doe\, Jane,O=acme,C=US""#);
        assert_eq!(got.as_deref(), Some("Doe, Jane"));
    }

    #[test]
    fn parse_subject_dn_cn_handles_escaped_backslash_and_quote() {
        let got = parse_subject_dn_cn(r#"CN=Alice\\\" Bob,O=acme"#);
        assert_eq!(got.as_deref(), Some(r#"Alice\" Bob"#));
    }

    #[test]
    fn parse_subject_dn_cn_hex_escape_malformed_pair_passes_through() {
        // \ZZ isn't a valid hex pair; the value
        // ends up with a literal 'Z' after the
        // single-char fallback.
        let got = parse_subject_dn_cn(r#"CN=foo\Z,O=acme"#);
        assert_eq!(got.as_deref(), Some("fooZ"));
    }

    // ---------- ADR 0412: nginx ssl-client-s-dn ----------

    #[test]
    fn parse_subject_dn_cn_extracts_cn_from_plain_dn() {
        assert_eq!(parse_subject_dn_cn("CN=alice,O=acme,C=US").as_deref(),
            Some("alice"));
    }

    #[test]
    fn parse_subject_dn_cn_tolerates_whitespace_and_case() {
        assert_eq!(parse_subject_dn_cn("cn = alice , O=acme").as_deref(),
            Some("alice"));
    }

    #[test]
    fn parse_subject_dn_cn_none_when_no_cn_in_dn() {
        assert_eq!(parse_subject_dn_cn("O=acme,C=US"), None);
    }

    #[test]
    fn parse_subject_dn_cn_none_on_empty_header() {
        assert_eq!(parse_subject_dn_cn(""), None);
    }

    #[test]
    fn parse_whitespace_around_components_is_tolerated() {
        let got = parse_xfcc_subject_cn(
            r#"Hash=a ; Subject = "CN=alice , O=acme""#);
        assert_eq!(got.as_deref(), Some("alice"));
    }
}
