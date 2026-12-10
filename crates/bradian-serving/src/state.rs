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
    /// ADR 0400 — optional HTTP header name that
    /// carries a verified client-certificate CN from
    /// an UPSTREAM mTLS terminator (Envoy, nginx).
    /// When set, the auth middleware (`require_bootstrap_admin`)
    /// overrides the bearer-token principal's id with
    /// the header value, so audit entries attribute
    /// the real end-user even though the bearer
    /// gates access. `None` preserves the pre-0400
    /// behaviour (principal id is always the bearer-
    /// token's registered id — "bootstrap-admin" in
    /// the current CLI).
    ///
    /// **Operator responsibility:** only enable this
    /// when the reverse proxy is the ONLY path into
    /// the server. A direct loopback caller can
    /// otherwise spoof any identity by setting the
    /// header. In-process TLS termination (making
    /// the header unnecessary) is a separate
    /// follow-up.
    pub trusted_principal_header: RwLock<Option<String>>,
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
                &self.trusted_principal_header.read().as_deref().unwrap_or(""))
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
            sql_engine: RwLock::new(None),
            audit: RwLock::new(None),
            memory_pressure: RwLock::new(None),
            inflight_requests: parking_lot::Mutex::new(HashMap::new()),
            trusted_principal_header: RwLock::new(None),
        })
    }

    /// ADR 0400 — install the HTTP header name the
    /// auth middleware should read for the verified
    /// upstream-mTLS client CN. See the field doc
    /// for operator-responsibility notes.
    pub fn attach_trusted_principal_header(&self, name: impl Into<String>) {
        *self.trusted_principal_header.write() = Some(name.into());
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
