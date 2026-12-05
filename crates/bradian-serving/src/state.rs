//! Shared state carried by every handler.

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::RwLock;
use bradian_security::{Principal, Role, TokenStore};

use crate::engine::AnalyticsEngine;
use crate::jobs::JobRegistry;
use crate::routes::DataProduct;

#[derive(Debug)]
pub struct ServerState {
    pub engine: Arc<AnalyticsEngine>,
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
        })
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
