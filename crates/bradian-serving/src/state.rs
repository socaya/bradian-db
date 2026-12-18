//! Shared state carried by every handler.

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::RwLock;
use bradian_security::{Principal, Role, TokenStore};

use crate::engine::AnalyticsEngine;
use crate::jobs::JobRegistry;
use crate::routes::DataProduct;

pub struct ServerState {
    pub engine: Arc<AnalyticsEngine>,
    // Fields that don't impl Debug (SqlEngine, AuditLog)
    // keep ServerState out of the auto-Debug derive; the
    // existing `impl Debug` below renders only the
    // interesting state.
    pub query_history: RwLock<Vec<QueryHistoryEntry>>,
    pub data_products: RwLock<HashMap<String, DataProduct>>,
    pub jobs: Arc<JobRegistry>,
    pub api_tokens: TokenStore,
    /// ADR 0169 — shared metrics registry powering the
    /// public `/metrics` Prometheus endpoint.
    pub metrics: bradian_relational::metrics::MetricsRegistry,
    /// ADR 0386 — optional reference to a live
    /// `WireServer`. When set, `/metrics` concatenates
    /// the analytical-engine Prometheus output with the
    /// wire-server exposition (ADRs 0375/0381/0382/0384)
    /// so operators get both sources from one scrape.
    /// `None` keeps the pre-0386 behaviour of serving
    /// only the analytical registry.
    pub wire_server: RwLock<Option<Arc<crate::wire::WireServer>>>,
    /// ADR 0387 — optional path to the audit JSONL
    /// (ADRs 0339 + 0345 → 0373 → 0384). When set, the
    /// new `/api/analytics/v1/audit/tail?limit=N` route
    /// reads + parses the last N lines and returns them
    /// as JSON. Kept as a `PathBuf` (not a bound
    /// `AuditLog` handle) so the handler re-reads from
    /// disk on every scrape — the audit log is written
    /// by the wire handler and rotated by operator
    /// tooling; the HTTP endpoint is read-only.
    pub audit_log_path: RwLock<Option<std::path::PathBuf>>,
    /// ADR 0475 — runtime-tunable ceiling
    /// for `/audit/tail?limit=N`. ADR 0387
    /// hardcoded 1000; operators with large
    /// audit logs (SIEM backfill, dashboard
    /// seed loads) want to raise it; memory-
    /// constrained operators want to lower
    /// it. Defaults to 1000 (unchanged
    /// behaviour). Values < 1 are clamped
    /// back to 1 at setter time.
    pub audit_tail_limit_max: std::sync::atomic::AtomicUsize,
    /// ADR 0393 — optional reference to a shared
    /// `SqlEngine` so the Studio's HTTP SQL bridge can
    /// route ad-hoc Bradian SQL through the same engine
    /// the wire protocol uses. `None` leaves
    /// `POST /api/wire/v1/execute` returning 503, which
    /// preserves pre-0393 deployments.
    pub sql_engine: RwLock<Option<Arc<bradian_relational::sql::SqlEngine>>>,
    /// ADR 0393 — optional live audit log the HTTP SQL
    /// bridge writes to. Separate from `audit_log_path`
    /// (which is read-only) because this route needs to
    /// APPEND entries itself. Share the same handle the
    /// wire handler writes to so both paths produce a
    /// single JSONL.
    pub audit: RwLock<Option<Arc<bradian_security::AuditLog>>>,
    /// ADR 0394 — optional memory-pressure harness
    /// consulted on every `RowSet` emission from the
    /// HTTP SQL bridge. Same semantics as ADR 0337 on
    /// the TCP wire path. When set, the handler calls
    /// `admit(bytes)` before returning a row set; a
    /// refusal reports `code: 4` with
    /// `cancel_cause: "pressure_deny"` and writes a
    /// `pressure_deny` audit entry carrying the
    /// would-be payload size. `None` preserves the
    /// pre-0394 behaviour (admit everything).
    pub memory_pressure: RwLock<Option<
        Arc<bradian_relational::memory_pressure::MemoryPressureHarness>>>,
    /// ADR 0394 — per-request cancel-in-flight registry.
    /// The HTTP SQL bridge handler accepts an optional
    /// client-generated `request_id` on every execute
    /// and registers its shared cancel flag here for
    /// the duration of the scan. `POST /api/wire/v1/cancel`
    /// looks up the id and flips the flag; the engine
    /// aborts at the next row-metering checkpoint with
    /// `cancel_cause: "client"`. The registry is
    /// cleared on scan completion so an id is reusable
    /// after the response returns.
    pub inflight_requests: parking_lot::Mutex<
        HashMap<String, Arc<std::sync::atomic::AtomicBool>>>,
    /// ADR 0400 + 0402 — optional trusted-upstream
    /// mTLS principal header. The name tells the
    /// middleware which header to read; the format
    /// tells it how to extract the CN from the value
    /// (raw, Envoy-style
    /// `x-forwarded-client-cert` CSV, …). `None`
    /// preserves the pre-0400 behaviour (header
    /// ignored; principal id = bearer-token id).
    ///
    /// **Operator responsibility:** only enable this
    /// when the reverse proxy is the ONLY path into
    /// the server. A direct loopback caller can
    /// otherwise spoof any identity. In-process TLS
    /// termination (making the header unnecessary)
    /// is a separate follow-up.
    pub trusted_principal_header: RwLock<Option<TrustedHeaderConfig>>,
    /// ADR 0418 — optional SPIFFE trust-domain
    /// allow-list for URIs forwarded via the XFCC
    /// `URI=` key. When set, audit's
    /// `principal_uri` is populated ONLY when the
    /// parsed URI starts with
    /// `spiffe://<trust_domain>/`. Mismatched URIs
    /// drop silently; CN and OU still apply. `None`
    /// preserves pre-0418 behaviour (any URI is
    /// echoed to audit verbatim).
    ///
    /// **Operator responsibility:** picking the
    /// trust-domain string is deployment policy. A
    /// misconfigured proxy that forwards SPIFFE IDs
    /// from a different trust zone would otherwise
    /// write arbitrary workload identities into the
    /// audit log; the allow-list makes that
    /// explicit.
    pub trusted_spiffe_trust_domain: RwLock<Option<String>>,
    /// ADR 0421 — optional sibling SAN-URI
    /// header for the nginx subject-DN path.
    /// Independent of
    /// `trusted_principal_header` so operators
    /// can wire the DN + URI from two distinct
    /// headers (nginx convention). `None`
    /// preserves the pre-0421 behaviour (no URI
    /// from the SubjectDnCn format).
    pub trusted_san_uri_header: RwLock<Option<SanUriHeaderConfig>>,
    /// ADR 0422 — strict mode for SPIFFE
    /// trust-domain mismatches. When `true` AND
    /// `trusted_spiffe_trust_domain` is set, a
    /// request carrying a URI that doesn't match
    /// the allow-list is REJECTED with 403
    /// Forbidden instead of silently dropping the
    /// URI. Default `false` preserves ADR 0418
    /// behaviour (suppress + serve).
    pub reject_on_spiffe_mismatch: RwLock<bool>,
    /// ADR 0452 — opt-in flag making the
    /// ADR 0418 trust-domain gate accept the
    /// request if ANY SAN in
    /// `principal_sans` (ADR 0447) matches
    /// the trusted prefix, not just the
    /// primary. Default `false` preserves
    /// the primary-URI-only check. When
    /// `true`, a cert whose primary SAN is
    /// e.g. DNS but whose SECONDARY SAN is
    /// a cluster.local SPIFFE ID passes the
    /// gate. The 403 / suppress bookkeeping
    /// (ADR 0422/0424/0425) still fires
    /// when NO SAN matches.
    pub spiffe_trust_match_any_san: RwLock<bool>,
    /// ADR 0454 — additional trusted SPIFFE
    /// trust domains beyond the primary
    /// (`trusted_spiffe_trust_domain`).
    /// Federation deployments running
    /// workloads in multiple trust zones
    /// (`cluster-a.local`, `cluster-b.local`)
    /// add each secondary zone here; the ADR
    /// 0418 gate accepts a URI if it starts
    /// with the primary OR any extra prefix.
    /// Default empty; backward-compat with
    /// single-domain configurations.
    pub extra_spiffe_trust_domains: RwLock<Vec<String>>,
    /// ADR 0424 — monotonic counter of SPIFFE
    /// trust-domain rejections (the ADR 0422 /
    /// 0423 strict-mode 403 path). Surfaces in
    /// `/metrics` as
    /// `bradian_spiffe_rejected_total`. Dashboards
    /// can `rate()` this to alert on rejection
    /// spikes without parsing audit JSONL.
    pub spiffe_rejected_total: std::sync::atomic::AtomicU64,
    /// ADR 0425 — sibling counter tracking the
    /// ADR 0418 fail-soft suppress path. Bumps
    /// whenever a URI is dropped due to
    /// trust-domain mismatch but the request
    /// continues to serve (the 0418 default).
    /// `bradian_spiffe_suppressed_total` on
    /// `/metrics`.
    pub spiffe_suppressed_total: std::sync::atomic::AtomicU64,
    /// ADR 0441 — bump whenever the bearer
    /// middleware returns an ADR 0440 401
    /// (missing or invalid bearer). Surfaces as
    /// `bradian_bearer_unauthorized_total`.
    /// Dashboards can `rate()` this to spot
    /// credential scans or misconfigured
    /// clients without parsing audit JSONL.
    pub bearer_unauthorized_total: std::sync::atomic::AtomicU64,
    /// ADR 0459 — sub-counter for the
    /// "missing Authorization header" slice
    /// of `bearer_unauthorized_total`. Lets
    /// dashboards distinguish probe /
    /// misconfigured-client noise from
    /// credential-scanning (invalid tokens)
    /// without parsing ADR 0440 message
    /// bodies. The aggregate counter stays
    /// (missing + invalid = aggregate).
    pub bearer_unauthorized_missing_total: std::sync::atomic::AtomicU64,
    /// ADR 0459 — sub-counter for the
    /// "invalid bearer token" slice.
    pub bearer_unauthorized_invalid_total: std::sync::atomic::AtomicU64,
    /// ADR 0460 — bumps each time the ADR
    /// 0453 match-any fallback rewrites
    /// `principal_uri` from the arbitrary
    /// first SAN to a secondary that
    /// matched the trusted prefix. Dashboards
    /// can detect proxy misconfiguration
    /// where primary-SAN selection is
    /// consistently wrong (frequent rewrites)
    /// vs correctly configured (rewrites
    /// rare). Zero unless both ADR 0452 opt-in
    /// is active AND a secondary SAN ever
    /// wins over the primary.
    pub spiffe_rewrote_principal_uri_total: std::sync::atomic::AtomicU64,
    /// ADR 0463 — opt-in fail-closed flag for
    /// the "gate dormant" case left open by
    /// ADR 0462. When `true` AND the request
    /// carries a forwarded URI AND no
    /// allow-list is configured (primary
    /// cleared + no extras), reject with
    /// 403. Default `false` preserves ADR
    /// 0462's "dormant = every URI passes"
    /// semantics; security-sensitive
    /// deployments flip this flag to require
    /// explicit allow-list configuration.
    /// A request with NO forwarded URI is
    /// unaffected (bearer + role already
    /// gated by ADR 0440/0441).
    pub require_spiffe_allow_list: RwLock<bool>,
    /// ADR 0464 — bumps each time ADR 0463
    /// fail-closed fires (URI forwarded,
    /// allow-list empty). Dedicated metric so
    /// operators triaging 403s can
    /// distinguish misconfiguration (empty
    /// allow-list) from potential attack
    /// (URI didn't match). Aggregate
    /// `bradian_spiffe_rejected_total`
    /// continues to count both.
    pub spiffe_allow_list_empty_total: std::sync::atomic::AtomicU64,
    /// ADR 0465 — bumps each time the ADR
    /// 0422 strict-mode branch rejects (URI
    /// forwarded, allow-list configured, no
    /// prefix matched). Completes the
    /// rejection-cause partition with
    /// ADR 0464:
    /// strict + empty = aggregate.
    pub spiffe_rejected_strict_total: std::sync::atomic::AtomicU64,
    /// ADR 0477 — bump on every call to
    /// `/api/analytics/v1/audit/tail`.
    /// Dashboards polling the endpoint for
    /// SIEM / alerting can show up as a
    /// spike here; the counter is pre-filter
    /// (every call is counted, even if it
    /// returns 0 entries after matching).
    pub audit_tail_requests_total: std::sync::atomic::AtomicU64,
    /// ADR 0441 — bump whenever the bearer
    /// middleware returns an ADR 0440 403 for
    /// a non-admin principal. Surfaces as
    /// `bradian_forbidden_non_admin_total`.
    /// Separate from SPIFFE 403s
    /// (`bradian_spiffe_rejected_total`) so
    /// operators can tell the two gates apart.
    pub forbidden_non_admin_total: std::sync::atomic::AtomicU64,
}

/// ADR 0400 + 0402 — the configured trusted-
/// principal header: its wire name plus the format
/// the middleware should use to extract a CN.
#[derive(Clone, Debug)]
pub struct TrustedHeaderConfig {
    pub name:   String,
    pub format: TrustedHeaderFormat,
}

/// ADR 0400 + 0402 — how to extract a principal CN
/// from a trusted header's raw string value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrustedHeaderFormat {
    /// ADR 0400 — treat the whole header value as
    /// the CN, trimmed. Use when an operator-chosen
    /// reverse proxy already extracts the CN.
    Raw,
    /// ADR 0402 — parse the header as an Envoy
    /// `x-forwarded-client-cert` CSV, take the LAST
    /// entry (closest to origin per the RFC 7239
    /// chain-of-proxies convention), find
    /// `Subject="..."`, extract `CN=<value>`.
    XfccSubjectCn,
    /// ADR 0412 — parse the header as an nginx
    /// `ssl-client-s-dn` value: a plain DN like
    /// `CN=alice,O=acme,C=US` (no Hash/Subject
    /// wrappers). Extracts `CN=<value>` directly.
    SubjectDnCn,
}

/// ADR 0421 — optional sibling header name an
/// nginx deployment can forward alongside the
/// subject-DN header. nginx's `ssl-client-san-uri`
/// variable (if the operator configures
/// `proxy_set_header ssl-client-san-uri $ssl_client_san`)
/// carries the SAN URI directly, giving SPIFFE
/// parity with the Envoy XFCC `URI=` key. The
/// value is treated the same way — subject to the
/// ADR 0418 trust-domain allow-list when
/// configured.
#[derive(Clone, Debug)]
pub struct SanUriHeaderConfig {
    pub name: String,
}

impl std::fmt::Debug for ServerState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerState")
            .field("query_history_size", &self.query_history.read().len())
            .field("data_products", &self.data_products.read().len())
            .field("wire_server_attached", &self.wire_server.read().is_some())
            .field("audit_log_path",     &self.audit_log_path.read())
            .field("sql_engine_attached", &self.sql_engine.read().is_some())
            .field("audit_attached",     &self.audit.read().is_some())
            .field("memory_pressure_attached", &self.memory_pressure.read().is_some())
            .field("inflight_requests",  &self.inflight_requests.lock().len())
            .field("trusted_principal_header",
                &self.trusted_principal_header.read().is_some())
            .finish()
    }
}

#[derive(Clone, Debug)]
pub struct QueryHistoryEntry {
    pub id: u64,
    pub started_at_ms: i64,
    pub duration_ms: u64,
    pub scanned_rows: u64,
    pub output_rows: u64,
}

pub type SharedState = Arc<ServerState>;

impl ServerState {
    /// Provision a local bootstrap administrator. Not a production identity provider.
    pub fn register_bootstrap_admin(&self, token: &str) -> Result<(), &'static str> {
        if token.len() < 32 || token.chars().any(char::is_whitespace) {
            return Err("bootstrap token must contain at least 32 non-whitespace characters");
        }
        self.api_tokens.register(token, Principal {
            id: "bootstrap-admin".into(),
            role: Role::Administrator,
            ou_scope: vec![],
        });
        Ok(())
    }

    pub fn new(engine: Arc<AnalyticsEngine>) -> SharedState {
        Arc::new(Self {
            engine,
            query_history: RwLock::new(Vec::new()),
            data_products: RwLock::new(HashMap::new()),
            jobs: JobRegistry::new(),
            api_tokens: TokenStore::new(),
            metrics: bradian_relational::metrics::MetricsRegistry::new(),
            wire_server: RwLock::new(None),
            audit_log_path: RwLock::new(None),
            audit_tail_limit_max: std::sync::atomic::AtomicUsize::new(1000),
            sql_engine: RwLock::new(None),
            audit: RwLock::new(None),
            memory_pressure: RwLock::new(None),
            inflight_requests: parking_lot::Mutex::new(HashMap::new()),
            trusted_principal_header: RwLock::new(None),
            trusted_spiffe_trust_domain: RwLock::new(None),
            trusted_san_uri_header: RwLock::new(None),
            reject_on_spiffe_mismatch: RwLock::new(false),
            spiffe_trust_match_any_san: RwLock::new(false),
            extra_spiffe_trust_domains: RwLock::new(Vec::new()),
            spiffe_rejected_total: std::sync::atomic::AtomicU64::new(0),
            spiffe_suppressed_total: std::sync::atomic::AtomicU64::new(0),
            bearer_unauthorized_total: std::sync::atomic::AtomicU64::new(0),
            bearer_unauthorized_missing_total: std::sync::atomic::AtomicU64::new(0),
            bearer_unauthorized_invalid_total: std::sync::atomic::AtomicU64::new(0),
            spiffe_rewrote_principal_uri_total: std::sync::atomic::AtomicU64::new(0),
            require_spiffe_allow_list: RwLock::new(false),
            spiffe_allow_list_empty_total: std::sync::atomic::AtomicU64::new(0),
            spiffe_rejected_strict_total: std::sync::atomic::AtomicU64::new(0),
            audit_tail_requests_total: std::sync::atomic::AtomicU64::new(0),
            forbidden_non_admin_total: std::sync::atomic::AtomicU64::new(0),
        })
    }

    /// ADR 0400 — install a trusted-upstream header
    /// that carries the client CN verbatim (operator
    /// reverse proxy already extracted it). See
    /// `attach_xfcc_header` for Envoy-default
    /// `x-forwarded-client-cert` parsing.
    pub fn attach_trusted_principal_header(&self, name: impl Into<String>) {
        *self.trusted_principal_header.write() = Some(TrustedHeaderConfig {
            name:   name.into(),
            format: TrustedHeaderFormat::Raw,
        });
    }

    /// ADR 0402 — install an Envoy-style
    /// `x-forwarded-client-cert` header. The
    /// middleware parses the CSV per RFC 7239,
    /// takes the last entry (closest to the
    /// origin), finds `Subject="..."`, and extracts
    /// `CN=<value>`. Operators typically pass the
    /// literal header name `x-forwarded-client-cert`.
    pub fn attach_xfcc_header(&self, name: impl Into<String>) {
        *self.trusted_principal_header.write() = Some(TrustedHeaderConfig {
            name:   name.into(),
            format: TrustedHeaderFormat::XfccSubjectCn,
        });
    }

    /// ADR 0412 — install an nginx-style
    /// `ssl-client-s-dn` header. The middleware
    /// parses the header value as a plain DN
    /// (`CN=alice,O=acme,C=US`) and extracts the
    /// CN. Operators typically pass the literal
    /// header name `ssl-client-s-dn`.
    pub fn attach_subject_dn_header(&self, name: impl Into<String>) {
        *self.trusted_principal_header.write() = Some(TrustedHeaderConfig {
            name:   name.into(),
            format: TrustedHeaderFormat::SubjectDnCn,
        });
    }

    /// ADR 0418 — install a SPIFFE trust-domain
    /// allow-list. XFCC URIs that don't match
    /// `spiffe://<trust_domain>/...` get dropped
    /// (CN + OU still populate audit; only the URI
    /// is suppressed). Mirrors the
    /// `attach_*_header` pattern.
    pub fn attach_spiffe_trust_domain(&self, trust_domain: impl Into<String>) {
        *self.trusted_spiffe_trust_domain.write() = Some(trust_domain.into());
    }

    /// ADR 0462 — clear the primary trust
    /// domain at runtime. Returns `true` if
    /// a primary was set and is now gone;
    /// `false` if already cleared. Extras
    /// (ADR 0454) are untouched, so a
    /// deployment with only extras
    /// configured still gates on those.
    /// With NO extras either, the gate
    /// becomes dormant (every SPIFFE URI
    /// passes — equivalent to never having
    /// configured a trust domain). ADR
    /// 0463 opt-in flips this to
    /// fail-closed.
    pub fn clear_spiffe_trust_domain(&self) -> bool {
        let mut slot = self.trusted_spiffe_trust_domain.write();
        let had = slot.is_some();
        *slot = None;
        had
    }

    /// ADR 0475 — read the current
    /// `/audit/tail` limit cap.
    pub fn audit_tail_limit_max(&self) -> usize {
        self.audit_tail_limit_max.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// ADR 0475 — raise or lower the
    /// `/audit/tail?limit=N` ceiling at
    /// runtime. Values below 1 clamp to 1
    /// (the minimum any sensible tail would
    /// return).
    pub fn set_audit_tail_limit_max(&self, cap: usize) {
        self.audit_tail_limit_max.store(cap.max(1), std::sync::atomic::Ordering::Relaxed);
    }

    /// ADR 0463 — set the fail-closed flag.
    /// When `true` and no allow-list is
    /// configured, requests carrying a
    /// forwarded SPIFFE URI get a 403
    /// (same code shape as ADR 0426/0455).
    /// Default `false` preserves ADR 0462
    /// dormant behaviour.
    pub fn set_require_spiffe_allow_list(&self, on: bool) {
        *self.require_spiffe_allow_list.write() = on;
    }

    /// ADR 0421 — install the nginx-style
    /// SAN-URI sibling header name. Paired with
    /// `attach_subject_dn_header` the two
    /// headers together give the same
    /// cn + ou + uri attribution Envoy provides
    /// in a single XFCC header. Standalone (no
    /// subject-DN) is allowed but populates only
    /// the URI, which isn't useful; operators
    /// typically wire both.
    pub fn attach_san_uri_header(&self, name: impl Into<String>) {
        *self.trusted_san_uri_header.write() = Some(SanUriHeaderConfig {
            name: name.into(),
        });
    }

    /// ADR 0422 — flip SPIFFE trust-domain
    /// enforcement to strict mode. When `on =
    /// true`, requests whose forwarded URI fails
    /// the `trusted_spiffe_trust_domain` prefix
    /// check are rejected with 403; when `false`
    /// (the default) the URI is silently dropped
    /// but the request continues (ADR 0418). The
    /// flag is a no-op when no trust-domain is
    /// configured.
    pub fn set_reject_on_spiffe_mismatch(&self, on: bool) {
        *self.reject_on_spiffe_mismatch.write() = on;
    }

    /// ADR 0452 — opt-in: when `true`, the
    /// ADR 0418 trust-domain gate accepts a
    /// request whose primary URI is NOT in
    /// the trust zone as long as SOME SAN
    /// in `principal_sans` is. Useful for
    /// deployments where nginx forwards
    /// DNS-first with the SPIFFE workload
    /// identity carried as a secondary SAN.
    pub fn set_spiffe_trust_match_any_san(&self, on: bool) {
        *self.spiffe_trust_match_any_san.write() = on;
    }

    /// ADR 0454 — register an ADDITIONAL
    /// trusted SPIFFE trust domain beyond
    /// the primary (`attach_spiffe_trust_domain`).
    /// Call once per federated zone. The gate
    /// accepts a URI starting with the primary
    /// prefix OR any additional prefix.
    pub fn add_extra_spiffe_trust_domain(&self, trust_domain: impl Into<String>) {
        let trust = trust_domain.into();
        if !trust.is_empty() {
            self.extra_spiffe_trust_domains.write().push(trust);
        }
    }

    /// ADR 0461 — remove a specific extra
    /// trust domain at runtime. Returns the
    /// number of entries removed (0 if not
    /// present, ≥1 if the same zone was
    /// added multiple times — the full
    /// matching set is removed). No-op on
    /// an empty name. The primary
    /// (`trusted_spiffe_trust_domain`) is
    /// untouched; remove it via
    /// `clear_spiffe_trust_domain` if
    /// needed.
    pub fn remove_extra_spiffe_trust_domain(&self, trust_domain: &str) -> usize {
        if trust_domain.is_empty() { return 0; }
        let mut extras = self.extra_spiffe_trust_domains.write();
        let before = extras.len();
        extras.retain(|t| t != trust_domain);
        before - extras.len()
    }

    /// ADR 0461 — remove every extra trust
    /// domain at once. Returns the count
    /// of entries removed. Primary untouched.
    pub fn clear_extra_spiffe_trust_domains(&self) -> usize {
        let mut extras = self.extra_spiffe_trust_domains.write();
        let n = extras.len();
        extras.clear();
        n
    }

    /// ADR 0461 — atomically replace the
    /// entire extras list. Pass an empty
    /// iterator to clear. Deduping and
    /// empty-string filtering mirror
    /// `add_extra_spiffe_trust_domain`.
    pub fn replace_extra_spiffe_trust_domains<I, S>(&self, trust_domains: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let fresh: Vec<String> = trust_domains.into_iter()
            .map(Into::into)
            .filter(|s| !s.is_empty())
            .collect();
        *self.extra_spiffe_trust_domains.write() = fresh;
    }

    /// ADR 0394 — install the memory-pressure harness
    /// the HTTP SQL bridge admits row-set emissions
    /// against. Mirrors `WireServer::with_memory_pressure`
    /// on the TCP path. Overwrites any previously-
    /// installed harness.
    pub fn attach_memory_pressure(
        &self,
        harness: Arc<bradian_relational::memory_pressure::MemoryPressureHarness>,
    ) {
        *self.memory_pressure.write() = Some(harness);
    }

    /// ADR 0394 — cancel an in-flight HTTP SQL
    /// execution by its client-supplied `request_id`.
    /// Returns `true` if the id was registered and the
    /// flag was flipped, `false` if the id has no
    /// in-flight scan. The scan aborts at its next
    /// row-metering checkpoint; the response carries
    /// `cancel_cause: "client"`.
    pub fn cancel_http_request(&self, request_id: &str) -> bool {
        let g = self.inflight_requests.lock();
        if let Some(flag) = g.get(request_id) {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            true
        } else { false }
    }

    /// ADR 0393 — install the shared `SqlEngine` the HTTP
    /// SQL bridge should execute through. Overwrites any
    /// previously-installed engine.
    pub fn attach_sql_engine(
        &self,
        engine: Arc<bradian_relational::sql::SqlEngine>,
    ) {
        *self.sql_engine.write() = Some(engine);
    }

    /// ADR 0393 — install the shared `AuditLog` the HTTP
    /// SQL bridge should append to. Sharing the same
    /// handle with the wire handler keeps HTTP + wire
    /// writes in a single JSONL file.
    pub fn attach_audit_log(
        &self,
        log: Arc<bradian_security::AuditLog>,
    ) {
        *self.audit.write() = Some(log);
    }

    /// ADR 0386 — install an `Arc<WireServer>` reference
    /// so `/metrics` includes its exposition alongside
    /// the analytical-engine registry. Overwrites any
    /// previously-installed server.
    pub fn attach_wire_server(&self, server: Arc<crate::wire::WireServer>) {
        *self.wire_server.write() = Some(server);
    }

    /// ADR 0387 — install the path to the audit JSONL
    /// so `/api/analytics/v1/audit/tail` can read it.
    /// The server doesn't take ownership — the writer
    /// (the wire handler via an `AuditLog`) keeps its
    /// own handle; the HTTP endpoint re-reads on every
    /// request.
    pub fn attach_audit_log_path(&self, path: std::path::PathBuf) {
        *self.audit_log_path.write() = Some(path);
    }
}
