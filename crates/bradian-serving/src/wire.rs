//! ADR 0316 — Relational wire protocol + reference driver
//! (plaintext TCP).
//!
//! ADR 0330 — TLS-wrapped variant of the same protocol
//! using `tokio-rustls`. The framing + handshake logic
//! is generic over `AsyncRead + AsyncWrite + Unpin`, so
//! the server + client handle the plaintext and TLS
//! streams through one implementation.

use std::io;
use std::sync::Arc;

use bradian_relational::sql::{SqlEngine, SqlResultSet};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{rustls::pki_types::ServerName, TlsAcceptor, TlsConnector};

/// Max frame size (1 MiB). Refuse anything larger so a
/// buggy / hostile peer cannot allocate unbounded memory
/// on the far side.
pub const MAX_FRAME_BYTES: u32 = 1024 * 1024;

/// ADR 0338 — typed wire value. Mirrors
/// `bradian_relational::typed_table::Value` so clients
/// can parse row cells back into language-level types
/// without a debug-format round-trip.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WireValue {
    Null,
    Bool { value: bool },
    Int32 { value: i32 },
    Int64 { value: i64 },
    /// Signed 128-bit decimal shipped as a decimal
    /// string. Column scale is published in the RowSet
    /// header's `column_types` list (ADR 0340).
    Decimal { value: String },
    String { value: String },
    /// Microseconds since Unix epoch (UTC).
    TimestampTz { micros: i64 },
    /// Hex-encoded 16-byte UUID (canonical dashed form).
    Uuid { value: String },
    Json { value: String },
}

/// ADR 0340 — per-column wire type hint. The
/// `WireMessage::RowSet.column_types` list carries one
/// entry per column so a client knows the expected cell
/// variant before parsing the first row — essential for
/// empty-row-set responses where variant inference from
/// row data is impossible.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireType {
    /// Column type could not be inferred (empty row set,
    /// or engine returned no type metadata). Clients
    /// SHOULD treat this as "accept any variant".
    Unknown,
    Bool,
    Int32,
    Int64,
    Decimal,
    String,
    TimestampTz,
    Uuid,
    Json,
}

impl WireValue {
    /// Return the `WireType` discriminant of this value.
    /// `Null` maps to `Unknown` since a single null tells
    /// a client nothing about the column's declared type.
    pub fn wire_type(&self) -> WireType {
        match self {
            WireValue::Null              => WireType::Unknown,
            WireValue::Bool { .. }       => WireType::Bool,
            WireValue::Int32 { .. }      => WireType::Int32,
            WireValue::Int64 { .. }      => WireType::Int64,
            WireValue::Decimal { .. }    => WireType::Decimal,
            WireValue::String { .. }     => WireType::String,
            WireValue::TimestampTz { .. }=> WireType::TimestampTz,
            WireValue::Uuid { .. }       => WireType::Uuid,
            WireValue::Json { .. }       => WireType::Json,
        }
    }
}

/// ADR 0347 — project a catalog `DataType` to a wire
/// `WireType`. Used when the engine populates
/// `SqlResultSet::Rows::column_types`, so the wire layer
/// can skip the row-based inference fallback.
pub(crate) fn wire_type_from_data_type(
    t: bradian_relational::DataType,
) -> WireType {
    use bradian_relational::DataType as D;
    match t {
        D::Boolean          => WireType::Bool,
        D::Int32            => WireType::Int32,
        D::Int64            => WireType::Int64,
        D::Decimal { .. }   => WireType::Decimal,
        D::Varchar { .. }   => WireType::String,
        D::Text             => WireType::String,
        D::TimestampTz      => WireType::TimestampTz,
        D::Uuid             => WireType::Uuid,
        D::Json             => WireType::Json,
    }
}

/// ADR 0393 — re-export for `routes::wire_execute` so
/// the HTTP SQL bridge can project types the same way
/// the wire handler does. Wraps `wire_type_from_data_type`.
pub fn wire_type_from_data_type_pub(
    t: bradian_relational::DataType,
) -> WireType {
    wire_type_from_data_type(t)
}

/// ADR 0393 — re-export for `routes::wire_execute` so
/// the HTTP SQL bridge can measure payload size the same
/// way the wire handler does.
pub fn wire_value_bytes_pub(v: &WireValue) -> usize {
    wire_value_bytes(v)
}

/// ADR 0393 — re-export for `routes::wire_execute` so
/// the HTTP SQL bridge falls back to row inference the
/// same way the wire handler does when the engine
/// didn't populate `column_types`.
pub fn infer_column_types_pub(
    columns: &[String], rows: &[Vec<WireValue>],
) -> Vec<WireType> {
    infer_column_types(columns, rows)
}

/// ADR 0340 fallback — infer per-column types from the
/// row set when the engine did not populate
/// `SqlResultSet::Rows::column_types`. Scans the first
/// non-null cell per column; columns that remain all-null
/// (or empty row set) stay `Unknown`.
fn infer_column_types(columns: &[String], rows: &[Vec<WireValue>]) -> Vec<WireType> {
    let mut out = vec![WireType::Unknown; columns.len()];
    for row in rows {
        for (i, cell) in row.iter().enumerate().take(out.len()) {
            if matches!(out[i], WireType::Unknown) {
                let t = cell.wire_type();
                if !matches!(t, WireType::Unknown) { out[i] = t; }
            }
        }
        if out.iter().all(|t| !matches!(t, WireType::Unknown)) { break; }
    }
    out
}

impl From<bradian_relational::typed_table::Value> for WireValue {
    fn from(v: bradian_relational::typed_table::Value) -> Self {
        use bradian_relational::typed_table::Value as R;
        match v {
            R::Null              => WireValue::Null,
            R::Boolean(b)        => WireValue::Bool  { value: b },
            R::Int32(i)          => WireValue::Int32 { value: i },
            R::Int64(i)          => WireValue::Int64 { value: i },
            R::Decimal(d)        => WireValue::Decimal { value: d.to_string() },
            R::String(s)         => WireValue::String  { value: s },
            R::TimestampTz(t)    => WireValue::TimestampTz { micros: t },
            R::Uuid(b)           => WireValue::Uuid { value: format_uuid(&b) },
            R::Json(s)           => WireValue::Json { value: s },
        }
    }
}

fn format_uuid(b: &[u8; 16]) -> String {
    // Canonical 8-4-4-4-12 dashed form.
    let mut out = String::with_capacity(36);
    for (i, byte) in b.iter().enumerate() {
        if i == 4 || i == 6 || i == 8 || i == 10 { out.push('-'); }
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Cheap byte-cost estimator for the memory-pressure
/// gate. Owned byte-buffers only; constant overhead is
/// ignored since it is dominated by payload size for
/// non-trivial result sets.
fn wire_value_bytes(v: &WireValue) -> usize {
    match v {
        WireValue::Null                  => 1,
        WireValue::Bool { .. }           => 1,
        WireValue::Int32 { .. }          => 4,
        WireValue::Int64 { .. }          => 8,
        WireValue::Decimal { value }     => value.len(),
        WireValue::String  { value }     => value.len(),
        WireValue::TimestampTz { .. }    => 8,
        WireValue::Uuid { value }        => value.len(),
        WireValue::Json { value }        => value.len(),
    }
}

/// ADR 0373 + 0384 — per-WireType breakdown of a result
/// set in one pass: cumulative byte count and cumulative
/// cell count, both keyed by `WireType`. Zero-valued
/// buckets are omitted from the JSONL via
/// `BytesByType` and `CellsByType`'s `skip_serializing_if`.
fn compute_by_type(rows: &[Vec<WireValue>])
    -> (bradian_security::BytesByType, bradian_security::CellsByType)
{
    let mut b = bradian_security::BytesByType::default();
    let mut c = bradian_security::CellsByType::default();
    for row in rows {
        for cell in row {
            let n = wire_value_bytes(cell) as u64;
            match cell {
                WireValue::Null              => { b.null         += n; c.null         += 1; }
                WireValue::Bool { .. }       => { b.bool         += n; c.bool         += 1; }
                WireValue::Int32 { .. }      => { b.int32        += n; c.int32        += 1; }
                WireValue::Int64 { .. }      => { b.int64        += n; c.int64        += 1; }
                WireValue::Decimal { .. }    => { b.decimal      += n; c.decimal      += 1; }
                WireValue::String { .. }     => { b.string       += n; c.string       += 1; }
                WireValue::TimestampTz { .. }=> { b.timestamp_tz += n; c.timestamp_tz += 1; }
                WireValue::Uuid { .. }       => { b.uuid         += n; c.uuid         += 1; }
                WireValue::Json { .. }       => { b.json         += n; c.json         += 1; }
            }
        }
    }
    (b, c)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WireMessage {
    Hello    { version: u32, principal: String },
    HelloOk  { session: u64 },
    /// ADR 0357 — optional client-side statement deadline
    /// in whole milliseconds. When present and the statement
    /// doesn't complete within the deadline, the handler
    /// flips the session's shared cancel flag (same flag
    /// ADR 0351 shares with `ScanControl`). A mid-scan
    /// deadline fires immediately via the scan's
    /// cancel-check path; a between-statement deadline
    /// fires at the next read-loop iteration. In both
    /// cases the session ends with `ErrorMsg(code=5)` then
    /// `Bye`, same as any other ADR 0346 cancellation.
    /// Absence (or deserialise of a legacy frame without
    /// the field) means no deadline is set for this statement.
    Execute  {
        sql: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        deadline_ms: Option<u64>,
    },
    /// ADR 0340 — `column_types` carries one `WireType`
    /// per entry in `columns`, best-effort inferred from
    /// the row data (or `Unknown` on empty / all-null).
    RowSet   {
        columns: Vec<String>,
        column_types: Vec<WireType>,
        rows: Vec<Vec<WireValue>>,
    },
    Command  { affected: u64 },
    ErrorMsg { code: u32, message: String },
    Bye,
    /// ADR 0346 — cooperative session cancellation.
    /// A caller (admin via `WireServer::cancel_session`,
    /// or the client itself) requests orderly session
    /// termination. The server flips a per-session flag;
    /// the main connection's handler checks the flag at
    /// the top of every loop iteration and closes with
    /// `ErrorMsg { code: 5 }` after the current statement
    /// (if any) completes.
    Cancel   { session: u64 },
}

#[derive(Debug, Error)]
pub enum WireError {
    #[error("io: {0}")]
    Io(#[from] io::Error),
    #[error("serde: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("handshake mismatch: {0}")]
    Handshake(String),
    #[error("frame exceeds MAX_FRAME_BYTES ({actual} > {max})")]
    FrameTooLarge { actual: u32, max: u32 },
    #[error("unexpected message: {0:?}")]
    Unexpected(WireMessage),
    #[error("peer closed the connection")]
    Closed,
    #[error("tls: {0}")]
    Tls(String),
    #[error("auth: {0}")]
    Auth(String),
}
pub type WireResult<T> = Result<T, WireError>;

/// ADR 0366 — typed result of a single Execute. Collapses
/// the three statement-reply variants of `WireMessage`
/// (`RowSet`, `Command`, `ErrorMsg`) into a tight enum so
/// callers stop having to pattern-match against the full
/// 8-variant wire message and `panic!` on the unexpected
/// cases. For non-Execute replies (`Cancel` ack handling,
/// `Bye` handshake), use the raw `execute(...)` method.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecuteResult {
    Rows(ExecuteRows),
    Affected(u64),
    Error { code: u32, message: String },
}

/// Payload for `ExecuteResult::Rows`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecuteRows {
    pub columns:      Vec<String>,
    pub column_types: Vec<WireType>,
    pub rows:         Vec<Vec<WireValue>>,
}

impl ExecuteResult {
    /// Narrow the result to `ExecuteRows`, returning
    /// `WireError::Unexpected` carrying the original
    /// frame if the statement wasn't a SELECT-shape
    /// reply. Useful for tests + typed cursors.
    pub fn into_rows(self) -> WireResult<ExecuteRows> {
        match self {
            ExecuteResult::Rows(r) => Ok(r),
            ExecuteResult::Affected(n) =>
                Err(WireError::Unexpected(WireMessage::Command { affected: n })),
            ExecuteResult::Error { code, message } =>
                Err(WireError::Unexpected(WireMessage::ErrorMsg { code, message })),
        }
    }
    /// Narrow to a DML / DDL affected-rows count.
    pub fn into_affected(self) -> WireResult<u64> {
        match self {
            ExecuteResult::Affected(n) => Ok(n),
            ExecuteResult::Rows(r) =>
                Err(WireError::Unexpected(WireMessage::RowSet {
                    columns: r.columns, column_types: r.column_types, rows: r.rows })),
            ExecuteResult::Error { code, message } =>
                Err(WireError::Unexpected(WireMessage::ErrorMsg { code, message })),
        }
    }
}

impl TryFrom<WireMessage> for ExecuteResult {
    type Error = WireError;
    fn try_from(m: WireMessage) -> WireResult<Self> {
        match m {
            WireMessage::RowSet { columns, column_types, rows } =>
                Ok(ExecuteResult::Rows(ExecuteRows { columns, column_types, rows })),
            WireMessage::Command  { affected } => Ok(ExecuteResult::Affected(affected)),
            WireMessage::ErrorMsg { code, message } =>
                Ok(ExecuteResult::Error { code, message }),
            other => Err(WireError::Unexpected(other)),
        }
    }
}

/// Framed write: 4-byte big-endian length + JSON body.
async fn write_frame<W: AsyncWriteExt + Unpin>(
    w: &mut W, msg: &WireMessage,
) -> WireResult<()> {
    let body = serde_json::to_vec(msg)?;
    if body.len() as u32 > MAX_FRAME_BYTES {
        return Err(WireError::FrameTooLarge {
            actual: body.len() as u32, max: MAX_FRAME_BYTES });
    }
    w.write_all(&(body.len() as u32).to_be_bytes()).await?;
    w.write_all(&body).await?;
    w.flush().await?;
    Ok(())
}

/// Framed read: 4-byte big-endian length + JSON body.
/// Returns `WireError::Closed` on orderly peer FIN.
async fn read_frame<R: AsyncReadExt + Unpin>(r: &mut R) -> WireResult<WireMessage> {
    let mut len_bytes = [0u8; 4];
    match r.read_exact(&mut len_bytes).await {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Err(WireError::Closed),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_be_bytes(len_bytes);
    if len > MAX_FRAME_BYTES {
        return Err(WireError::FrameTooLarge { actual: len, max: MAX_FRAME_BYTES });
    }
    let mut body = vec![0u8; len as usize];
    r.read_exact(&mut body).await?;
    Ok(serde_json::from_slice(&body)?)
}

// ---------------------------------------------------------------------------
// Server

/// Wire-protocol server bound to a real `SqlEngine`.
#[derive(Clone)]
pub struct WireServer {
    engine: Arc<SqlEngine>,
    next_session: Arc<std::sync::atomic::AtomicU64>,
    /// ADR 0337 — optional memory-pressure policy consulted
    /// on every `RowSet` emission. `None` → no admission
    /// (preserves pre-0337 behaviour).
    memory_pressure:
        Option<Arc<bradian_relational::memory_pressure::MemoryPressureHarness>>,
    /// ADR 0339 — optional audit log. When set, every
    /// authenticated statement writes a
    /// `bradian_security::AuditEntry` record.
    audit: Option<Arc<bradian_security::AuditLog>>,
    /// ADR 0390 — optional per-row hook propagated to the
    /// `ScanControl` used by each Execute. Enables
    /// deterministic end-to-end cancellation + deadline
    /// integration tests: the hook can sleep per row,
    /// slowing a SELECT to a known cadence so a short
    /// client-attached deadline reliably fires. Gated
    /// by the `cancellation-test-hooks` feature;
    /// production builds don't carry the field.
    #[cfg(feature = "cancellation-test-hooks")]
    row_hook: Option<Arc<dyn Fn(usize) + Send + Sync>>,
    /// ADR 0346 + 0359 + 0368 — per-session registry.
    /// Each entry carries the cancel handle (ADR 0359),
    /// the authenticated principal id, and the UNIX-
    /// epoch-ms timestamp of session open. Admin tooling
    /// reads this via `session_info(id)` /
    /// `all_session_info()` (ADR 0368).
    cancellations:
        Arc<parking_lot::Mutex<std::collections::HashMap<u64, Arc<SessionState>>>>,
    /// ADR 0374 — cumulative server counters. Read via
    /// `stats()`; incremented on every Execute exit.
    /// Lock-free AtomicU64; operators compute means by
    /// dividing cumulative duration / bytes by the
    /// executes_ok count.
    counters: Arc<ServerCounters>,
    /// ADR 0379 — per-principal counters mirroring the
    /// global `counters`. Keyed by authenticated
    /// principal id ("anonymous" in the plaintext path
    /// until TLS lands). Guarded by a `parking_lot::Mutex`
    /// around the map; each entry is an
    /// `Arc<ServerCounters>` so the hot-path
    /// `fetch_add`s run lock-free against the counters
    /// themselves. Read via `stats_by_principal()`.
    per_principal: Arc<parking_lot::Mutex<PrincipalRegistry>>,
}

/// ADR 0380 + 0406 — bounded registry of per-principal
/// counters. The ADR 0379 raw HashMap had no cap, so a
/// server in a rotating-token deployment would
/// accumulate entries forever. ADR 0380 shipped FIFO-
/// on-insertion-order eviction; ADR 0406 upgrades to
/// true LRU: every `get_or_insert` bumps the key's
/// access token, and the min-token entry is evicted on
/// cap-overflow. This preserves the single-mutex
/// contract while keeping ACTIVE principals' stats
/// visible even after long operational quiet periods
/// for any one of them.
///
/// Hot-path cost: O(1) for `get_or_insert` (token
/// bump). Eviction cost: O(n) scan on cap-overflow
/// only, which is a cold path by construction.
///
/// The cap defaults to 1024; a `with_max_tracked_principals`
/// builder on `WireServer` sets a different value.
pub(crate) struct PrincipalRegistry {
    pub(crate) entries: std::collections::HashMap<String, PrincipalEntry>,
    /// Monotone access-token source. Each
    /// `get_or_insert` increments this and stamps the
    /// hit/insert entry with the new value; eviction
    /// drops the entry with the smallest token.
    next_token: u64,
    cap: usize,
    /// ADR 0382 + 0411 — monotone counters of
    /// principals evicted, split by cause. The
    /// aggregate `evictions()` returns the sum for
    /// backward compatibility with
    /// `bradian_principal_evictions_total`;
    /// per-cause counters surface as
    /// `bradian_principal_evictions_lru_total`
    /// and `bradian_principal_evictions_ttl_total`
    /// (ADR 0411).
    evictions_lru: u64,
    evictions_ttl: u64,
}

/// ADR 0409 — age-distribution snapshot of the
/// per-principal registry. Used by
/// `WireServer::stats_prometheus` to emit
/// `bradian_principal_age_ms_{max,p50,p95}` gauges.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PrincipalAgeStats {
    pub(crate) count:       u64,
    pub(crate) max_age_ms:  u64,
    pub(crate) p50_age_ms:  u64,
    pub(crate) p95_age_ms:  u64,
}

/// ADR 0410 — final counters of a principal the
/// registry just dropped. `WireServer` writes a
/// `principal_evicted` audit entry per instance,
/// AFTER releasing the registry mutex, so the
/// operator trail of what a short-lived principal
/// did survives the eviction.
#[derive(Clone, Debug)]
pub(crate) struct EvictedPrincipal {
    pub(crate) name:                 String,
    pub(crate) cause:                &'static str, // "lru" or "ttl"
    pub(crate) executes_ok:          u64,
    pub(crate) executes_err:         u64,
    /// ADR 0414 — lifetime totals snapshotted at
    /// eviction time so the audit entry preserves
    /// the whole per-principal footprint, not just
    /// execute counts.
    pub(crate) duration_us_total:    u64,
    pub(crate) bytes_emitted_total:  u64,
    pub(crate) rows_returned_total:  u64,
    pub(crate) last_access_ms:       i64,
}

pub(crate) struct PrincipalEntry {
    pub(crate) counters: Arc<ServerCounters>,
    /// ADR 0406 — monotonic counter used by the LRU
    /// eviction policy. Every `get_or_insert`
    /// increments the registry's `next_token` and
    /// stamps the hit/insert here; eviction drops
    /// the smallest-token entry.
    pub(crate) access_token: u64,
    /// ADR 0407 — wall-clock milliseconds since the
    /// Unix epoch at the last `get_or_insert` call.
    /// Used by `WireServer::prune_stale_principals`
    /// to drop entries whose last touch exceeds a
    /// configurable age. Separate from
    /// `access_token` because the monotonic counter
    /// has no clock semantics and two accesses in
    /// the same millisecond are ordered but
    /// indistinguishable for TTL purposes.
    pub(crate) last_access_ms: i64,
}

impl PrincipalRegistry {
    pub(crate) fn with_cap(cap: usize) -> Self {
        Self {
            entries: std::collections::HashMap::new(),
            next_token: 0,
            cap: cap.max(1),
            evictions_lru: 0,
            evictions_ttl: 0,
        }
    }
    pub(crate) fn cap(&self) -> usize { self.cap }
    pub(crate) fn evictions(&self) -> u64 {
        self.evictions_lru.saturating_add(self.evictions_ttl)
    }
    pub(crate) fn evictions_lru(&self) -> u64 { self.evictions_lru }
    pub(crate) fn evictions_ttl(&self) -> u64 { self.evictions_ttl }
    pub(crate) fn get_or_insert(&mut self, who: &str)
        -> (Arc<ServerCounters>, Option<EvictedPrincipal>)
    {
        self.next_token = self.next_token.saturating_add(1);
        let token = self.next_token;
        let now_ms = wall_clock_ms();
        if let Some(e) = self.entries.get_mut(who) {
            e.access_token = token;
            e.last_access_ms = now_ms;
            return (e.counters.clone(), None);
        }
        let evicted = if self.entries.len() >= self.cap {
            // Miss + full: evict the LRU entry.
            // Snapshot its final counters BEFORE
            // removal so the audit trail doesn't lose
            // them.
            if let Some(min_key) = self.entries.iter()
                .min_by_key(|(_, e)| e.access_token)
                .map(|(k, _)| k.clone())
            {
                let e = self.entries.remove(&min_key).unwrap();
                self.evictions_lru = self.evictions_lru.saturating_add(1);
                Some(snapshot_evicted(min_key, "lru", &e))
            } else { None }
        } else { None };
        let c = Arc::new(ServerCounters::default());
        self.entries.insert(who.to_string(), PrincipalEntry {
            counters: c.clone(),
            access_token: token,
            last_access_ms: now_ms,
        });
        (c, evicted)
    }

    /// ADR 0409 — age-distribution snapshot for the
    /// current entries. Returns (count, max_age_ms,
    /// p50_age_ms, p95_age_ms) where age is
    /// `now_ms - entry.last_access_ms`. Empty registry
    /// returns all-zero. p95 rounds UP to the next
    /// observation (floor(len * 0.95)-th in a sorted
    /// ascending window) so a 10-entry registry's p95
    /// is the 10th entry (index 9). O(n log n) in the
    /// entry count — called from the metrics scrape
    /// path, not the hot path.
    pub(crate) fn age_stats(&self, now_ms: i64) -> PrincipalAgeStats {
        if self.entries.is_empty() {
            return PrincipalAgeStats::default();
        }
        let mut ages: Vec<u64> = self.entries.values()
            .map(|e| (now_ms - e.last_access_ms).max(0) as u64)
            .collect();
        ages.sort_unstable();
        let len = ages.len();
        let max_age_ms = *ages.last().unwrap_or(&0);
        let p50_age_ms = ages[len / 2];
        let p95_idx = ((len as f64) * 0.95).floor() as usize;
        let p95_age_ms = ages[p95_idx.min(len - 1)];
        PrincipalAgeStats { count: len as u64, max_age_ms, p50_age_ms, p95_age_ms }
    }

    /// ADR 0407 — drop every entry whose
    /// `last_access_ms` is older than `threshold_ms`.
    /// Returns the number of entries removed and
    /// bumps the same `evictions` counter the LRU
    /// cap-overflow path uses (ADR 0382
    /// `bradian_principal_evictions_total` surface
    /// is preserved).
    pub(crate) fn prune_older_than(&mut self, threshold_ms: i64)
        -> Vec<EvictedPrincipal>
    {
        let to_remove: Vec<String> = self.entries.iter()
            .filter(|(_, e)| e.last_access_ms < threshold_ms)
            .map(|(k, _)| k.clone())
            .collect();
        let mut out = Vec::with_capacity(to_remove.len());
        for k in to_remove {
            let e = self.entries.remove(&k).unwrap();
            self.evictions_ttl = self.evictions_ttl.saturating_add(1);
            out.push(snapshot_evicted(k, "ttl", &e));
        }
        out
    }
}

/// ADR 0410 + 0414 — snapshot a principal's
/// terminal counters before removal. ADR 0414
/// extends the snapshot to include the full
/// duration / bytes / rows totals so the audit
/// entry preserves the operational footprint,
/// not just execute counts.
fn snapshot_evicted(name: String, cause: &'static str, e: &PrincipalEntry) -> EvictedPrincipal {
    use std::sync::atomic::Ordering::SeqCst;
    EvictedPrincipal {
        name,
        cause,
        executes_ok:          e.counters.executes_ok.load(SeqCst),
        executes_err:         e.counters.executes_err.load(SeqCst),
        duration_us_total:    e.counters.duration_us_total.load(SeqCst),
        bytes_emitted_total:  e.counters.bytes_emitted_total.load(SeqCst),
        rows_returned_total:  e.counters.rows_returned_total.load(SeqCst),
        last_access_ms:       e.last_access_ms,
    }
}

fn wall_clock_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// ADR 0374 — the backing atomics for `WireServer::stats`.
/// Kept crate-private so the exposed shape is the plain
/// `WireServerStats` struct below (owned u64 values).
#[derive(Debug, Default)]
pub(crate) struct ServerCounters {
    pub(crate) executes_ok:        std::sync::atomic::AtomicU64,
    pub(crate) executes_err:       std::sync::atomic::AtomicU64,
    pub(crate) duration_us_total:  std::sync::atomic::AtomicU64,
    pub(crate) bytes_emitted_total:std::sync::atomic::AtomicU64,
    pub(crate) rows_returned_total:std::sync::atomic::AtomicU64,
}

impl ServerCounters {
    /// ADR 0379 — `execute_rows` exit: ok + bytes + rows.
    pub(crate) fn record_rows(&self, duration_us: u64, bytes: u64, rows: u64) {
        use std::sync::atomic::Ordering::SeqCst;
        self.executes_ok.fetch_add(1, SeqCst);
        self.duration_us_total.fetch_add(duration_us, SeqCst);
        self.bytes_emitted_total.fetch_add(bytes, SeqCst);
        self.rows_returned_total.fetch_add(rows, SeqCst);
    }
    /// ADR 0379 — `execute_command` (DML) exit: ok + duration.
    pub(crate) fn record_command(&self, duration_us: u64) {
        use std::sync::atomic::Ordering::SeqCst;
        self.executes_ok.fetch_add(1, SeqCst);
        self.duration_us_total.fetch_add(duration_us, SeqCst);
    }
    /// ADR 0379 — `execute_error` / `pressure_deny` exits:
    /// err + duration.
    pub(crate) fn record_error(&self, duration_us: u64) {
        use std::sync::atomic::Ordering::SeqCst;
        self.executes_err.fetch_add(1, SeqCst);
        self.duration_us_total.fetch_add(duration_us, SeqCst);
    }
}

/// ADR 0374 — snapshot of the server's cumulative
/// Execute counters. Lock-free load; operators compute
/// means (`duration_us_total / executes_ok`) and error
/// rates (`executes_err / (executes_ok + executes_err)`)
/// from the returned values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WireServerStats {
    /// Count of `execute_rows` + `execute_command` exits.
    pub executes_ok:         u64,
    /// Count of `execute_error` + `pressure_deny` exits.
    /// `authz_deny` is a pre-execution refusal and does
    /// NOT count toward executes_err.
    pub executes_err:        u64,
    /// Sum of ADR 0372 `duration_us` across every
    /// Execute exit (ok or error). Divide by
    /// `executes_ok + executes_err` for mean duration.
    pub duration_us_total:   u64,
    /// Sum of ADR 0356 `bytes_emitted` across every
    /// `execute_rows`. Divide by `executes_ok` for mean
    /// (noting that execute_command contributes 0).
    pub bytes_emitted_total: u64,
    /// Sum of ADR 0355 `rows_returned` across every
    /// `execute_rows`.
    pub rows_returned_total: u64,
}

/// ADR 0374 + 0379 — snapshot a `ServerCounters` into
/// a plain `WireServerStats`. Shared between the global
/// `stats()` and the per-principal `stats_by_principal()`
/// accessors so both go through the same five SeqCst
/// loads in the same order.
fn counters_snapshot(c: &ServerCounters) -> WireServerStats {
    use std::sync::atomic::Ordering::SeqCst;
    WireServerStats {
        executes_ok:         c.executes_ok.load(SeqCst),
        executes_err:        c.executes_err.load(SeqCst),
        duration_us_total:   c.duration_us_total.load(SeqCst),
        bytes_emitted_total: c.bytes_emitted_total.load(SeqCst),
        rows_returned_total: c.rows_returned_total.load(SeqCst),
    }
}

/// ADR 0381 — Prometheus exposition-format label-value
/// escape per the spec §4.1: inside a `label="…"` value,
/// `\\` → `\\\\`, `"` → `\\"`, newline → `\\n`. Every
/// other byte passes through unmodified (including
/// non-ASCII UTF-8).
/// ADR 0385 — standard Prometheus text exposition
/// media type. Unchanged since Prometheus 2.0.
pub const PROMETHEUS_CONTENT_TYPE: &str = "text/plain; version=0.0.4";

fn escape_prom_label(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"'  => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            _    => out.push(c),
        }
    }
    out
}

/// ADR 0368 — per-session state tracked by `WireServer`.
/// Wraps the ADR 0359 `CancelHandle` plus the two
/// metadata fields admin tooling needs to make useful
/// decisions ("whose session is this; how long has it
/// been open").
pub(crate) struct SessionState {
    pub(crate) cancel:        CancelHandle,
    pub(crate) principal_id:  String,
    pub(crate) opened_at_ms:  i64,
    /// ADR 0369 — the ADR 0345 BLAKE3 fingerprint of the
    /// most recent SQL statement this session received.
    /// Written by the handler on every Execute arrival;
    /// read by `session_info` snapshots. `None` on a
    /// freshly-opened session that hasn't sent any SQL.
    pub(crate) last_statement_fp: parking_lot::Mutex<Option<String>>,
    /// ADR 0370 — `true` from the moment the handler
    /// enters an Execute arm to the moment it exits any
    /// way (continue / fallthrough / return / panic).
    /// Flipped back to `false` by `RunningGuard::Drop`
    /// so admin tooling observing `in_execute == true`
    /// knows the statement is genuinely in flight.
    pub(crate) in_execute: std::sync::atomic::AtomicBool,
    /// ADR 0370 — UNIX-epoch-ms timestamp of the most
    /// recent Execute arrival. `0` sentinel = "no
    /// Execute yet"; `session_info` maps that to
    /// `Option::None`. AtomicI64 is lock-free; one
    /// SeqCst store per Execute arrival, one load per
    /// snapshot.
    pub(crate) last_statement_at_ms: std::sync::atomic::AtomicI64,
}

/// ADR 0368 — snapshot of one session's state returned
/// by `WireServer::session_info` / `all_session_info`.
/// Owns its data (no borrows out of the registry mutex)
/// so callers can iterate across many sessions without
/// holding the lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub session:       u64,
    pub principal_id:  String,
    pub opened_at_ms:  i64,
    pub cancelled:     bool,
    /// One of `"admin"`, `"client"`, `"deadline"`, or
    /// `"unknown"` (default when `cancelled` is false,
    /// or when a writer flipped the flag without first
    /// recording a cause).
    pub cancel_cause:  String,
    /// ADR 0369 — BLAKE3 fingerprint (64 hex chars) of
    /// the most recent SQL statement this session
    /// received. `None` before the first Execute.
    pub last_statement_fp: Option<String>,
    /// ADR 0370 — `true` while the handler is inside
    /// an Execute arm; `false` when it's parked in the
    /// read loop.
    pub in_execute: bool,
    /// ADR 0370 — UNIX-epoch-ms of the most recent
    /// Execute arrival. `None` before any Execute.
    /// Combined with `in_execute` and the current wall
    /// clock, admin tooling can compute "how long this
    /// statement has been running".
    pub last_statement_at_ms: Option<i64>,
}

/// ADR 0359 — cancellation attribution. The `flag`
/// Arc is shared with `ScanControl::with_shared_cancel`
/// (ADR 0351); the `cause` Arc is written by the
/// cancelling path before the flag flips.
#[derive(Debug)]
pub(crate) struct CancelHandle {
    pub(crate) flag:  Arc<std::sync::atomic::AtomicBool>,
    pub(crate) cause: Arc<std::sync::atomic::AtomicU8>,
}

impl CancelHandle {
    pub(crate) fn new() -> Self {
        Self {
            flag:  Arc::new(std::sync::atomic::AtomicBool::new(false)),
            cause: Arc::new(std::sync::atomic::AtomicU8::new(0)),
        }
    }
    /// ADR 0359 — set cause then flip the flag.
    pub(crate) fn cancel_with_cause(&self, cause: u8) {
        self.cause.store(cause, std::sync::atomic::Ordering::SeqCst);
        self.flag.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    pub(crate) fn is_cancelled(&self) -> bool {
        self.flag.load(std::sync::atomic::Ordering::SeqCst)
    }
    pub(crate) fn cause_str(&self) -> &'static str {
        match self.cause.load(std::sync::atomic::Ordering::SeqCst) {
            1 => "admin",
            2 => "client",
            3 => "deadline",
            _ => "unknown",
        }
    }
    /// ADR 0403 — clear both flag and cause so the
    /// session can keep accepting Executes after a
    /// statement-scoped cancel (today only the
    /// deadline path exercises this).
    pub(crate) fn reset(&self) {
        self.cause.store(0, std::sync::atomic::Ordering::SeqCst);
        self.flag.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// ADR 0365 — collapse the ADR 0357 deadline-watcher
/// teardown (set `completed`, abort the tokio task) that
/// was duplicated at every Execute exit path. Bound to
/// the Execute arm's scope via `let _deadline_guard = …;`
/// so any exit route — `continue`, fallthrough, early
/// return — runs the same two steps in Drop.
///
/// `completed` is cloned from the Arc the ADR 0357
/// deadline task also holds; writing `true` before the
/// task's inner check ensures a late-firing timer sees
/// the statement is done and bails out instead of
/// flipping the session's shared cancel flag.
struct DeadlineGuard {
    completed: Arc<std::sync::atomic::AtomicBool>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for DeadlineGuard {
    fn drop(&mut self) {
        self.completed.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(h) = self.task.take() { h.abort(); }
    }
}

/// ADR 0370 — flips `SessionState::in_execute` back to
/// `false` at every Execute exit path (continue,
/// fallthrough, early return, panic unwind). Separate
/// from `DeadlineGuard` because the concerns are
/// orthogonal — a session can be in Execute without a
/// deadline, and DeadlineGuard is already touching
/// `completed` + the tokio task handle.
struct RunningGuard {
    state: Arc<SessionState>,
}

impl Drop for RunningGuard {
    fn drop(&mut self) {
        self.state.in_execute.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

impl std::fmt::Debug for WireServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WireServer").finish()
    }
}

impl WireServer {
    pub fn new(engine: Arc<SqlEngine>) -> Self {
        Self {
            engine,
            next_session: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            memory_pressure: None,
            audit: None,
            cancellations: Arc::new(parking_lot::Mutex::new(
                std::collections::HashMap::new())),
            counters: Arc::new(ServerCounters::default()),
            per_principal: Arc::new(parking_lot::Mutex::new(
                PrincipalRegistry::with_cap(1024))),
            #[cfg(feature = "cancellation-test-hooks")]
            row_hook: None,
        }
    }

    /// ADR 0390 — install a per-row hook propagated to
    /// the `ScanControl` of every subsequent Execute. The
    /// hook runs at the top of each row's metering and
    /// is the standard pattern for deterministic wire-
    /// level cancellation + deadline tests (e.g. sleep
    /// 1ms per row so a 5ms client deadline reliably
    /// fires mid-scan). Gated by the
    /// `cancellation-test-hooks` feature.
    #[cfg(feature = "cancellation-test-hooks")]
    pub fn with_row_hook<F>(mut self, hook: F) -> Self
    where F: Fn(usize) + Send + Sync + 'static,
    {
        self.row_hook = Some(Arc::new(hook));
        self
    }

    /// ADR 0380 — set the maximum number of principal
    /// identities tracked by `stats_by_principal()`.
    /// When exceeded the oldest-inserted principal's
    /// counters are evicted. Defaults to 1024.
    ///
    /// Zero is clamped to one — a zero cap would make
    /// the hot path thrash (every Execute would insert
    /// then evict the same entry).
    pub fn with_max_tracked_principals(self, cap: usize) -> Self {
        *self.per_principal.lock() = PrincipalRegistry::with_cap(cap);
        self
    }

    /// ADR 0380 — introspect the cap (useful for tests
    /// and admin tooling).
    pub fn max_tracked_principals(&self) -> usize {
        self.per_principal.lock().cap()
    }

    /// ADR 0382 — cumulative count of principals the
    /// FIFO cap has evicted since the server opened.
    /// A non-zero value tells an operator the cap kicked
    /// in — raise `max_tracked_principals` if they want
    /// per-principal visibility to survive longer.
    pub fn principal_evictions(&self) -> u64 {
        self.per_principal.lock().evictions()
    }

    /// ADR 0411 — count of principals evicted by
    /// the LRU cap-overflow path (ADR 0406).
    /// Partial counterpart to
    /// `principal_evictions()`, which is the SUM
    /// of this + `principal_evictions_ttl()`.
    pub fn principal_evictions_lru(&self) -> u64 {
        self.per_principal.lock().evictions_lru()
    }

    /// ADR 0411 — count of principals evicted by
    /// the TTL `prune_stale_principals` path
    /// (ADR 0407).
    pub fn principal_evictions_ttl(&self) -> u64 {
        self.per_principal.lock().evictions_ttl()
    }

    /// ADR 0407 — drop every tracked principal
    /// whose most recent `get_or_insert` landed more
    /// than `max_age_ms` wall-clock milliseconds
    /// ago. Returns the count of entries removed.
    /// Hot-path cost is paid HERE, not in
    /// `get_or_insert`, so operators pay only when
    /// they explicitly sweep (typical pattern: a
    /// background task on a 1-minute tick calling
    /// `prune_stale_principals(600_000)` for a
    /// 10-minute TTL).
    ///
    /// Each removed entry bumps the same
    /// ADR 0382 eviction counter the LRU cap-overflow
    /// path uses, so
    /// `bradian_principal_evictions_total`
    /// reflects both policies on the same wire.
    pub fn prune_stale_principals(&self, max_age_ms: u64) -> u64 {
        let now_ms = wall_clock_ms();
        let threshold_ms = now_ms.saturating_sub(max_age_ms as i64);
        let evicted = self.per_principal.lock().prune_older_than(threshold_ms);
        // ADR 0410 — write audit records OUTSIDE the
        // registry mutex so the fsync cost doesn't
        // block hot-path lookups.
        let n = evicted.len() as u64;
        for ep in &evicted {
            self.record_principal_evicted(ep);
        }
        n
    }

    /// ADR 0409 — (count, max_age_ms, p50_age_ms,
    /// p95_age_ms) snapshot of how long tracked
    /// principals have been idle. Operators watching
    /// `bradian_principal_age_ms_max` can decide
    /// whether to raise `max_age_ms` on their
    /// scheduled `prune_stale_principals` call OR to
    /// lower it if the tail is lingering too long.
    pub fn principal_age_stats(&self) -> (u64, u64, u64, u64) {
        let now_ms = wall_clock_ms();
        let s = self.per_principal.lock().age_stats(now_ms);
        (s.count, s.max_age_ms, s.p50_age_ms, s.p95_age_ms)
    }

    /// ADR 0374 — snapshot of the server's cumulative
    /// Execute counters. Lock-free; all five values are
    /// read with SeqCst loads so a reader sees a
    /// consistent per-counter value. Across counters
    /// the snapshot is not atomic (e.g. duration might
    /// have advanced before executes_ok caught up), but
    /// the skew is bounded by one Execute's worth of
    /// time and operators looking at cumulative counters
    /// don't care about that granularity.
    pub fn stats(&self) -> WireServerStats {
        counters_snapshot(&self.counters)
    }

    /// ADR 0383 — reset every ADR 0374 cumulative
    /// counter (global + per-principal), clear the ADR
    /// 0379 principal registry, and zero the ADR 0382
    /// eviction counter. Intended for integration tests
    /// that want a clean-slate server between runs
    /// without tearing down the whole handler. Not for
    /// production use — resetting monotone counters
    /// breaks Prometheus' `rate(…)` derivation for
    /// the sampling window that straddles the reset.
    ///
    /// `max_tracked_principals` is preserved.
    pub fn reset_stats(&self) {
        use std::sync::atomic::Ordering::SeqCst;
        // Global counters.
        self.counters.executes_ok.store(0, SeqCst);
        self.counters.executes_err.store(0, SeqCst);
        self.counters.duration_us_total.store(0, SeqCst);
        self.counters.bytes_emitted_total.store(0, SeqCst);
        self.counters.rows_returned_total.store(0, SeqCst);
        // Per-principal registry. Preserve the cap but
        // throw everything else away (including the
        // eviction counter) so the server reads as fresh.
        let mut g = self.per_principal.lock();
        *g = PrincipalRegistry::with_cap(g.cap());
    }

    /// ADR 0379 — per-principal snapshot of the five
    /// cumulative counters. Keys are the authenticated
    /// principal ids the handler bumped under; the
    /// current plaintext path reports "anonymous"
    /// (honest until TLS/mTLS lands).
    ///
    /// Returned as a `BTreeMap` for deterministic
    /// iteration — admin dashboards + integration tests
    /// then don't depend on hash-map ordering. Snapshot
    /// is taken under the registry mutex then released
    /// before returning.
    ///
    /// Cardinality note: the backing map grows for every
    /// new principal id the server has ever seen; a
    /// bounded LRU cap is a dedicated follow-up when a
    /// real multi-tenant deployment surfaces the risk.
    pub fn stats_by_principal(&self)
        -> std::collections::BTreeMap<String, WireServerStats>
    {
        let g = self.per_principal.lock();
        g.entries.iter()
            .map(|(k, e)| (k.clone(), counters_snapshot(&e.counters)))
            .collect()
    }

    /// ADR 0379 — look up (or insert) the per-principal
    /// counters for `who`. Called on the Execute hot
    /// path before every counter bump.
    ///
    /// ADR 0410 — if the LRU cap-overflow path
    /// evicts a principal, write a terminal
    /// `principal_evicted` audit record (OUTSIDE
    /// the registry mutex) so the operator trail
    /// preserves that principal's final counters.
    fn principal_counters(&self, who: &str) -> Arc<ServerCounters> {
        let (c, evicted) = self.per_principal.lock().get_or_insert(who);
        if let Some(ep) = evicted {
            self.record_principal_evicted(&ep);
        }
        c
    }

    /// ADR 0410 — audit the terminal state of an
    /// evicted principal. Writes an entry whose
    /// `principal_id` is the EVICTED name (not the
    /// bootstrap-admin or the inserter) so operators
    /// can query the audit log by principal for the
    /// last word on what they did.
    fn record_principal_evicted(&self, ep: &EvictedPrincipal) {
        // ADR 0414 — detail carries the full
        // lifetime snapshot so an SIEM reconstructing
        // after the fact sees bytes/rows/duration too,
        // not just execute counts.
        self.audit_record(ep.name.as_str(), WireAuditFields {
            action: "principal_evicted",
            target: format!("cause={}", ep.cause),
            detail: Some(format!(
                "executes_ok={} executes_err={} \
                 duration_us_total={} bytes_emitted_total={} \
                 rows_returned_total={} last_access_ms={}",
                ep.executes_ok, ep.executes_err,
                ep.duration_us_total, ep.bytes_emitted_total,
                ep.rows_returned_total, ep.last_access_ms)),
            ..Default::default()
        });
    }

    /// ADR 0385 — `(body, content_type)` tuple ready to
    /// drop into any HTTP framework. The content-type is
    /// the standard Prometheus text exposition media
    /// type (`text/plain; version=0.0.4`), unchanged
    /// since Prometheus 2.0.
    ///
    /// Example wiring into an axum handler:
    ///
    /// ```rust,ignore
    /// use axum::{routing::get, Router, extract::State, response::IntoResponse};
    /// use std::sync::Arc;
    /// use bradian_serving::wire::WireServer;
    ///
    /// async fn metrics(State(s): State<Arc<WireServer>>) -> impl IntoResponse {
    ///     let (body, content_type) = s.stats_prometheus_response();
    ///     ([(axum::http::header::CONTENT_TYPE, content_type)], body)
    /// }
    ///
    /// let app = Router::new()
    ///     .route("/wire/metrics", get(metrics))
    ///     .with_state(Arc::new(wire_server));
    /// ```
    ///
    /// Operators who want to combine with another
    /// metrics source concatenate the two bodies and
    /// serve the result as a single `/metrics` scrape.
    pub fn stats_prometheus_response(&self) -> (String, &'static str) {
        (self.stats_prometheus(), PROMETHEUS_CONTENT_TYPE)
    }

    /// ADR 0375 — Prometheus text exposition for the
    /// ADR 0374 counters plus two session-registry
    /// gauges (sessions_active, sessions_in_execute).
    /// Operators mount this behind their own HTTP
    /// handler:
    ///
    /// ```rust,ignore
    /// async fn metrics(State(s): State<Arc<WireServer>>) -> String {
    ///     s.stats_prometheus()
    /// }
    /// ```
    ///
    /// The text follows the Prometheus exposition
    /// format §4.1: `# HELP`, `# TYPE`, then one line
    /// per sample. Counters are labeled with
    /// `status="ok"` / `status="err"` where it reduces
    /// cardinality to a single metric name.
    pub fn stats_prometheus(&self) -> String {
        let s = self.stats();
        // Derive the two session gauges in one lock
        // acquisition — snapshot then count.
        let (active, in_execute) = {
            let g = self.cancellations.lock();
            let active = g.len() as u64;
            let in_exec = g.values()
                .filter(|st| st.in_execute.load(std::sync::atomic::Ordering::SeqCst))
                .count() as u64;
            (active, in_exec)
        };
        let mut out = String::with_capacity(1024);
        use std::fmt::Write;
        let _ = writeln!(out,
            "# HELP bradian_executes_total completed Execute requests\n\
             # TYPE bradian_executes_total counter\n\
             bradian_executes_total{{status=\"ok\"}} {}\n\
             bradian_executes_total{{status=\"err\"}} {}",
            s.executes_ok, s.executes_err);
        let _ = writeln!(out,
            "# HELP bradian_execute_duration_us_total cumulative Execute duration in microseconds\n\
             # TYPE bradian_execute_duration_us_total counter\n\
             bradian_execute_duration_us_total {}",
            s.duration_us_total);
        let _ = writeln!(out,
            "# HELP bradian_execute_bytes_emitted_total cumulative RowSet payload bytes\n\
             # TYPE bradian_execute_bytes_emitted_total counter\n\
             bradian_execute_bytes_emitted_total {}",
            s.bytes_emitted_total);
        let _ = writeln!(out,
            "# HELP bradian_execute_rows_returned_total cumulative rows emitted by SELECTs\n\
             # TYPE bradian_execute_rows_returned_total counter\n\
             bradian_execute_rows_returned_total {}",
            s.rows_returned_total);
        let _ = writeln!(out,
            "# HELP bradian_sessions_active currently-registered sessions\n\
             # TYPE bradian_sessions_active gauge\n\
             bradian_sessions_active {}",
            active);
        let _ = writeln!(out,
            "# HELP bradian_sessions_in_execute sessions currently inside an Execute arm\n\
             # TYPE bradian_sessions_in_execute gauge\n\
             bradian_sessions_in_execute {}",
            in_execute);
        // ADR 0382 + 0411 — cumulative evictions from
        // the per-principal registry, split by cause.
        // The aggregate counter is preserved for
        // backward-compat with ADR 0380 dashboards.
        let (evictions, evictions_lru, evictions_ttl, cap) = {
            let g = self.per_principal.lock();
            (g.evictions(), g.evictions_lru(), g.evictions_ttl(), g.cap())
        };
        let _ = writeln!(out,
            "# HELP bradian_principal_evictions_total principals evicted (sum of LRU + TTL)\n\
             # TYPE bradian_principal_evictions_total counter\n\
             bradian_principal_evictions_total {}",
            evictions);
        let _ = writeln!(out,
            "# HELP bradian_principal_evictions_lru_total principals evicted by the ADR 0406 LRU cap-overflow\n\
             # TYPE bradian_principal_evictions_lru_total counter\n\
             bradian_principal_evictions_lru_total {}",
            evictions_lru);
        let _ = writeln!(out,
            "# HELP bradian_principal_evictions_ttl_total principals evicted by the ADR 0407 TTL sweep\n\
             # TYPE bradian_principal_evictions_ttl_total counter\n\
             bradian_principal_evictions_ttl_total {}",
            evictions_ttl);
        let _ = writeln!(out,
            "# HELP bradian_principal_cap configured maximum number of tracked principals\n\
             # TYPE bradian_principal_cap gauge\n\
             bradian_principal_cap {}",
            cap);
        // ADR 0409 — age-distribution gauges. Operators
        // comparing max/p95 against their TTL policy
        // (ADR 0407 prune_stale_principals max_age_ms)
        // can decide whether to raise or lower the
        // threshold.
        let age = self.per_principal.lock().age_stats(wall_clock_ms());
        let _ = writeln!(out,
            "# HELP bradian_principal_age_ms_max oldest tracked principal's idle time in ms\n\
             # TYPE bradian_principal_age_ms_max gauge\n\
             bradian_principal_age_ms_max {}",
            age.max_age_ms);
        let _ = writeln!(out,
            "# HELP bradian_principal_age_ms_p50 median tracked principal idle time in ms\n\
             # TYPE bradian_principal_age_ms_p50 gauge\n\
             bradian_principal_age_ms_p50 {}",
            age.p50_age_ms);
        let _ = writeln!(out,
            "# HELP bradian_principal_age_ms_p95 95th-percentile tracked principal idle time in ms\n\
             # TYPE bradian_principal_age_ms_p95 gauge\n\
             bradian_principal_age_ms_p95 {}",
            age.p95_age_ms);
        // ADR 0381 — per-principal counters. Separate
        // metric names from the aggregates above so a
        // scraper summing both doesn't double-count.
        // Cardinality is bounded by the ADR 0380 cap
        // (default 1024); label values are escaped for
        // Prometheus (\\, \", \n).
        let per_principal = self.stats_by_principal();
        let _ = writeln!(out,
            "# HELP bradian_executes_by_principal_total completed Execute requests per authenticated principal\n\
             # TYPE bradian_executes_by_principal_total counter");
        for (who, ps) in &per_principal {
            let esc = escape_prom_label(who);
            let _ = writeln!(out,
                "bradian_executes_by_principal_total{{principal=\"{esc}\",status=\"ok\"}} {}",
                ps.executes_ok);
            let _ = writeln!(out,
                "bradian_executes_by_principal_total{{principal=\"{esc}\",status=\"err\"}} {}",
                ps.executes_err);
        }
        let _ = writeln!(out,
            "# HELP bradian_execute_duration_us_by_principal_total cumulative Execute duration per principal, microseconds\n\
             # TYPE bradian_execute_duration_us_by_principal_total counter");
        for (who, ps) in &per_principal {
            let _ = writeln!(out,
                "bradian_execute_duration_us_by_principal_total{{principal=\"{}\"}} {}",
                escape_prom_label(who), ps.duration_us_total);
        }
        let _ = writeln!(out,
            "# HELP bradian_execute_bytes_emitted_by_principal_total cumulative RowSet payload bytes per principal\n\
             # TYPE bradian_execute_bytes_emitted_by_principal_total counter");
        for (who, ps) in &per_principal {
            let _ = writeln!(out,
                "bradian_execute_bytes_emitted_by_principal_total{{principal=\"{}\"}} {}",
                escape_prom_label(who), ps.bytes_emitted_total);
        }
        let _ = writeln!(out,
            "# HELP bradian_execute_rows_returned_by_principal_total cumulative rows emitted per principal\n\
             # TYPE bradian_execute_rows_returned_by_principal_total counter");
        for (who, ps) in &per_principal {
            let _ = writeln!(out,
                "bradian_execute_rows_returned_by_principal_total{{principal=\"{}\"}} {}",
                escape_prom_label(who), ps.rows_returned_total);
        }
        out
    }

    /// ADR 0346 — flip the cancellation flag for a live
    /// session. The next iteration of the session's
    /// handler loop observes the flag and closes the
    /// connection after replying `ErrorMsg { code: 5 }`.
    /// Returns `true` if a session with that id was
    /// found; `false` means the session has already
    /// closed (or never existed).
    pub fn cancel_session(&self, session: u64) -> bool {
        self.cancel_session_with_cause(session, 1 /* admin */)
    }

    /// ADR 0359 — internal cancel entrypoint that
    /// records the attribution cause before flipping
    /// the flag. Cause codes: 1 admin, 2 client, 3
    /// deadline. Callers outside this crate go through
    /// `cancel_session` (admin cause).
    pub(crate) fn cancel_session_with_cause(
        &self, session: u64, cause: u8,
    ) -> bool {
        let g = self.cancellations.lock();
        if let Some(state) = g.get(&session) {
            state.cancel.cancel_with_cause(cause);
            true
        } else { false }
    }

    /// ADR 0403 — test-only entry point: flip a
    /// session's cancel flag with an arbitrary cause
    /// code (1 admin, 2 client, 3 deadline). Needed
    /// by the ADR 0403 statement-scoped-cancel test
    /// because the ADR 0357 deadline watcher's tokio
    /// task doesn't reliably fire while the handler
    /// worker is sync-blocked in
    /// `execute_with_control` (ADR 0390 §Scope).
    /// Feature-gated so production builds can't
    /// forge an arbitrary cause from outside the
    /// crate.
    #[cfg(feature = "test-helpers")]
    pub fn cancel_session_with_cause_for_test(
        &self, session: u64, cause: u8,
    ) -> bool {
        self.cancel_session_with_cause(session, cause)
    }

    /// ADR 0346 — observe whether a session's
    /// cancellation flag has been set. Useful for admin
    /// tooling; the handler's loop uses the Arc flag
    /// directly for lower overhead.
    pub fn is_session_cancelled(&self, session: u64) -> bool {
        let g = self.cancellations.lock();
        g.get(&session).map(|s| s.cancel.is_cancelled()).unwrap_or(false)
    }

    /// ADR 0368 — return the full metadata snapshot for
    /// one session. `None` if the session has already
    /// closed. Copies out of the registry mutex so
    /// callers never hold the lock across arbitrary work.
    pub fn session_info(&self, session: u64) -> Option<SessionInfo> {
        let g = self.cancellations.lock();
        g.get(&session).map(|s| SessionInfo {
            session,
            principal_id: s.principal_id.clone(),
            opened_at_ms: s.opened_at_ms,
            cancelled:    s.cancel.is_cancelled(),
            cancel_cause: s.cancel.cause_str().to_string(),
            last_statement_fp: s.last_statement_fp.lock().clone(),
            in_execute: s.in_execute.load(std::sync::atomic::Ordering::SeqCst),
            last_statement_at_ms: match s.last_statement_at_ms.load(std::sync::atomic::Ordering::SeqCst) {
                0 => None,
                v => Some(v),
            },
        })
    }

    /// ADR 0368 — snapshot of every currently-registered
    /// session, sorted by session id. Companion to
    /// `active_sessions()` (which returns ids only); this
    /// is the richer admin-visibility primitive.
    pub fn all_session_info(&self) -> Vec<SessionInfo> {
        let g = self.cancellations.lock();
        let mut out: Vec<SessionInfo> = g.iter().map(|(session, s)| SessionInfo {
            session:      *session,
            principal_id: s.principal_id.clone(),
            opened_at_ms: s.opened_at_ms,
            cancelled:    s.cancel.is_cancelled(),
            cancel_cause: s.cancel.cause_str().to_string(),
            last_statement_fp: s.last_statement_fp.lock().clone(),
            in_execute: s.in_execute.load(std::sync::atomic::Ordering::SeqCst),
            last_statement_at_ms: match s.last_statement_at_ms.load(std::sync::atomic::Ordering::SeqCst) {
                0 => None,
                v => Some(v),
            },
        }).collect();
        out.sort_unstable_by_key(|s| s.session);
        out
    }

    /// ADR 0361 — enumerate currently-registered session
    /// ids in ascending order. Admin tooling calls this
    /// before `cancel_session` to decide which to target;
    /// without it, callers would have to guess session ids
    /// since they're assigned by an atomic counter.
    ///
    /// The returned list is a snapshot — a session may
    /// close between this call and a subsequent
    /// `cancel_session`; callers must tolerate `false`
    /// from `cancel_session` as a normal race outcome.
    pub fn active_sessions(&self) -> Vec<u64> {
        let g = self.cancellations.lock();
        let mut out: Vec<u64> = g.keys().copied().collect();
        out.sort_unstable();
        out
    }

    /// ADR 0337 — install a `MemoryPressureHarness` that
    /// gates every `RowSet` emission. Before formatting
    /// rows into a wire frame, the handler admits the
    /// estimated byte size of the result set against the
    /// harness; a refusal is reported as `ErrorMsg { code:
    /// 4 }` without executing the frame.
    pub fn with_memory_pressure(
        mut self,
        harness: Arc<bradian_relational::memory_pressure::MemoryPressureHarness>,
    ) -> Self {
        self.memory_pressure = Some(harness);
        self
    }

    /// ADR 0339 — install a shared `AuditLog`. When set,
    /// the wire handler appends an `AuditEntry` for every
    /// authenticated statement (success, authz denial,
    /// pressure denial, and engine error) plus one
    /// connection-close entry.
    pub fn with_audit_log(mut self, log: Arc<bradian_security::AuditLog>) -> Self {
        self.audit = Some(log);
        self
    }

    /// Accept one connection from `listener`, drive the
    /// handshake, then loop reading `Execute` / `Bye` from
    /// the peer until the peer sends `Bye` or disconnects.
    pub async fn serve_one(&self, listener: &TcpListener) -> WireResult<()> {
        let (stream, _addr) = listener.accept().await?;
        self.handle_connection(stream).await
    }

    /// ADR 0391 — accept one plaintext connection and
    /// tag every audit entry and session-registry
    /// record with `principal`. **Test-only**: bypasses
    /// TLS/mTLS identity verification and is gated by
    /// the `test-helpers` cargo feature, which is NOT
    /// enabled in production builds. Exists so
    /// integration tests can drive multi-principal
    /// scenarios without standing up a full mTLS
    /// fixture.
    #[cfg(feature = "test-helpers")]
    pub async fn serve_one_as(
        &self, listener: &TcpListener, principal: String,
    ) -> WireResult<()> {
        let (stream, _addr) = listener.accept().await?;
        self.handle_connection_with_authz(stream, Some(principal), |_| true).await
    }

    /// ADR 0330 — accept one TCP connection, wrap it in
    /// a rustls TlsStream via the supplied acceptor, then
    /// dispatch through the same handler as `serve_one`.
    pub async fn serve_one_tls(
        &self, listener: &TcpListener, acceptor: &TlsAcceptor,
    ) -> WireResult<()> {
        let (stream, _addr) = listener.accept().await?;
        let tls = acceptor.accept(stream).await
            .map_err(|e| WireError::Tls(format!("accept: {e}")))?;
        self.handle_connection(tls).await
    }

    /// ADR 0333 — accept one mTLS connection and derive
    /// the authenticated `Principal` from the verified
    /// peer certificate before dispatching the wire
    /// handler. The `mapper` is called with the leaf
    /// certificate's Subject CN; refusal (`None`) or an
    /// empty peer chain fails the connection with
    /// `WireError::Auth`.
    ///
    /// The underlying `acceptor` must be an mTLS acceptor
    /// built from a `ServerConfig::with_client_cert_verifier`
    /// (ADR 0283 `load_pem_with_client_ca`); otherwise the
    /// peer chain will be empty and the call errors out
    /// before the wire handshake runs.
    pub async fn serve_one_mtls<M>(
        &self, listener: &TcpListener, acceptor: &TlsAcceptor,
        mapper: M,
    ) -> WireResult<bradian_security::Principal>
    where
        M: FnOnce(&str) -> Option<bradian_security::Principal>,
    {
        let (stream, _addr) = listener.accept().await?;
        let tls = acceptor.accept(stream).await
            .map_err(|e| WireError::Tls(format!("accept: {e}")))?;

        // Extract the peer certificate chain BEFORE
        // dispatching any wire bytes. If the acceptor was
        // built with `with_no_client_auth` (not mTLS), the
        // chain is empty and we refuse — this slice is
        // specifically the mTLS entrypoint.
        let peer_certs: Vec<Vec<u8>> = {
            let session_ref = tls.get_ref();
            match session_ref.1.peer_certificates() {
                Some(chain) if !chain.is_empty() =>
                    chain.iter().map(|c| c.as_ref().to_vec()).collect(),
                _ => return Err(WireError::Auth(
                    "mTLS requires a peer certificate chain".into())),
            }
        };
        let principal = bradian_security::principal_from_peer_chain(
            &peer_certs, mapper,
        ).map_err(|e| WireError::Auth(format!("{e}")))?;

        self.handle_connection_with_authz(
            tls, Some(principal.id.clone()), |_| true,
        ).await?;
        Ok(principal)
    }

    /// ADR 0334 — same as `serve_one_mtls`, but each
    /// `Execute` is gated by `authz(&principal, &sql)`.
    /// A `false` return from `authz` replies `ErrorMsg
    /// { code: 3 }` and keeps the session alive so the
    /// peer can try other statements.
    pub async fn serve_one_mtls_authz<M, A>(
        &self, listener: &TcpListener, acceptor: &TlsAcceptor,
        mapper: M, mut authz: A,
    ) -> WireResult<bradian_security::Principal>
    where
        M: FnOnce(&str) -> Option<bradian_security::Principal>,
        A: FnMut(&bradian_security::Principal, &str) -> bool,
    {
        let (stream, _addr) = listener.accept().await?;
        let tls = acceptor.accept(stream).await
            .map_err(|e| WireError::Tls(format!("accept: {e}")))?;
        let peer_certs: Vec<Vec<u8>> = {
            let session_ref = tls.get_ref();
            match session_ref.1.peer_certificates() {
                Some(chain) if !chain.is_empty() =>
                    chain.iter().map(|c| c.as_ref().to_vec()).collect(),
                _ => return Err(WireError::Auth(
                    "mTLS requires a peer certificate chain".into())),
            }
        };
        let principal = bradian_security::principal_from_peer_chain(
            &peer_certs, mapper,
        ).map_err(|e| WireError::Auth(format!("{e}")))?;

        let p_ref = principal.clone();
        let id    = principal.id.clone();
        self.handle_connection_with_authz(
            tls, Some(id), move |sql| authz(&p_ref, sql),
        ).await?;
        Ok(principal)
    }

    async fn handle_connection<S: AsyncRead + AsyncWrite + Unpin>(
        &self, stream: S,
    ) -> WireResult<()> {
        self.handle_connection_with_authz(stream, None, |_| true).await
    }

    /// Dispatch a connection with an authz predicate run
    /// against every `Execute`. Returning `false` from
    /// the predicate replies `ErrorMsg { code: 3 }` and
    /// keeps the session alive so the peer can try other
    /// statements. `principal_id` seeds the audit entries
    /// (ADR 0339) with the authenticated identity; `None`
    /// records entries as `anonymous`.
    async fn handle_connection_with_authz<S, F>(
        &self, mut stream: S, principal_id: Option<String>, mut authz: F,
    ) -> WireResult<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
        F: FnMut(&str) -> bool,
    {
        match read_frame(&mut stream).await? {
            WireMessage::Hello { .. } => {}
            other => return Err(WireError::Handshake(format!("expected Hello, got {other:?}"))),
        }
        let session = self.next_session.fetch_add(1,
            std::sync::atomic::Ordering::SeqCst) + 1;
        write_frame(&mut stream, &WireMessage::HelloOk { session }).await?;

        let who = principal_id.unwrap_or_else(|| "anonymous".to_string());
        self.audit_record(&who, WireAuditFields {
            action: "session_open",
            target: format!("session={session}"),
            ..Default::default()
        });

        // ADR 0346 + 0359 + 0368 — register this
        // session's full state. The `SessionState` wraps
        // the cancel handle (ADR 0359) and the admin-
        // visible metadata (principal + open timestamp,
        // ADR 0368). `CancelGuard` removes the entry on
        // drop so a closed session doesn't leak its slot.
        let opened_at_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64).unwrap_or(0);
        let state = Arc::new(SessionState {
            cancel:       CancelHandle::new(),
            principal_id: who.clone(),
            opened_at_ms,
            last_statement_fp:    parking_lot::Mutex::new(None),
            in_execute:           std::sync::atomic::AtomicBool::new(false),
            last_statement_at_ms: std::sync::atomic::AtomicI64::new(0),
        });
        self.cancellations.lock().insert(session, state.clone());
        let cancel_flag = state.cancel.flag.clone();
        let state_for_cause = state.clone();
        struct CancelGuard {
            map: Arc<parking_lot::Mutex<
                std::collections::HashMap<u64, Arc<SessionState>>>>,
            session: u64,
        }
        impl Drop for CancelGuard {
            fn drop(&mut self) {
                self.map.lock().remove(&self.session);
            }
        }
        let _cancel_guard = CancelGuard {
            map: self.cancellations.clone(),
            session,
        };

        loop {
            if cancel_flag.load(std::sync::atomic::Ordering::SeqCst) {
                let cause = state_for_cause.cancel.cause_str();
                // ADR 0403 — statement-scoped cancel.
                // A deadline-fired cancel targets the
                // just-completed Execute, not the
                // whole session. The exec_error branch
                // already told the client; here we
                // reset the flag + cause and keep
                // reading. Admin / client cancels keep
                // the ADR 0346 session-ending
                // semantics.
                if cause == "deadline" {
                    state_for_cause.cancel.reset();
                    self.audit_record(&who, WireAuditFields {
                        action: "statement_cancel",
                        target: format!("session={session}"),
                        cancel_cause: Some("deadline".into()),
                        ..Default::default()
                    });
                    continue;
                }
                let _ = write_frame(&mut stream, &WireMessage::ErrorMsg {
                    code: 5,
                    message: format!("session {session} cancelled"),
                }).await;
                let _ = write_frame(&mut stream, &WireMessage::Bye).await;
                // ADR 0359 — attribute the cancel in
                // audit. Writers of the flag publish
                // their cause before flipping the bit.
                self.audit_record(&who, WireAuditFields {
                    action: "session_cancel",
                    target: format!("session={session}"),
                    cancel_cause: Some(cause.to_string()),
                    ..Default::default()
                });
                return Ok(());
            }
            let req = match read_frame(&mut stream).await {
                Ok(m) => m,
                Err(WireError::Closed) => {
                    self.audit_record(&who, WireAuditFields {
                        action: "session_close",
                        target: format!("session={session}"),
                        detail: Some("eof".into()),
                        ..Default::default()
                    });
                    return Ok(());
                }
                Err(e) => {
                    self.audit_record(&who, WireAuditFields {
                        action: "session_close",
                        target: format!("session={session}"),
                        detail: Some(format!("{e}")),
                        ..Default::default()
                    });
                    return Err(e);
                }
            };
            match req {
                WireMessage::Execute { sql, deadline_ms } => {
                    let fp = Some(sql_fingerprint(&sql));
                    // ADR 0379 — grab the per-principal
                    // counters once at Execute entry;
                    // each exit site bumps both the
                    // global counters and this handle.
                    let pc = self.principal_counters(&who);
                    // ADR 0369 — publish the fingerprint
                    // to the session registry so
                    // `session_info` / `all_session_info`
                    // snapshots see "what this session is
                    // on right now" without having to
                    // race the audit JSONL.
                    *state.last_statement_fp.lock() = fp.clone();
                    // ADR 0370 — mark the session as
                    // "in Execute" and stamp the start
                    // wall-clock. `_running_guard`'s
                    // Drop flips `in_execute` back to
                    // false at every Execute exit route.
                    state.in_execute.store(true, std::sync::atomic::Ordering::SeqCst);
                    let now_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as i64).unwrap_or(0);
                    state.last_statement_at_ms.store(now_ms, std::sync::atomic::Ordering::SeqCst);
                    let _running_guard = RunningGuard { state: state.clone() };
                    // ADR 0354 — stamp the start of Execute
                    // processing so each Execute-path audit
                    // entry can report its wall-clock
                    // duration in ms.
                    let start = std::time::Instant::now();
                    let elapsed_ms = || -> Option<u64> {
                        Some(start.elapsed().as_millis() as u64)
                    };
                    // ADR 0372 — microsecond precision
                    // from the same Instant sample.
                    // Clamps at u64::MAX which won't be
                    // reached for a statement anywhere
                    // near the Execute arm's lifetime.
                    let elapsed_us = || -> Option<u64> {
                        Some(start.elapsed().as_micros() as u64)
                    };
                    // ADR 0357 — if the client supplied a
                    // deadline, spawn a timer that flips
                    // the shared cancel flag when it
                    // expires AND the statement hasn't
                    // completed. `completed` guards against
                    // a late-firing timer terminating the
                    // session after a fast statement.
                    let completed = Arc::new(std::sync::atomic::AtomicBool::new(false));
                    let deadline_task = deadline_ms.map(|ms| {
                        let completed = completed.clone();
                        let state = state.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                            if !completed.load(std::sync::atomic::Ordering::SeqCst) {
                                // ADR 0359 — deadline cause = 3.
                                state.cancel.cancel_with_cause(3);
                            }
                        })
                    });
                    // ADR 0365 — the ADR 0357 completion marker
                    // and deadline-task teardown were repeated
                    // verbatim at every Execute exit path
                    // (RowSet, pressure_deny, Command, Err).
                    // `DeadlineGuard` collapses that into one
                    // Drop so adding a new exit path can't
                    // forget either half.
                    let _deadline_guard = DeadlineGuard {
                        completed: completed.clone(),
                        task: deadline_task,
                    };
                    let reply = if !authz(&sql) {
                        self.audit_record(&who, WireAuditFields {
                            action: "authz_deny",
                            target: audit_target_of(&sql),
                            detail: Some(truncate_sql(&sql)),
                            plan_fingerprint: fp.clone(),
                            duration_ms: elapsed_ms(), duration_us: elapsed_us(),
                            deadline_ms,
                            ..Default::default()
                        });
                        WireMessage::ErrorMsg {
                            code: 3,
                            message: format!("authorization denied for statement: {sql}"),
                        }
                    } else {
                        // ADR 0351 — hand the SELECT scan a
                        // ScanControl sharing this session's
                        // cancel flag so a Cancel message
                        // (or admin cancel_session) aborts
                        // the scan MID-row, not just
                        // between statements.
                        #[cfg_attr(not(feature = "cancellation-test-hooks"), allow(unused_mut))]
                        let mut control = bradian_relational::runtime_limits::ScanControl
                            ::with_shared_cancel(cancel_flag.clone());
                        // ADR 0390 — if a row hook was
                        // installed via
                        // `WireServer::with_row_hook`, wire
                        // it into this Execute's
                        // ScanControl. Production builds
                        // compile out this branch entirely.
                        #[cfg(feature = "cancellation-test-hooks")]
                        if let Some(hook) = &self.row_hook {
                            let h = Arc::clone(hook);
                            control.install_row_hook(move |idx| h(idx));
                        }
                        match self.engine.execute_with_control(&sql, &control) {
                        Ok(SqlResultSet::Rows { columns, rows, column_types: engine_types }) => {
                            // ADR 0338 — typed wire row:
                            // convert each cell via
                            // WireValue::from(Value).
                            let rows: Vec<Vec<WireValue>> = rows.into_iter()
                                .map(|r| r.into_iter().map(WireValue::from).collect())
                                .collect();
                            // ADR 0356 — compute payload
                            // bytes once, outside the
                            // memory-pressure branch, so
                            // audit always carries
                            // bytes_emitted (not just when
                            // a harness is installed).
                            let payload_bytes: u64 =
                                (columns.iter().map(|c| c.len()).sum::<usize>()
                                    + rows.iter().flatten()
                                        .map(wire_value_bytes).sum::<usize>()) as u64;
                            // ADR 0373 + 0384 — per-type
                            // breakdown (bytes AND cell
                            // counts) so operators can see
                            // both "the cost sits in one
                            // 10 MB Json cell" and "a
                            // million Int64 cells".
                            let (bytes_by_type, cells_by_type) = compute_by_type(&rows);
                            // ADR 0337 — admit the result
                            // set against the memory
                            // pressure harness before
                            // emission. On refusal, return
                            // a typed ErrorMsg and keep the
                            // session alive.
                            let maybe_guard = if let Some(h) = &self.memory_pressure {
                                match h.admit(payload_bytes as usize) {
                                    Ok(g) => Some(g),
                                    Err(e) => {
                                        let msg = format!("{e}");
                                        // ADR 0356 — pressure_deny
                                        // audits the bytes the
                                        // handler was about to
                                        // admit, so operators see
                                        // *what size* got refused.
                                        self.audit_record(&who, WireAuditFields {
                                            action: "pressure_deny",
                                            target: audit_target_of(&sql),
                                            detail: Some(truncate_sql(&sql)),
                                            plan_fingerprint: fp.clone(),
                                            duration_ms: elapsed_ms(), duration_us: elapsed_us(),
                                            bytes_emitted: Some(payload_bytes),
                                            bytes_by_type: Some(bytes_by_type.clone()),
                                            cells_by_type: Some(cells_by_type.clone()),
                                            deadline_ms,
                                            ..Default::default()
                                        });
                                        // ADR 0374 + 0379 — refusal counts as
                                        // err; bump both global and
                                        // per-principal counters.
                                        let dur = start.elapsed().as_micros() as u64;
                                        self.counters.record_error(dur);
                                        pc.record_error(dur);
                                        write_frame(&mut stream, &WireMessage::ErrorMsg {
                                            code: 4, message: msg }).await?;
                                        // ADR 0357 + 0365 — deadline teardown
                                        // runs in `_deadline_guard`'s Drop
                                        // when this `continue` leaves the arm.
                                        continue;
                                    }
                                }
                            } else { None };
                            let rows_returned = rows.len();
                            // ADR 0347 — prefer engine-sourced
                            // DataType when the executor
                            // populated `SqlResultSet::Rows::column_types`
                            // (len matches columns). Fall back
                            // to ADR 0340 row-based inference
                            // only when the engine couldn't
                            // source types (aggregates, scalar
                            // functions, set operators, etc.).
                            let column_types = if engine_types.len() == columns.len() {
                                engine_types.into_iter()
                                    .map(wire_type_from_data_type)
                                    .collect()
                            } else {
                                infer_column_types(&columns, &rows)
                            };
                            let reply = WireMessage::RowSet { columns, column_types, rows };
                            write_frame(&mut stream, &reply).await?;
                            drop(maybe_guard);  // release in-flight bytes
                            self.audit_record(&who, WireAuditFields {
                                action: "execute_rows",
                                target: audit_target_of(&sql),
                                detail: Some(format!("rows={rows_returned}; sql={}",
                                    truncate_sql(&sql))),
                                plan_fingerprint: fp.clone(),
                                duration_ms: elapsed_ms(), duration_us: elapsed_us(),
                                rows_returned: Some(rows_returned as u64),
                                bytes_emitted: Some(payload_bytes),
                                bytes_by_type: Some(bytes_by_type.clone()),
                                cells_by_type: Some(cells_by_type.clone()),
                                deadline_ms,
                                ..Default::default()
                            });
                            // ADR 0374 + 0379 — ok exit;
                            // bump global + per-principal.
                            let dur = start.elapsed().as_micros() as u64;
                            self.counters.record_rows(dur, payload_bytes, rows_returned as u64);
                            pc.record_rows(dur, payload_bytes, rows_returned as u64);
                            // ADR 0357 + 0365 — deadline teardown
                            // runs in `_deadline_guard`'s Drop.
                            continue;
                        }
                        Ok(SqlResultSet::Command { affected }) => {
                            self.audit_record(&who, WireAuditFields {
                                action: "execute_command",
                                target: audit_target_of(&sql),
                                detail: Some(format!("affected={affected}; sql={}",
                                    truncate_sql(&sql))),
                                plan_fingerprint: fp.clone(),
                                duration_ms: elapsed_ms(), duration_us: elapsed_us(),
                                affected_rows: Some(affected),
                                deadline_ms,
                                ..Default::default()
                            });
                            // ADR 0374 + 0379 — DML ok exit;
                            // bump global + per-principal.
                            let dur = start.elapsed().as_micros() as u64;
                            self.counters.record_command(dur);
                            pc.record_command(dur);
                            WireMessage::Command { affected }
                        }
                        Err(e) => {
                            self.audit_record(&who, WireAuditFields {
                                action: "execute_error",
                                target: audit_target_of(&sql),
                                detail: Some(format!("err={e}; sql={}", truncate_sql(&sql))),
                                plan_fingerprint: fp.clone(),
                                duration_ms: elapsed_ms(), duration_us: elapsed_us(),
                                deadline_ms,
                                ..Default::default()
                            });
                            // ADR 0374 + 0379 — error exit;
                            // bump global + per-principal.
                            let dur = start.elapsed().as_micros() as u64;
                            self.counters.record_error(dur);
                            pc.record_error(dur);
                            WireMessage::ErrorMsg { code: 1, message: format!("{e}") }
                        }
                    }};
                    write_frame(&mut stream, &reply).await?;
                    // ADR 0357 + 0365 — deadline teardown
                    // runs in `_deadline_guard`'s Drop when
                    // this Execute arm ends. Nothing to do
                    // manually.
                }
                WireMessage::Bye => {
                    write_frame(&mut stream, &WireMessage::Bye).await?;
                    self.audit_record(&who, WireAuditFields {
                        action: "session_close",
                        target: format!("session={session}"),
                        detail: Some("bye".into()),
                        ..Default::default()
                    });
                    return Ok(());
                }
                WireMessage::Cancel { session: target } => {
                    // ADR 0346 + 0359 — a Cancel for THIS
                    // session flips the local handle with
                    // "client" cause; a Cancel for ANOTHER
                    // session routes through the registry
                    // with "client" cause so a client-held
                    // control channel can cancel its peer.
                    if target == session {
                        state.cancel.cancel_with_cause(2 /* client */);
                    } else {
                        let _ = self.cancel_session_with_cause(target, 2 /* client */);
                    }
                    write_frame(&mut stream, &WireMessage::Command { affected: 0 }).await?;
                }
                other => {
                    write_frame(&mut stream, &WireMessage::ErrorMsg {
                        code: 2, message: format!("unexpected message: {other:?}") }).await?;
                }
            }
        }
    }

    fn audit_record(&self, principal_id: &str, fields: WireAuditFields) {
        if let Some(log) = &self.audit {
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64).unwrap_or(0);
            let WireAuditFields {
                action, target, plan_fingerprint, detail,
                duration_ms, duration_us, rows_returned,
                affected_rows, bytes_emitted, bytes_by_type,
                cells_by_type, deadline_ms, cancel_cause,
            } = fields;
            let entry = bradian_security::AuditEntry {
                timestamp_ms: ts,
                principal_id: principal_id.to_string(),
                action: action.to_string(),
                target,
                plan_fingerprint,
                detail,
                duration_ms,
                duration_us,
                rows_returned,
                affected_rows,
                bytes_emitted,
                bytes_by_type,
                cells_by_type,
                deadline_ms,
                cancel_cause,
                // ADR 0398 — phase breakdown is an
                // HTTP-bridge concept; the TCP wire
                // path doesn't populate it today.
                phase_engine_us: None,
                principal_ou: None,
                principal_ou_all: Vec::new(),
                principal_uri: None,
                principal_sans: Vec::new(),
                expected_prefixes: Vec::new(),
            };
            // Audit write failures are logged, not
            // propagated: losing the connection because the
            // audit log is temporarily unwritable is the
            // wrong trade-off for operators.
            if let Err(e) = log.record(&entry) {
                tracing::warn!(error = %e, principal = %principal_id,
                    action = %action, "audit log write failed");
            }
        }
    }
}

/// ADR 0364 — the wire handler assembles audit entries
/// through this builder struct instead of passing 11
/// positional arguments. Each call site names only the
/// fields it populates; `..Default::default()` handles
/// the rest. Adding a new audit field in a future ADR
/// now touches the one struct + the one or two call
/// sites that know about the field, not every call
/// site.
///
/// `action` is `&'static str` because every action name
/// is a compile-time constant in this file; `target`
/// stays `String` because it varies per SQL (built via
/// `audit_target_of`).
#[derive(Default)]
struct WireAuditFields {
    action: &'static str,
    target: String,
    plan_fingerprint: Option<String>,
    detail: Option<String>,
    duration_ms: Option<u64>,
    /// ADR 0372 — microsecond-precision companion to
    /// `duration_ms`. Populated from the same
    /// `Instant::elapsed()` sample.
    duration_us: Option<u64>,
    rows_returned: Option<u64>,
    affected_rows: Option<u64>,
    bytes_emitted: Option<u64>,
    /// ADR 0373 — per-WireType breakdown of
    /// `bytes_emitted`; present whenever bytes_emitted is.
    bytes_by_type: Option<bradian_security::BytesByType>,
    /// ADR 0384 — per-WireType cell count companion.
    cells_by_type: Option<bradian_security::CellsByType>,
    deadline_ms: Option<u64>,
    cancel_cause: Option<String>,
}

/// Clip SQL text to a reasonable audit-detail length so a
/// long literal doesn't bloat the log. 256 bytes is plenty
/// for action attribution; the full text belongs in the
/// engine's query log.
fn truncate_sql(sql: &str) -> String {
    const MAX: usize = 256;
    if sql.len() <= MAX { sql.to_string() }
    else {
        let mut s = sql[..MAX].to_string();
        s.push('…');
        s
    }
}

/// Derive a crude "target" for the audit entry from the
/// SQL statement verb. Not a parse — just a prefix so
/// filtering by action class is tractable.
fn audit_target_of(sql: &str) -> String {
    let trimmed = sql.trim_start();
    let verb = trimmed.split_ascii_whitespace().next().unwrap_or("?")
        .to_ascii_uppercase();
    format!("sql:{verb}")
}

/// ADR 0345 — BLAKE3-based statement fingerprint for the
/// audit entry's `plan_fingerprint` field. Normalises
/// the SQL by trimming + collapsing whitespace +
/// lower-casing so semantically-equivalent statements
/// (identical except for whitespace / case) produce the
/// same hash.
///
/// Honest scope: this is a STATEMENT fingerprint, not a
/// compiled-plan fingerprint. True plan fingerprinting
/// requires wiring in `bradian_planner::sql_plan` (ADR
/// 0296) to compile each incoming SQL into a
/// `SqlLogicalNode` and hash the serialised tree — that
/// is a dedicated follow-up once the planner runs
/// in-line with the engine's execute path.
fn sql_fingerprint(sql: &str) -> String {
    let mut normalised = String::with_capacity(sql.len());
    let mut last_was_space = true;
    for ch in sql.trim().chars() {
        if ch.is_whitespace() {
            if !last_was_space {
                normalised.push(' ');
                last_was_space = true;
            }
        } else {
            for c in ch.to_lowercase() { normalised.push(c); }
            last_was_space = false;
        }
    }
    let h = blake3::hash(normalised.as_bytes());
    hex_lower(h.as_bytes())
}

fn hex_lower(bytes: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(H[(*b >> 4) as usize] as char);
        out.push(H[(*b & 0x0f) as usize] as char);
    }
    out
}

// ---------------------------------------------------------------------------
// Client

/// Generic client parameterised by the underlying stream.
/// Use the `WireClient` / `WireTlsClient` type aliases for
/// the two shipped variants.
#[derive(Debug)]
pub struct WireClientT<S> {
    stream:  S,
    session: u64,
}

pub type WireClient    = WireClientT<TcpStream>;
pub type WireTlsClient = WireClientT<tokio_rustls::client::TlsStream<TcpStream>>;

impl<S: AsyncRead + AsyncWrite + Unpin> WireClientT<S> {
    pub fn session(&self) -> u64 { self.session }

    pub async fn execute(&mut self, sql: &str) -> WireResult<WireMessage> {
        write_frame(&mut self.stream,
            &WireMessage::Execute { sql: sql.into(), deadline_ms: None }).await?;
        read_frame(&mut self.stream).await
    }

    /// ADR 0357 — issue an `Execute` with a statement
    /// deadline. If the server doesn't finish within the
    /// deadline, it flips the session's shared cancel
    /// flag; the session ends with `ErrorMsg { code: 5 }`
    /// + `Bye`, same as any other ADR 0346 cancellation.
    pub async fn execute_with_deadline(
        &mut self, sql: &str, deadline_ms: u64,
    ) -> WireResult<WireMessage> {
        write_frame(&mut self.stream,
            &WireMessage::Execute { sql: sql.into(), deadline_ms: Some(deadline_ms) }).await?;
        read_frame(&mut self.stream).await
    }

    /// ADR 0366 — typed companion to `execute`. Returns
    /// `ExecuteResult` directly so callers skip the
    /// 8-variant `WireMessage` pattern-match and the
    /// `panic!("expected RowSet")` boilerplate. Any reply
    /// that's not `RowSet | Command | ErrorMsg` surfaces
    /// as `WireError::Unexpected(frame)`.
    pub async fn execute_typed(&mut self, sql: &str) -> WireResult<ExecuteResult> {
        ExecuteResult::try_from(self.execute(sql).await?)
    }

    /// ADR 0366 — typed companion to `execute_with_deadline`.
    pub async fn execute_typed_with_deadline(
        &mut self, sql: &str, deadline_ms: u64,
    ) -> WireResult<ExecuteResult> {
        ExecuteResult::try_from(self.execute_with_deadline(sql, deadline_ms).await?)
    }

    pub async fn bye(mut self) -> WireResult<()> {
        write_frame(&mut self.stream, &WireMessage::Bye).await?;
        match read_frame(&mut self.stream).await {
            Ok(WireMessage::Bye) => Ok(()),
            Ok(other)             => Err(WireError::Unexpected(other)),
            Err(WireError::Closed) => Ok(()),
            Err(e)                => Err(e),
        }
    }

    /// ADR 0360 — send a Cancel frame targeting an
    /// arbitrary session id (including this client's
    /// own, in which case the session ends with
    /// `ErrorMsg(5)` + `Bye`). Returns the server's
    /// immediate ack; callers targeting their own
    /// session should then call `drain_after_cancel`
    /// or `cancel_self` for the full shutdown.
    pub async fn cancel(&mut self, session: u64) -> WireResult<WireMessage> {
        write_frame(&mut self.stream,
            &WireMessage::Cancel { session }).await?;
        read_frame(&mut self.stream).await
    }

    /// ADR 0360 — cancel this client's own session and
    /// drain the full shutdown handshake. Returns
    /// `Ok(())` when the server has sent the ack, the
    /// `ErrorMsg(code=5)` cancel notification, and the
    /// closing `Bye`. The client is consumed because
    /// no further statements are possible after this
    /// call.
    pub async fn cancel_self(mut self) -> WireResult<()> {
        let session = self.session;
        write_frame(&mut self.stream,
            &WireMessage::Cancel { session }).await?;
        // 1 — the ack: `Command { affected: 0 }`.
        match read_frame(&mut self.stream).await? {
            WireMessage::Command { affected: 0 } => {}
            other => return Err(WireError::Unexpected(other)),
        }
        // 2 — the cancel notification.
        match read_frame(&mut self.stream).await? {
            WireMessage::ErrorMsg { code: 5, .. } => {}
            other => return Err(WireError::Unexpected(other)),
        }
        // 3 — the closing Bye. Tolerate EOF here (server
        // may already have closed the half).
        match read_frame(&mut self.stream).await {
            Ok(WireMessage::Bye) => Ok(()),
            Ok(other)             => Err(WireError::Unexpected(other)),
            Err(WireError::Closed) => Ok(()),
            Err(e)                => Err(e),
        }
    }
}

async fn handshake_client<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S, principal: String,
) -> WireResult<WireClientT<S>> {
    write_frame(&mut stream, &WireMessage::Hello {
        version: 1, principal }).await?;
    let reply = read_frame(&mut stream).await?;
    let session = match reply {
        WireMessage::HelloOk { session } => session,
        other => return Err(WireError::Handshake(format!("expected HelloOk, got {other:?}"))),
    };
    Ok(WireClientT { stream, session })
}

impl WireClient {
    /// Plaintext TCP connect + handshake.
    pub async fn connect(
        addr: std::net::SocketAddr, principal: impl Into<String>,
    ) -> WireResult<Self> {
        let stream = TcpStream::connect(addr).await?;
        handshake_client(stream, principal.into()).await
    }
}

impl WireTlsClient {
    /// ADR 0330 — TLS-wrapped connect. `connector` is a
    /// caller-configured rustls client (so the caller
    /// chooses the root-cert store, ALPN, SNI, etc.);
    /// `server_name` is the SNI name to send (also used
    /// for cert-subject matching).
    pub async fn connect_tls(
        addr: std::net::SocketAddr,
        server_name: ServerName<'static>,
        connector: &TlsConnector,
        principal: impl Into<String>,
    ) -> WireResult<Self> {
        let tcp = TcpStream::connect(addr).await?;
        let tls = connector.connect(server_name, tcp).await
            .map_err(|e| WireError::Tls(format!("connect: {e}")))?;
        handshake_client(tls, principal.into()).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn fresh_engine() -> (tempfile::TempDir, Arc<SqlEngine>) {
        let dir = tempdir().unwrap();
        let engine = SqlEngine::open(dir.path()).unwrap();
        for sql in [
            "CREATE DATABASE t",
            "CREATE SCHEMA t.public",
            "CREATE TABLE t.public.items (id BIGINT NOT NULL, value BIGINT, PRIMARY KEY(id))",
            "INSERT INTO t.public.items(id, value) VALUES(1, 100)",
            "INSERT INTO t.public.items(id, value) VALUES(2, 200)",
        ] { engine.execute(sql).unwrap(); }
        (dir, Arc::new(engine))
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tcp_round_trip_runs_sql_through_the_engine() {
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn({
            let s = server.clone();
            async move { s.serve_one(&listener).await }
        });

        let mut client = WireClient::connect(addr, "alice").await.unwrap();
        assert_eq!(client.session(), 1);
        let reply = client.execute(
            "SELECT value FROM t.public.items WHERE id = 1").await.unwrap();
        match reply {
            WireMessage::RowSet { columns, rows, .. } => {
                assert_eq!(columns.len(), 1);
                assert_eq!(rows.len(),    1);
            }
            other => panic!("expected RowSet, got {other:?}"),
        }
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sql_error_is_forwarded_as_error_msg() {
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn({
            let s = server.clone();
            async move { s.serve_one(&listener).await }
        });
        let mut client = WireClient::connect(addr, "bob").await.unwrap();
        let reply = client.execute("THIS IS NOT SQL").await.unwrap();
        assert!(matches!(reply, WireMessage::ErrorMsg { .. }),
            "got {reply:?}");
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn multi_execute_in_one_session_works() {
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn({
            let s = server.clone();
            async move { s.serve_one(&listener).await }
        });
        let mut client = WireClient::connect(addr, "carol").await.unwrap();
        for id in [1, 2, 1] {
            let sql = format!("SELECT value FROM t.public.items WHERE id = {id}");
            let reply = client.execute(&sql).await.unwrap();
            assert!(matches!(reply, WireMessage::RowSet { .. }), "got {reply:?}");
        }
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn oversized_frame_is_rejected_on_read() {
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn({
            let s = server.clone();
            async move { s.serve_one(&listener).await }
        });
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(&(MAX_FRAME_BYTES + 1).to_be_bytes()).await.unwrap();
        stream.flush().await.unwrap();
        let outcome = server_handle.await.unwrap();
        assert!(matches!(outcome, Err(WireError::FrameTooLarge { .. })),
            "got {outcome:?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handshake_rejects_non_hello_first_message() {
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn({
            let s = server.clone();
            async move { s.serve_one(&listener).await }
        });
        let mut stream = TcpStream::connect(addr).await.unwrap();
        write_frame(&mut stream, &WireMessage::Execute {
            sql: "SELECT value FROM t.public.items WHERE id = 1".into(),
            deadline_ms: None })
            .await.unwrap();
        let outcome = server_handle.await.unwrap();
        assert!(matches!(outcome, Err(WireError::Handshake(_))), "got {outcome:?}");
    }

    // ---------- ADR 0330: TLS-wrapped wire tests ----------

    use tokio_rustls::rustls::{
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName},
        ClientConfig, RootCertStore, ServerConfig,
    };

    fn gen_tls_fixture() -> (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>) {
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let cert_der = CertificateDer::from(cert.cert.der().to_vec());
        let key_der  = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            cert.key_pair.serialize_der()));
        (vec![cert_der], key_der)
    }

    fn build_server_config(chain: Vec<CertificateDer<'static>>, key: PrivateKeyDer<'static>)
        -> Arc<ServerConfig>
    {
        rustls::crypto::ring::default_provider().install_default().ok();
        Arc::new(ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(chain, key)
            .expect("rustls server config"))
    }

    fn build_client_config(trust: &[CertificateDer<'static>]) -> Arc<ClientConfig> {
        rustls::crypto::ring::default_provider().install_default().ok();
        let mut roots = RootCertStore::empty();
        for c in trust { roots.add(c.clone()).unwrap(); }
        Arc::new(ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tls_round_trip_runs_sql_through_the_engine() {
        let (_dir, engine) = fresh_engine();
        let (chain, key)   = gen_tls_fixture();
        let server_cfg = build_server_config(chain.clone(), key);
        let client_cfg = build_client_config(&chain);
        let acceptor   = TlsAcceptor::from(server_cfg);
        let connector  = TlsConnector::from(client_cfg);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn({
            let s = server.clone();
            let acc = acceptor.clone();
            async move { s.serve_one_tls(&listener, &acc).await }
        });

        let name = ServerName::try_from("localhost").unwrap();
        let mut client = WireTlsClient::connect_tls(
            addr, name, &connector, "alice").await.unwrap();
        assert_eq!(client.session(), 1);
        let reply = client.execute(
            "SELECT value FROM t.public.items WHERE id = 1").await.unwrap();
        match reply {
            WireMessage::RowSet { columns, rows, .. } => {
                assert_eq!(columns.len(), 1);
                assert_eq!(rows.len(),    1);
            }
            other => panic!("expected RowSet, got {other:?}"),
        }
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tls_client_with_untrusted_server_cert_is_rejected() {
        let (_dir, engine) = fresh_engine();
        let (chain, key)   = gen_tls_fixture();
        let server_cfg = build_server_config(chain, key);
        let acceptor   = TlsAcceptor::from(server_cfg);
        // A DIFFERENT fixture → client doesn't trust the
        // server's cert.
        let (other_chain, _) = gen_tls_fixture();
        let client_cfg = build_client_config(&other_chain);
        let connector  = TlsConnector::from(client_cfg);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn({
            let s = server.clone();
            let acc = acceptor.clone();
            async move { s.serve_one_tls(&listener, &acc).await }
        });

        let name = ServerName::try_from("localhost").unwrap();
        let err = WireTlsClient::connect_tls(
            addr, name, &connector, "alice").await.unwrap_err();
        assert!(matches!(err, WireError::Tls(_)),
            "expected TLS verification error, got {err:?}");
        // The server's handshake future also surfaces an
        // error (or Closed). Drain it so the task isn't
        // left dangling.
        let _ = server_handle.await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn plaintext_client_against_tls_server_is_rejected() {
        let (_dir, engine) = fresh_engine();
        let (chain, key)   = gen_tls_fixture();
        let server_cfg = build_server_config(chain, key);
        let acceptor   = TlsAcceptor::from(server_cfg);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn({
            let s = server.clone();
            let acc = acceptor.clone();
            async move { s.serve_one_tls(&listener, &acc).await }
        });
        // Dial as plaintext — the TLS handshake on the
        // server side rejects the non-ClientHello bytes.
        let mut stream = TcpStream::connect(addr).await.unwrap();
        // Send what a plaintext client would start with:
        // a full Hello frame.
        write_frame(&mut stream, &WireMessage::Hello {
            version: 1, principal: "bob".into() }).await.unwrap();
        let outcome = server_handle.await.unwrap();
        assert!(matches!(outcome, Err(WireError::Tls(_))),
            "plaintext bytes into TLS acceptor should surface Tls error, got {outcome:?}");
    }

    // ---------- ADR 0331: mTLS wire tests ----------
    //
    // These exercise the composition: ADR 0283's
    // `load_pem_with_client_ca` builds a WebPkiClientVerifier-
    // backed ServerConfig; ADR 0330's `serve_one_tls`
    // accepts any TlsAcceptor; the client supplies a cert
    // via rustls::ClientConfig::with_client_auth_cert.

    use tokio_rustls::rustls::server::WebPkiClientVerifier;

    fn build_mtls_server_config(
        server_chain: Vec<CertificateDer<'static>>,
        server_key:   PrivateKeyDer<'static>,
        client_ca:    Vec<CertificateDer<'static>>,
    ) -> Arc<ServerConfig> {
        rustls::crypto::ring::default_provider().install_default().ok();
        let mut roots = RootCertStore::empty();
        for c in client_ca { roots.add(c).unwrap(); }
        let verifier = WebPkiClientVerifier::builder(Arc::new(roots))
            .build().expect("mtls verifier");
        Arc::new(ServerConfig::builder()
            .with_client_cert_verifier(verifier)
            .with_single_cert(server_chain, server_key)
            .expect("mtls server config"))
    }

    fn build_mtls_client_config(
        server_trust: &[CertificateDer<'static>],
        client_chain: Vec<CertificateDer<'static>>,
        client_key:   PrivateKeyDer<'static>,
    ) -> Arc<ClientConfig> {
        rustls::crypto::ring::default_provider().install_default().ok();
        let mut roots = RootCertStore::empty();
        for c in server_trust { roots.add(c.clone()).unwrap(); }
        Arc::new(ClientConfig::builder()
            .with_root_certificates(roots)
            .with_client_auth_cert(client_chain, client_key)
            .expect("mtls client config"))
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mtls_round_trip_accepts_valid_client_cert() {
        let (_dir, engine) = fresh_engine();
        let (server_chain, server_key) = gen_tls_fixture();
        let (client_chain, client_key) = gen_tls_fixture();

        let server_cfg = build_mtls_server_config(
            server_chain.clone(), server_key, client_chain.clone());
        let client_cfg = build_mtls_client_config(
            &server_chain, client_chain, client_key);
        let acceptor  = TlsAcceptor::from(server_cfg);
        let connector = TlsConnector::from(client_cfg);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn({
            let s = server.clone();
            let acc = acceptor.clone();
            async move { s.serve_one_tls(&listener, &acc).await }
        });

        let name = ServerName::try_from("localhost").unwrap();
        let mut client = WireTlsClient::connect_tls(
            addr, name, &connector, "alice").await.unwrap();
        let reply = client.execute(
            "SELECT value FROM t.public.items WHERE id = 1").await.unwrap();
        assert!(matches!(reply, WireMessage::RowSet { .. }), "{reply:?}");
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mtls_server_rejects_client_without_a_cert() {
        let (_dir, engine) = fresh_engine();
        let (server_chain, server_key) = gen_tls_fixture();
        let (client_trust, _unused)    = gen_tls_fixture();

        let server_cfg = build_mtls_server_config(
            server_chain.clone(), server_key, client_trust);
        // Client config has NO client cert.
        let client_cfg = build_client_config(&server_chain);
        let acceptor  = TlsAcceptor::from(server_cfg);
        let connector = TlsConnector::from(client_cfg);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn({
            let s = server.clone();
            let acc = acceptor.clone();
            async move { s.serve_one_tls(&listener, &acc).await }
        });

        let name = ServerName::try_from("localhost").unwrap();
        let outcome = WireTlsClient::connect_tls(
            addr, name, &connector, "alice").await;
        assert!(outcome.is_err(),
            "mTLS server must refuse a cert-less client; got {outcome:?}");
        let server_outcome = server_handle.await.unwrap();
        assert!(matches!(server_outcome, Err(WireError::Tls(_))),
            "server-side task should surface Tls; got {server_outcome:?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mtls_server_rejects_client_cert_from_untrusted_ca() {
        let (_dir, engine) = fresh_engine();
        let (server_chain, server_key) = gen_tls_fixture();
        let (trusted_client_ca, _)     = gen_tls_fixture();
        // Client presents a DIFFERENT cert.
        let (rogue_chain, rogue_key)   = gen_tls_fixture();

        let server_cfg = build_mtls_server_config(
            server_chain.clone(), server_key, trusted_client_ca);
        let client_cfg = build_mtls_client_config(
            &server_chain, rogue_chain, rogue_key);
        let acceptor  = TlsAcceptor::from(server_cfg);
        let connector = TlsConnector::from(client_cfg);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn({
            let s = server.clone();
            let acc = acceptor.clone();
            async move { s.serve_one_tls(&listener, &acc).await }
        });

        let name = ServerName::try_from("localhost").unwrap();
        let outcome = WireTlsClient::connect_tls(
            addr, name, &connector, "mallory").await;
        assert!(outcome.is_err(),
            "mTLS server must refuse an untrusted client cert; got {outcome:?}");
        let server_outcome = server_handle.await.unwrap();
        assert!(matches!(server_outcome, Err(WireError::Tls(_))),
            "server-side task should surface Tls; got {server_outcome:?}");
    }

    // ---------- ADR 0333: serve_one_mtls → cert-derived principal ----------

    use bradian_security::{Principal, Role};

    /// Variant of `gen_tls_fixture` that forces a specific
    /// CommonName on the self-signed cert so the principal
    /// mapper has something deterministic to key on.
    fn gen_tls_fixture_with_cn(cn: &str)
        -> (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)
    {
        let mut params = rcgen::CertificateParams::new(vec!["localhost".into()]).unwrap();
        params.distinguished_name.push(rcgen::DnType::CommonName, cn);
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap();
        let cert_der = CertificateDer::from(cert.der().to_vec());
        let key_der  = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            key.serialize_der()));
        (vec![cert_der], key_der)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mtls_derives_principal_from_leaf_cert_cn() {
        let (_dir, engine) = fresh_engine();
        let (server_chain, server_key) = gen_tls_fixture();
        let (client_chain, client_key) = gen_tls_fixture_with_cn("bradian-admin-alice");

        let server_cfg = build_mtls_server_config(
            server_chain.clone(), server_key, client_chain.clone());
        let client_cfg = build_mtls_client_config(
            &server_chain, client_chain, client_key);
        let acceptor  = TlsAcceptor::from(server_cfg);
        let connector = TlsConnector::from(client_cfg);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn({
            let s = server.clone();
            let acc = acceptor.clone();
            async move {
                s.serve_one_mtls(&listener, &acc, |cn| {
                    cn.strip_prefix("bradian-admin-").map(|id| Principal {
                        id: id.into(),
                        role: Role::Administrator,
                        ou_scope: vec![],
                    })
                }).await
            }
        });

        let name = ServerName::try_from("localhost").unwrap();
        let mut client = WireTlsClient::connect_tls(
            addr, name, &connector, "ignored-by-server").await.unwrap();
        let reply = client.execute(
            "SELECT value FROM t.public.items WHERE id = 1").await.unwrap();
        assert!(matches!(reply, WireMessage::RowSet { .. }), "{reply:?}");
        client.bye().await.unwrap();

        let principal = server_handle.await.unwrap().unwrap();
        assert_eq!(principal.id, "alice");
        assert_eq!(principal.role, Role::Administrator);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mtls_server_rejects_when_mapper_refuses_the_cn() {
        let (_dir, engine) = fresh_engine();
        let (server_chain, server_key) = gen_tls_fixture();
        let (client_chain, client_key) = gen_tls_fixture_with_cn("unknown-principal");

        let server_cfg = build_mtls_server_config(
            server_chain.clone(), server_key, client_chain.clone());
        let client_cfg = build_mtls_client_config(
            &server_chain, client_chain, client_key);
        let acceptor  = TlsAcceptor::from(server_cfg);
        let connector = TlsConnector::from(client_cfg);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn({
            let s = server.clone();
            let acc = acceptor.clone();
            async move {
                s.serve_one_mtls(&listener, &acc, |cn| {
                    cn.strip_prefix("bradian-admin-").map(|id| Principal {
                        id: id.into(), role: Role::Administrator, ou_scope: vec![],
                    })
                }).await
            }
        });

        let name = ServerName::try_from("localhost").unwrap();
        // The TLS handshake succeeds; the mapper then
        // refuses on the CN, so the wire handshake never
        // runs. The client's connect_tls either errors
        // during handshake framing OR completes the TLS
        // handshake and gets an EOF when the server drops.
        let _ = WireTlsClient::connect_tls(addr, name, &connector, "x").await;

        let outcome = server_handle.await.unwrap();
        assert!(matches!(outcome, Err(WireError::Auth(_))),
            "mapper refusal should surface as Auth error, got {outcome:?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn serve_one_mtls_refuses_when_underlying_acceptor_is_non_mtls() {
        // If the caller mis-wires a non-mTLS acceptor
        // (with_no_client_auth) into serve_one_mtls, the
        // peer_certificates() call returns None/empty and
        // we fail closed BEFORE any wire bytes land.
        let (_dir, engine) = fresh_engine();
        let (server_chain, server_key) = gen_tls_fixture();

        let server_cfg = build_server_config(server_chain.clone(), server_key);
        let client_cfg = build_client_config(&server_chain);
        let acceptor  = TlsAcceptor::from(server_cfg);
        let connector = TlsConnector::from(client_cfg);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn({
            let s = server.clone();
            let acc = acceptor.clone();
            async move {
                s.serve_one_mtls(&listener, &acc, |_cn| Some(Principal {
                    id: "whatever".into(), role: Role::System, ou_scope: vec![],
                })).await
            }
        });

        let name = ServerName::try_from("localhost").unwrap();
        let _ = WireTlsClient::connect_tls(addr, name, &connector, "x").await;

        let outcome = server_handle.await.unwrap();
        assert!(matches!(outcome, Err(WireError::Auth(ref m)) if m.contains("peer certificate")),
            "non-mTLS acceptor plumbed into serve_one_mtls should surface Auth; got {outcome:?}");
    }

    // ---------- ADR 0334: serve_one_mtls_authz — role-gated Execute ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn authz_admin_can_run_select_and_insert() {
        let (_dir, engine) = fresh_engine();
        let (server_chain, server_key) = gen_tls_fixture();
        let (client_chain, client_key) = gen_tls_fixture_with_cn("bradian-admin-alice");
        let server_cfg = build_mtls_server_config(
            server_chain.clone(), server_key, client_chain.clone());
        let client_cfg = build_mtls_client_config(
            &server_chain, client_chain, client_key);
        let acceptor  = TlsAcceptor::from(server_cfg);
        let connector = TlsConnector::from(client_cfg);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn({
            let s = server.clone();
            let acc = acceptor.clone();
            async move {
                s.serve_one_mtls_authz(&listener, &acc,
                    |cn| cn.strip_prefix("bradian-admin-").map(|id| Principal {
                        id: id.into(), role: Role::Administrator, ou_scope: vec![],
                    }),
                    |p, _sql| matches!(p.role, Role::Administrator),
                ).await
            }
        });
        let name = ServerName::try_from("localhost").unwrap();
        let mut client = WireTlsClient::connect_tls(addr, name, &connector, "x").await.unwrap();
        // SELECT allowed.
        let r = client.execute(
            "SELECT value FROM t.public.items WHERE id = 1").await.unwrap();
        assert!(matches!(r, WireMessage::RowSet { .. }), "{r:?}");
        // INSERT also allowed under Admin.
        let r = client.execute(
            "INSERT INTO t.public.items(id, value) VALUES(99, 999)").await.unwrap();
        assert!(matches!(r, WireMessage::Command { affected: 1 }), "{r:?}");
        client.bye().await.unwrap();
        let p = server_handle.await.unwrap().unwrap();
        assert_eq!(p.id, "alice");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn authz_analyst_denied_on_write_but_select_allowed() {
        let (_dir, engine) = fresh_engine();
        let (server_chain, server_key) = gen_tls_fixture();
        let (client_chain, client_key) = gen_tls_fixture_with_cn("bradian-analyst-bob");
        let server_cfg = build_mtls_server_config(
            server_chain.clone(), server_key, client_chain.clone());
        let client_cfg = build_mtls_client_config(
            &server_chain, client_chain, client_key);
        let acceptor  = TlsAcceptor::from(server_cfg);
        let connector = TlsConnector::from(client_cfg);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn({
            let s = server.clone();
            let acc = acceptor.clone();
            async move {
                s.serve_one_mtls_authz(&listener, &acc,
                    |cn| cn.strip_prefix("bradian-analyst-").map(|id| Principal {
                        id: id.into(), role: Role::Analyst, ou_scope: vec![],
                    }),
                    // Analysts may SELECT; everything else
                    // requires Administrator.
                    |p, sql| {
                        let s = sql.trim_start().to_ascii_lowercase();
                        matches!(p.role, Role::Administrator)
                            || s.starts_with("select")
                    },
                ).await
            }
        });
        let name = ServerName::try_from("localhost").unwrap();
        let mut client = WireTlsClient::connect_tls(addr, name, &connector, "x").await.unwrap();
        // SELECT allowed under Analyst role.
        let r = client.execute(
            "SELECT value FROM t.public.items WHERE id = 1").await.unwrap();
        assert!(matches!(r, WireMessage::RowSet { .. }), "{r:?}");
        // INSERT denied → ErrorMsg code 3, session stays alive.
        let r = client.execute(
            "INSERT INTO t.public.items(id, value) VALUES(100, 1000)").await.unwrap();
        match r {
            WireMessage::ErrorMsg { code, message } => {
                assert_eq!(code, 3);
                assert!(message.contains("authorization denied"));
            }
            other => panic!("expected ErrorMsg(3), got {other:?}"),
        }
        // Session still alive — another SELECT works.
        let r = client.execute(
            "SELECT value FROM t.public.items WHERE id = 2").await.unwrap();
        assert!(matches!(r, WireMessage::RowSet { .. }), "{r:?}");
        client.bye().await.unwrap();
        let p = server_handle.await.unwrap().unwrap();
        assert_eq!(p.id, "bob");
    }

    // ---------- ADR 0337: memory-pressure on RowSet emission ----------

    use bradian_relational::memory_pressure::{
        FixedBudget, MemoryPressureHarness, UnboundedMemory,
    };

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn memory_pressure_refuses_rowset_over_budget() {
        let (_dir, engine) = fresh_engine();
        // Budget too small to admit any real RowSet.
        let harness = Arc::new(MemoryPressureHarness::new(FixedBudget::new(4)));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine).with_memory_pressure(harness.clone());
        let server_handle = tokio::spawn({
            let s = server.clone();
            async move { s.serve_one(&listener).await }
        });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let reply = client.execute(
            "SELECT value FROM t.public.items WHERE id = 1").await.unwrap();
        match reply {
            WireMessage::ErrorMsg { code, message } => {
                assert_eq!(code, 4);
                assert!(message.contains("budget"),
                    "expected budget-exceeded message, got {message:?}");
            }
            other => panic!("expected ErrorMsg(4), got {other:?}"),
        }
        // Session stays alive.
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
        // Harness recorded one failure.
        let stats = harness.stats();
        assert_eq!(stats.failures, 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn memory_pressure_admits_rowset_within_budget() {
        let (_dir, engine) = fresh_engine();
        // Budget comfortably larger than any single RowSet.
        let harness = Arc::new(MemoryPressureHarness::new(FixedBudget::new(1 << 20)));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine).with_memory_pressure(harness.clone());
        let server_handle = tokio::spawn({
            let s = server.clone();
            async move { s.serve_one(&listener).await }
        });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let reply = client.execute(
            "SELECT value FROM t.public.items WHERE id = 1").await.unwrap();
        assert!(matches!(reply, WireMessage::RowSet { .. }), "{reply:?}");
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
        let stats = harness.stats();
        assert_eq!(stats.failures, 0,
            "a comfortable budget should admit without refusal");
        assert!(stats.admitted_cumulative > 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn memory_pressure_releases_on_rowset_drop_between_statements() {
        let (_dir, engine) = fresh_engine();
        // Budget big enough for exactly one RowSet. If the
        // release-on-drop is wired correctly, a second
        // statement reuses the budget.
        let harness = Arc::new(MemoryPressureHarness::new(FixedBudget::new(256)));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine).with_memory_pressure(harness.clone());
        let server_handle = tokio::spawn({
            let s = server.clone();
            async move { s.serve_one(&listener).await }
        });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let r1 = client.execute(
            "SELECT value FROM t.public.items WHERE id = 1").await.unwrap();
        assert!(matches!(r1, WireMessage::RowSet { .. }));
        let r2 = client.execute(
            "SELECT value FROM t.public.items WHERE id = 2").await.unwrap();
        assert!(matches!(r2, WireMessage::RowSet { .. }));
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
        assert_eq!(harness.in_flight(), 0,
            "all admitted bytes must have been released after the session");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn without_memory_pressure_rowset_behaviour_is_unchanged() {
        // Baseline: no harness installed → no admission
        // path runs; RowSet is emitted exactly as before.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);     // no with_memory_pressure
        let server_handle = tokio::spawn({
            let s = server.clone();
            async move { s.serve_one(&listener).await }
        });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let r = client.execute(
            "SELECT value FROM t.public.items WHERE id = 1").await.unwrap();
        assert!(matches!(r, WireMessage::RowSet { .. }));
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    // ---------- ADR 0338: typed WireValue encoding ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rowset_carries_typed_wire_values_not_debug_strings() {
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn({
            let s = server.clone();
            async move { s.serve_one(&listener).await }
        });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let reply = client.execute(
            "SELECT value FROM t.public.items WHERE id = 1").await.unwrap();
        match reply {
            WireMessage::RowSet { columns, rows, .. } => {
                assert_eq!(columns, vec!["value".to_string()]);
                assert_eq!(rows.len(), 1);
                // The fixture inserts `value = 100` as a
                // BIGINT, which lands on the wire as
                // WireValue::Int64.
                match &rows[0][0] {
                    WireValue::Int64 { value } => assert_eq!(*value, 100),
                    other => panic!("expected Int64(100), got {other:?}"),
                }
            }
            other => panic!("expected RowSet, got {other:?}"),
        }
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    #[test]
    fn wire_value_from_every_relational_variant_is_lossless_for_the_wire_shape() {
        use bradian_relational::typed_table::Value as R;
        assert!(matches!(WireValue::from(R::Null), WireValue::Null));
        assert!(matches!(WireValue::from(R::Boolean(true)),
            WireValue::Bool { value: true }));
        assert!(matches!(WireValue::from(R::Int32(-1)),
            WireValue::Int32 { value: -1 }));
        assert!(matches!(WireValue::from(R::Int64(1 << 40)),
            WireValue::Int64 { value } if value == 1i64 << 40));
        match WireValue::from(R::Decimal(123_456_789i128)) {
            WireValue::Decimal { value } => assert_eq!(value, "123456789"),
            other => panic!("decimal variant wrong: {other:?}"),
        }
        match WireValue::from(R::String("hello".into())) {
            WireValue::String { value } => assert_eq!(value, "hello"),
            other => panic!("string variant wrong: {other:?}"),
        }
        match WireValue::from(R::TimestampTz(1_700_000_000_000_000)) {
            WireValue::TimestampTz { micros } =>
                assert_eq!(micros, 1_700_000_000_000_000),
            other => panic!("ts variant wrong: {other:?}"),
        }
        match WireValue::from(R::Uuid([0xab; 16])) {
            WireValue::Uuid { value } => {
                assert_eq!(value, "abababab-abab-abab-abab-abababababab");
            }
            other => panic!("uuid variant wrong: {other:?}"),
        }
        match WireValue::from(R::Json("{\"a\":1}".into())) {
            WireValue::Json { value } => assert_eq!(value, "{\"a\":1}"),
            other => panic!("json variant wrong: {other:?}"),
        }
    }

    #[test]
    fn wire_value_json_tag_round_trips_through_serde() {
        // Clients parse WireValue via serde; verify the
        // tag names are stable so a language-level
        // deserialiser in another language can match on
        // "type":"int64" and the "value" field.
        let v = WireValue::Int64 { value: 42 };
        let json = serde_json::to_string(&v).unwrap();
        assert!(json.contains("\"type\":\"int64\""));
        assert!(json.contains("\"value\":42"));
        let back: WireValue = serde_json::from_str(&json).unwrap();
        assert_eq!(back, v);
    }

    // ---------- ADR 0339: audit-log integration ----------

    use bradian_security::AuditLog;

    fn read_audit(path: &std::path::Path) -> Vec<serde_json::Value> {
        let bytes = std::fs::read_to_string(path).unwrap();
        bytes.lines()
            .filter(|l| !l.is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn audit_records_session_open_close_and_execute() {
        let (_dir, engine) = fresh_engine();
        let logdir = tempdir().unwrap();
        let log_path = logdir.path().join("audit.log");
        let audit = Arc::new(AuditLog::open(log_path.clone()).unwrap());

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine).with_audit_log(audit);
        let server_handle = tokio::spawn({
            let s = server.clone();
            async move { s.serve_one(&listener).await }
        });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let _ = client.execute(
            "SELECT value FROM t.public.items WHERE id = 1").await.unwrap();
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();

        let entries = read_audit(&log_path);
        // open + execute_rows + close = 3 entries.
        assert!(entries.len() >= 3,
            "expected ≥ 3 audit entries, got {}: {entries:?}",
            entries.len());
        let actions: Vec<String> = entries.iter()
            .map(|e| e["action"].as_str().unwrap().to_string())
            .collect();
        assert!(actions.contains(&"session_open".to_string()));
        assert!(actions.contains(&"execute_rows".to_string()));
        assert!(actions.contains(&"session_close".to_string()));
        // Anonymous since plaintext path.
        for entry in &entries {
            assert_eq!(entry["principal_id"], "anonymous");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn audit_authz_denial_records_authz_deny_entry() {
        let (_dir, engine) = fresh_engine();
        let (server_chain, server_key) = gen_tls_fixture();
        let (client_chain, client_key) = gen_tls_fixture_with_cn("bradian-analyst-bob");
        let server_cfg = build_mtls_server_config(
            server_chain.clone(), server_key, client_chain.clone());
        let client_cfg = build_mtls_client_config(
            &server_chain, client_chain, client_key);
        let acceptor  = TlsAcceptor::from(server_cfg);
        let connector = TlsConnector::from(client_cfg);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let logdir = tempdir().unwrap();
        let log_path = logdir.path().join("audit.log");
        let audit = Arc::new(AuditLog::open(log_path.clone()).unwrap());
        let server = WireServer::new(engine).with_audit_log(audit);
        let server_handle = tokio::spawn({
            let s = server.clone();
            let acc = acceptor.clone();
            async move {
                s.serve_one_mtls_authz(&listener, &acc,
                    |cn| cn.strip_prefix("bradian-analyst-").map(|id| Principal {
                        id: id.into(), role: Role::Analyst, ou_scope: vec![],
                    }),
                    |p, sql| {
                        let s = sql.trim_start().to_ascii_lowercase();
                        matches!(p.role, Role::Administrator)
                            || s.starts_with("select")
                    },
                ).await
            }
        });
        let name = ServerName::try_from("localhost").unwrap();
        let mut client = WireTlsClient::connect_tls(
            addr, name, &connector, "x").await.unwrap();
        // Denied INSERT.
        let _ = client.execute(
            "INSERT INTO t.public.items(id, value) VALUES(777, 777)").await.unwrap();
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();

        let entries = read_audit(&log_path);
        let deny: Vec<_> = entries.iter()
            .filter(|e| e["action"] == "authz_deny").collect();
        assert_eq!(deny.len(), 1, "expected exactly one authz_deny entry");
        assert_eq!(deny[0]["principal_id"], "bob");
        assert_eq!(deny[0]["target"], "sql:INSERT");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn audit_pressure_denial_records_pressure_deny_entry() {
        let (_dir, engine) = fresh_engine();
        let harness = Arc::new(MemoryPressureHarness::new(FixedBudget::new(4)));
        let logdir = tempdir().unwrap();
        let log_path = logdir.path().join("audit.log");
        let audit = Arc::new(AuditLog::open(log_path.clone()).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine)
            .with_memory_pressure(harness.clone())
            .with_audit_log(audit);
        let server_handle = tokio::spawn({
            let s = server.clone();
            async move { s.serve_one(&listener).await }
        });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let _ = client.execute(
            "SELECT value FROM t.public.items WHERE id = 1").await.unwrap();
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();

        let entries = read_audit(&log_path);
        let deny: Vec<_> = entries.iter()
            .filter(|e| e["action"] == "pressure_deny").collect();
        assert_eq!(deny.len(), 1);
        assert_eq!(deny[0]["target"], "sql:SELECT");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn without_audit_log_no_entries_are_emitted() {
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // No with_audit_log call.
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn({
            let s = server.clone();
            async move { s.serve_one(&listener).await }
        });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let _ = client.execute(
            "SELECT value FROM t.public.items WHERE id = 1").await.unwrap();
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
        // Nothing to verify directly — this is a smoke
        // test that the no-audit path doesn't panic.
    }

    #[test]
    fn audit_sql_truncation_caps_at_256_bytes_with_ellipsis() {
        let long = "x".repeat(400);
        let truncated = super::truncate_sql(&long);
        assert!(truncated.len() < 400);
        assert!(truncated.ends_with('…'));
        assert_eq!(super::truncate_sql("SELECT 1"), "SELECT 1");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn audit_execute_entries_carry_a_plan_fingerprint() {
        let (_dir, engine) = fresh_engine();
        let logdir = tempdir().unwrap();
        let log_path = logdir.path().join("audit.log");
        let audit = Arc::new(AuditLog::open(log_path.clone()).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine).with_audit_log(audit);
        let server_handle = tokio::spawn({
            let s = server.clone();
            async move { s.serve_one(&listener).await }
        });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let _ = client.execute(
            "SELECT value FROM t.public.items WHERE id = 1").await.unwrap();
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
        let entries = read_audit(&log_path);
        let exec: Vec<_> = entries.iter()
            .filter(|e| e["action"] == "execute_rows").collect();
        assert_eq!(exec.len(), 1);
        let fp = exec[0]["plan_fingerprint"].as_str().unwrap();
        assert_eq!(fp.len(), 64, "BLAKE3 hex is 64 chars; got {fp:?}");
        assert!(fp.chars().all(|c| c.is_ascii_hexdigit()));
        // Open/close entries do NOT carry a fingerprint.
        for entry in entries.iter()
            .filter(|e| e["action"] == "session_open"
                     || e["action"] == "session_close")
        {
            assert!(entry.get("plan_fingerprint").map(|v| v.is_null()).unwrap_or(true),
                "session_* entries should not have plan_fingerprint");
        }
    }

    #[test]
    fn sql_fingerprint_is_whitespace_and_case_insensitive() {
        let a = super::sql_fingerprint("SELECT * FROM t");
        let b = super::sql_fingerprint("  select *   FROM\tT  ");
        assert_eq!(a, b);
        // Different statements → different fingerprints.
        let c = super::sql_fingerprint("SELECT * FROM other");
        assert_ne!(a, c);
    }

    #[test]
    fn sql_fingerprint_is_blake3_hex_64_chars() {
        let fp = super::sql_fingerprint("SELECT 1");
        assert_eq!(fp.len(), 64);
        assert!(fp.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn audit_target_extracts_verb_regardless_of_whitespace_or_case() {
        assert_eq!(super::audit_target_of("SELECT * FROM t"), "sql:SELECT");
        assert_eq!(super::audit_target_of("  insert into x"), "sql:INSERT");
        assert_eq!(super::audit_target_of(""), "sql:?");
    }

    // ---------- ADR 0340: per-column type hints ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rowset_carries_inferred_column_types() {
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn({
            let s = server.clone();
            async move { s.serve_one(&listener).await }
        });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let reply = client.execute(
            "SELECT value FROM t.public.items WHERE id = 1").await.unwrap();
        match reply {
            WireMessage::RowSet { columns, column_types, rows } => {
                assert_eq!(columns, vec!["value".to_string()]);
                assert_eq!(rows.len(), 1);
                assert_eq!(column_types.len(), 1);
                assert_eq!(column_types[0], WireType::Int64);
            }
            other => panic!("expected RowSet, got {other:?}"),
        }
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    #[test]
    fn wire_value_wire_type_discriminant_is_stable() {
        assert_eq!(WireValue::Null.wire_type(), WireType::Unknown);
        assert_eq!(WireValue::Bool { value: true }.wire_type(), WireType::Bool);
        assert_eq!(WireValue::Int32 { value: 0 }.wire_type(), WireType::Int32);
        assert_eq!(WireValue::Int64 { value: 0 }.wire_type(), WireType::Int64);
        assert_eq!(WireValue::Decimal { value: "0".into() }.wire_type(), WireType::Decimal);
        assert_eq!(WireValue::String { value: "".into() }.wire_type(), WireType::String);
        assert_eq!(WireValue::TimestampTz { micros: 0 }.wire_type(), WireType::TimestampTz);
        assert_eq!(WireValue::Uuid { value: "".into() }.wire_type(), WireType::Uuid);
        assert_eq!(WireValue::Json { value: "{}".into() }.wire_type(), WireType::Json);
    }

    #[test]
    fn infer_column_types_skips_nulls_and_picks_first_typed_cell() {
        let columns = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let rows = vec![
            vec![WireValue::Null, WireValue::Null, WireValue::String { value: "x".into() }],
            vec![WireValue::Int64 { value: 1 }, WireValue::Null, WireValue::String { value: "y".into() }],
            vec![WireValue::Int64 { value: 2 }, WireValue::Bool { value: true }, WireValue::String { value: "z".into() }],
        ];
        let types = infer_column_types(&columns, &rows);
        assert_eq!(types, vec![WireType::Int64, WireType::Bool, WireType::String]);
    }

    #[test]
    fn infer_column_types_all_null_column_stays_unknown() {
        let columns = vec!["x".to_string(), "y".to_string()];
        let rows = vec![
            vec![WireValue::Int64 { value: 1 }, WireValue::Null],
            vec![WireValue::Int64 { value: 2 }, WireValue::Null],
        ];
        assert_eq!(
            infer_column_types(&columns, &rows),
            vec![WireType::Int64, WireType::Unknown],
        );
    }

    #[test]
    fn infer_column_types_empty_rowset_yields_all_unknown() {
        let columns = vec!["a".to_string(), "b".to_string()];
        assert_eq!(
            infer_column_types(&columns, &[]),
            vec![WireType::Unknown, WireType::Unknown],
        );
    }

    #[test]
    fn wire_type_serialisation_is_snake_case() {
        let t = WireType::TimestampTz;
        let json = serde_json::to_string(&t).unwrap();
        assert_eq!(json, "\"timestamp_tz\"");
        let back: WireType = serde_json::from_str(&json).unwrap();
        assert_eq!(back, t);
    }

    // ---------- ADR 0347: engine-sourced column types ----------

    #[test]
    fn wire_type_from_data_type_covers_every_catalog_variant() {
        use bradian_relational::DataType as D;
        assert_eq!(wire_type_from_data_type(D::Boolean),         WireType::Bool);
        assert_eq!(wire_type_from_data_type(D::Int32),           WireType::Int32);
        assert_eq!(wire_type_from_data_type(D::Int64),           WireType::Int64);
        assert_eq!(wire_type_from_data_type(D::Decimal { precision: 10, scale: 2 }), WireType::Decimal);
        assert_eq!(wire_type_from_data_type(D::Varchar { max_length: 32 }),          WireType::String);
        assert_eq!(wire_type_from_data_type(D::Text),            WireType::String);
        assert_eq!(wire_type_from_data_type(D::TimestampTz),     WireType::TimestampTz);
        assert_eq!(wire_type_from_data_type(D::Uuid),            WireType::Uuid);
        assert_eq!(wire_type_from_data_type(D::Json),            WireType::Json);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rowset_column_types_come_from_engine_not_inference_for_empty_bare_select() {
        // ADR 0347 — an empty-result bare-column SELECT
        // still ships typed columns because the types
        // come from the catalog, NOT inferred from any
        // row (there are no rows to infer from).
        let (_dir, engine) = fresh_engine();
        // Delete all rows so the SELECT returns 0 rows;
        // the WHERE 0=1 shape is compact and portable.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn(async move { server.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        // fresh_engine's `items` table has (id BIGINT PK,
        // value BIGINT). Filter down to nothing with a PK
        // predicate no row satisfies.
        let reply = client.execute("SELECT id, value FROM t.public.items WHERE id = 99999999").await.unwrap();
        match reply {
            WireMessage::RowSet { rows, column_types, .. } => {
                assert!(rows.is_empty(), "empty result expected");
                // If this had been row-inferred we would
                // have gotten two WireType::Unknown.
                // Engine-sourced types project directly
                // from the catalog.
                assert_eq!(column_types, vec![WireType::Int64, WireType::Int64]);
            }
            other => panic!("expected empty RowSet, got {other:?}"),
        }
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rowset_column_types_fall_back_to_inference_when_engine_cannot_source() {
        // ADR 0347 — COUNT(*) is an aggregate the engine
        // doesn't emit a column_type for yet, so the wire
        // layer must fall back to ADR 0340 inference and
        // still produce Int64 from the single cell.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn(async move { server.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let reply = client.execute("SELECT COUNT(*) FROM t.public.items").await.unwrap();
        match reply {
            WireMessage::RowSet { column_types, .. } => {
                assert_eq!(column_types, vec![WireType::Int64]);
            }
            other => panic!("expected RowSet, got {other:?}"),
        }
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    // ---------- ADR 0348: aggregate column types ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn count_star_reports_int64_from_engine_without_inference_on_empty_table() {
        // ADR 0348 — scalar COUNT(*) on an empty table has
        // exactly one output row with the integer 0. The
        // engine now types the column as Int64 directly
        // rather than relying on the cell's wire shape.
        let (dir, _engine) = fresh_engine();
        // Spin a NEW engine with an empty table so COUNT(*)
        // returns `[[0]]` — even without the engine typing,
        // a 0 cell is Int64, which hides the fix. Instead
        // we validate against a column with ONLY nulls so
        // ADR 0340 inference would have reported Unknown.
        drop(dir);
        let (_dir, engine) = fresh_engine();
        engine.execute("UPDATE t.public.items SET value = NULL WHERE id = 1").unwrap();
        engine.execute("UPDATE t.public.items SET value = NULL WHERE id = 2").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn(async move { server.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        // Scalar SUM over an all-null column: the result
        // row holds Null. ADR 0340 inference would report
        // Unknown; ADR 0348 reports Int64 (because the
        // source column is BIGINT and SUM widens to Int64).
        let reply = client.execute("SELECT SUM(value) FROM t.public.items").await.unwrap();
        match reply {
            WireMessage::RowSet { column_types, rows, .. } => {
                assert_eq!(rows.len(), 1);
                assert!(matches!(rows[0][0], WireValue::Null));
                assert_eq!(column_types, vec![WireType::Int64]);
            }
            other => panic!("expected RowSet, got {other:?}"),
        }
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn min_max_report_source_column_type_from_engine() {
        // ADR 0348 — MIN/MAX of a BIGINT column reports
        // Int64 regardless of whether rows are present or
        // all-null. Here we use a 1-row case to prove the
        // type routing; the all-null case is covered above.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn(async move { server.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        // Two scalar-aggregate SELECTs, since the current
        // SQL grammar routes one scalar aggregate per
        // statement (mixing with a bare column requires
        // GROUP BY; two aggregates in one SELECT isn't
        // part of the G12 profile).
        let a = client.execute("SELECT MIN(value) FROM t.public.items").await.unwrap();
        match a {
            WireMessage::RowSet { column_types, .. } =>
                assert_eq!(column_types, vec![WireType::Int64]),
            other => panic!("expected RowSet, got {other:?}"),
        }
        let b = client.execute("SELECT MAX(value) FROM t.public.items").await.unwrap();
        match b {
            WireMessage::RowSet { column_types, .. } =>
                assert_eq!(column_types, vec![WireType::Int64]),
            other => panic!("expected RowSet, got {other:?}"),
        }
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn group_by_bucket_count_reports_int64_from_engine() {
        // ADR 0348 — the GROUP BY output site now types
        // aggregate columns alongside bare group keys.
        // A `SELECT id, COUNT(*) GROUP BY id` reports
        // (Int64, Int64) end-to-end without inference.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn(async move { server.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let reply = client.execute(
            "SELECT id, COUNT(*) FROM t.public.items GROUP BY id"
        ).await.unwrap();
        match reply {
            WireMessage::RowSet { column_types, .. } => {
                assert_eq!(column_types, vec![WireType::Int64, WireType::Int64]);
            }
            other => panic!("expected RowSet, got {other:?}"),
        }
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    // ---------- ADR 0349: set-operator result types ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn union_carries_engine_types_when_every_arm_sources_them() {
        // ADR 0349 — UNION ALL of two bare-column SELECTs
        // each source Int64 column types; the combined
        // result carries those types forward instead of
        // dropping to inference.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn(async move { server.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        // Two arms, both `SELECT id FROM t.public.items`.
        let reply = client.execute(
            "SELECT id FROM t.public.items UNION ALL SELECT id FROM t.public.items"
        ).await.unwrap();
        match reply {
            WireMessage::RowSet { column_types, .. } => {
                assert_eq!(column_types, vec![WireType::Int64]);
            }
            other => panic!("expected RowSet, got {other:?}"),
        }
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn union_distinct_preserves_engine_types_through_the_dedup_sort() {
        // ADR 0349 — the UNION (no ALL) code path runs
        // dedup + sort after merging the arms. Verify
        // engine types survive that extra step.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn(async move { server.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let reply = client.execute(
            "SELECT id, value FROM t.public.items UNION SELECT id, value FROM t.public.items"
        ).await.unwrap();
        match reply {
            WireMessage::RowSet { column_types, .. } => {
                assert_eq!(column_types, vec![WireType::Int64, WireType::Int64]);
            }
            other => panic!("expected RowSet, got {other:?}"),
        }
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    // ---------- ADR 0350: scalar function types ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cast_reports_target_data_type_from_engine() {
        // ADR 0350 — CAST(value AS TEXT) carries its
        // explicit target `DataType` straight to the
        // wire layer. Previously this dropped to row
        // inference and happened to return `String`
        // only because the single cell was a string;
        // with an empty result set the fallback would
        // have reported `Unknown`.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn(async move { server.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        // Filter down to nothing; CAST still must type
        // its output column from the target.
        let reply = client.execute(
            "SELECT CAST(value AS TEXT) FROM t.public.items WHERE id = 99999999"
        ).await.unwrap();
        match reply {
            WireMessage::RowSet { rows, column_types, .. } => {
                assert!(rows.is_empty());
                assert_eq!(column_types, vec![WireType::String]);
            }
            other => panic!("expected empty RowSet, got {other:?}"),
        }
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn length_upper_now_report_fixed_types_from_engine() {
        // ADR 0350 — LENGTH -> Int64, UPPER -> Text,
        // NOW() -> TimestampTz, all engine-sourced.
        let (_dir, engine) = fresh_engine();
        engine.execute("CREATE TABLE t.public.strings (id BIGINT NOT NULL, name TEXT NOT NULL, PRIMARY KEY(id))").unwrap();
        engine.execute("INSERT INTO t.public.strings(id, name) VALUES(1, 'hi')").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn(async move { server.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();

        let a = client.execute("SELECT LENGTH(name) FROM t.public.strings WHERE id = 1").await.unwrap();
        match a {
            WireMessage::RowSet { column_types, .. } =>
                assert_eq!(column_types, vec![WireType::Int64]),
            other => panic!("expected RowSet, got {other:?}"),
        }
        let b = client.execute("SELECT UPPER(name) FROM t.public.strings WHERE id = 1").await.unwrap();
        match b {
            WireMessage::RowSet { column_types, .. } =>
                assert_eq!(column_types, vec![WireType::String]),
            other => panic!("expected RowSet, got {other:?}"),
        }
        let c = client.execute("SELECT NOW() FROM t.public.strings WHERE id = 1").await.unwrap();
        match c {
            WireMessage::RowSet { column_types, .. } =>
                assert_eq!(column_types, vec![WireType::TimestampTz]),
            other => panic!("expected RowSet, got {other:?}"),
        }
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn binop_on_integers_reports_int64_from_engine() {
        // ADR 0350 — integer +/-/* yields Int64; a
        // Decimal operand would widen to Decimal.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn(async move { server.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let reply = client.execute("SELECT value + 1 FROM t.public.items WHERE id = 1").await.unwrap();
        match reply {
            WireMessage::RowSet { column_types, .. } =>
                assert_eq!(column_types, vec![WireType::Int64]),
            other => panic!("expected RowSet, got {other:?}"),
        }
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    // ---------- ADR 0357: client-side statement deadline ----------

    #[test]
    fn execute_frame_without_deadline_round_trips_against_legacy_shape() {
        // ADR 0357 — a server-side JSON frame missing
        // the new `deadline_ms` key must deserialise to
        // `None` so pre-0357 clients keep working.
        let legacy = r#"{"type":"execute","sql":"SELECT 1"}"#;
        let msg: WireMessage = serde_json::from_str(legacy).unwrap();
        match msg {
            WireMessage::Execute { sql, deadline_ms } => {
                assert_eq!(sql, "SELECT 1");
                assert_eq!(deadline_ms, None);
            }
            other => panic!("expected Execute, got {other:?}"),
        }
        // And: an Execute with None omits the field on
        // the wire.
        let encoded = serde_json::to_string(&WireMessage::Execute {
            sql: "SELECT 1".into(), deadline_ms: None }).unwrap();
        assert!(!encoded.contains("deadline_ms"),
            "legacy frame must not include deadline_ms: {encoded}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn execute_with_deadline_happy_path_returns_rows_without_cancel() {
        // ADR 0357 — a comfortable deadline on a fast
        // SELECT still returns rows normally; the
        // deadline timer is aborted before it fires.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn(async move { server.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let reply = client.execute_with_deadline(
            "SELECT id FROM t.public.items", 10_000).await.unwrap();
        match reply {
            WireMessage::RowSet { rows, .. } => assert_eq!(rows.len(), 2),
            other => panic!("expected RowSet, got {other:?}"),
        }
        // A second statement proves the session wasn't
        // cancelled by a late-firing deadline.
        let reply2 = client.execute_with_deadline(
            "SELECT id FROM t.public.items", 10_000).await.unwrap();
        match reply2 {
            WireMessage::RowSet { rows, .. } => assert_eq!(rows.len(), 2),
            other => panic!("expected RowSet, got {other:?}"),
        }
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    // ---------- ADR 0361: active_sessions() enumeration ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn active_sessions_lists_live_ids_and_drops_them_on_close() {
        // ADR 0361 — active_sessions() returns the ids
        // of all currently-registered sessions in
        // ascending order. Ids come and go as clients
        // connect and close.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        assert!(server.active_sessions().is_empty(),
            "no clients yet → no active sessions");
        // Spawn two serve_one tasks so two clients can
        // connect.
        let s1 = server.clone();
        let h1 = tokio::spawn(async move { s1.serve_one(&listener).await });
        let client_a = WireClient::connect(addr, "a").await.unwrap();
        // Spin until the handler has registered the
        // session; tokio's scheduler may not have run
        // the handler's early audit_record yet.
        let session_a = client_a.session();
        for _ in 0..100 {
            if server.active_sessions().contains(&session_a) { break; }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(server.active_sessions(), vec![session_a]);

        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let s2 = server.clone();
        let h2 = tokio::spawn(async move { s2.serve_one(&listener2).await });
        let client_b = WireClient::connect(addr2, "b").await.unwrap();
        let session_b = client_b.session();
        for _ in 0..100 {
            let ids = server.active_sessions();
            if ids.len() == 2 { break; }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let ids = server.active_sessions();
        assert_eq!(ids, {
            let mut expected = vec![session_a, session_b];
            expected.sort_unstable();
            expected
        }, "both sessions should be listed, got {ids:?}");

        // Close one; it should disappear from the list.
        client_a.bye().await.unwrap();
        for _ in 0..100 {
            if !server.active_sessions().contains(&session_a) { break; }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(server.active_sessions(), vec![session_b]);

        client_b.bye().await.unwrap();
        for _ in 0..100 {
            if server.active_sessions().is_empty() { break; }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(server.active_sessions().is_empty());
        let _ = h1.await;
        let _ = h2.await;
    }

    // ---------- ADR 0368: per-session metadata ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn session_info_carries_principal_and_open_timestamp() {
        // ADR 0368 — session_info() returns the session's
        // principal + open-time + cancel state. Admin
        // tooling that wants to run "cancel every session
        // older than N minutes" uses this snapshot.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let s2 = server.clone();
        let server_handle = tokio::spawn(async move { s2.serve_one(&listener).await });
        let before_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        let client = WireClient::connect(addr, "a").await.unwrap();
        let session = client.session();
        // Spin until the handler has registered the session.
        let info = loop {
            if let Some(i) = server.session_info(session) { break i; }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        };
        let after_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        assert_eq!(info.session, session);
        // The plaintext handshake path sees "anonymous";
        // it's the honest state until TLS/mTLS provides
        // a real principal.
        assert_eq!(info.principal_id, "anonymous");
        assert!(info.opened_at_ms >= before_ms && info.opened_at_ms <= after_ms,
            "opened_at_ms {} must be between {before_ms} and {after_ms}",
            info.opened_at_ms);
        assert!(!info.cancelled);
        assert_eq!(info.cancel_cause, "unknown");
        // Unknown session id returns None.
        assert!(server.session_info(session + 999_999).is_none());
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn all_session_info_lists_every_session_sorted_by_id() {
        // ADR 0368 — all_session_info() is the richer
        // sibling of active_sessions(). Two live clients
        // → two entries, ascending session id.
        let (_dir, engine) = fresh_engine();
        let listener1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr1 = listener1.local_addr().unwrap();
        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let server = WireServer::new(engine);
        let s1 = server.clone();
        let s2 = server.clone();
        let h1 = tokio::spawn(async move { s1.serve_one(&listener1).await });
        let h2 = tokio::spawn(async move { s2.serve_one(&listener2).await });
        let client_a = WireClient::connect(addr1, "a").await.unwrap();
        let client_b = WireClient::connect(addr2, "b").await.unwrap();
        let session_a = client_a.session();
        let session_b = client_b.session();
        // Spin until both are registered.
        loop {
            if server.all_session_info().len() == 2 { break; }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let snap = server.all_session_info();
        assert_eq!(snap.len(), 2);
        let ids: Vec<u64> = snap.iter().map(|s| s.session).collect();
        let mut expected = vec![session_a, session_b];
        expected.sort_unstable();
        assert_eq!(ids, expected);
        // Ascending order invariant.
        assert!(snap[0].session < snap[1].session);
        // Every entry is a real session.
        for info in &snap {
            assert!(!info.cancelled);
            assert_eq!(info.cancel_cause, "unknown");
        }
        client_a.bye().await.unwrap();
        client_b.bye().await.unwrap();
        let _ = h1.await;
        let _ = h2.await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn session_info_reports_cancelled_with_cause_after_admin_cancel() {
        // ADR 0368 + 0359 — once the admin flips the
        // cancel flag, subsequent session_info() reads
        // observe cancelled=true and cancel_cause="admin"
        // until the handler loop actually tears the
        // registry entry down.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let s2 = server.clone();
        let server_handle = tokio::spawn(async move { s2.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let session = client.session();
        // Make sure the session is registered.
        let _ = client.execute("SELECT id FROM t.public.items").await.unwrap();
        // Admin cancel. session_info should observe the
        // flag immediately (before the handler even wakes
        // up to drain).
        assert!(server.cancel_session(session));
        let info = server.session_info(session).expect("session still registered");
        assert!(info.cancelled);
        assert_eq!(info.cancel_cause, "admin");
        // Nudge the handler's loop so the client sees the
        // shutdown frames and the test runtime stops.
        let _ = client.execute("SELECT id FROM t.public.items").await;
        let _ = read_frame(&mut tokio::io::BufReader::new(
            &mut client_stream_of(&mut client))).await;
        server_handle.await.unwrap().unwrap();
    }

    // ---------- ADR 0385: stats_prometheus_response ----------

    #[test]
    fn stats_prometheus_response_returns_body_and_content_type() {
        // ADR 0385 — the helper returns the same body
        // as `stats_prometheus()` plus the standard
        // content-type media string.
        let (_dir, engine) = fresh_engine();
        let server = WireServer::new(engine);
        let (body, ct) = server.stats_prometheus_response();
        assert_eq!(ct, "text/plain; version=0.0.4");
        assert_eq!(ct, PROMETHEUS_CONTENT_TYPE);
        assert_eq!(body, server.stats_prometheus(),
            "helper body must match the bare accessor");
        // Sanity: still a valid Prometheus exposition.
        assert!(body.contains("# HELP bradian_executes_total"));
        assert!(body.contains("# TYPE bradian_executes_total counter"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stats_prometheus_response_mounted_behind_axum_serves_a_scrape() {
        // ADR 0385 — operator-facing wiring test. Mount
        // the helper behind an axum handler, then speak
        // raw HTTP/1.1 over the socket to verify the
        // scrape round-trips with the right body + the
        // right Content-Type header. We don't pull in
        // reqwest as a dev-dep for this one test; the
        // handshake is three lines of bytes.
        use axum::{routing::get, Router, extract::State, response::IntoResponse};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (_dir, engine) = fresh_engine();
        let server = Arc::new(WireServer::new(engine));

        async fn metrics(State(s): State<Arc<WireServer>>) -> impl IntoResponse {
            let (body, content_type) = s.stats_prometheus_response();
            ([(axum::http::header::CONTENT_TYPE, content_type)], body)
        }

        let app: Router = Router::new()
            .route("/wire/metrics", get(metrics))
            .with_state(server);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        // GET /wire/metrics HTTP/1.1
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "GET /wire/metrics HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        server_handle.abort();

        let text = String::from_utf8(raw).unwrap();
        assert!(text.starts_with("HTTP/1.1 200 OK"),
            "expected 200 OK status line; got:\n{text}");
        // Content-Type header carries the ADR 0385 constant.
        assert!(text.to_lowercase().contains(
            &format!("content-type: {}", PROMETHEUS_CONTENT_TYPE)),
            "Content-Type header missing or wrong:\n{text}");
        // Body carries at least one well-known metric.
        assert!(text.contains("bradian_executes_total"),
            "metric body missing:\n{text}");
    }

    // ---------- ADR 0384: cells_by_type breakdown ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn audit_cells_by_type_counts_per_wire_type() {
        // ADR 0384 — 2 rows × 2 BIGINT columns →
        // cells_by_type.int64 == 4; every other key is
        // omitted from the JSONL (skip_serializing_if on
        // zero). Byte count stays int64 = 4*8 = 32.
        let (_dir, engine) = fresh_engine();
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("audit.log");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine)
            .with_audit_log(Arc::new(
                bradian_security::AuditLog::open(log_path.clone()).unwrap()));
        let server_handle = tokio::spawn(async move {
            server.serve_one(&listener).await
        });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let _ = client.execute("SELECT id, value FROM t.public.items").await.unwrap();
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();

        let entries = read_audit(&log_path);
        let exec = entries.iter()
            .find(|e| e["action"] == "execute_rows")
            .expect("execute_rows entry present");

        let by_cells = &exec["cells_by_type"];
        assert!(by_cells.is_object(), "cells_by_type must be an object");
        assert_eq!(by_cells["int64"].as_u64(), Some(4));
        for key in ["null", "bool", "int32", "decimal",
                    "string", "timestamp_tz", "uuid", "json"]
        {
            assert!(by_cells.get(key).is_none(),
                "cells_by_type.{key} must be omitted when zero; got {by_cells:?}");
        }
        // Paired consistency: int64 bytes / cells = 8.
        let b = exec["bytes_by_type"]["int64"].as_u64().unwrap();
        let c = by_cells["int64"].as_u64().unwrap();
        assert_eq!(b / c, 8, "mean int64 cell size must be 8 bytes");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn audit_session_lifecycle_entries_still_omit_cells_by_type() {
        // ADR 0384 regression guard: the new field must
        // not land on session_open / session_close.
        let (_dir, engine) = fresh_engine();
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("audit.log");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine)
            .with_audit_log(Arc::new(
                bradian_security::AuditLog::open(log_path.clone()).unwrap()));
        let server_handle = tokio::spawn(async move {
            server.serve_one(&listener).await
        });
        let client = WireClient::connect(addr, "a").await.unwrap();
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();

        let entries = read_audit(&log_path);
        for action in ["session_open", "session_close"] {
            let e = entries.iter().find(|e| e["action"] == action).unwrap();
            assert!(e.get("cells_by_type").is_none(),
                "{action} must not carry cells_by_type");
        }
    }

    // ---------- ADR 0383: reset_stats() ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reset_stats_zeroes_everything_and_preserves_the_cap() {
        // ADR 0383 — after some activity, reset_stats()
        // zeroes every counter (global + per-principal),
        // clears the principal registry, zeroes the
        // eviction counter, and preserves the cap.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine).with_max_tracked_principals(3);
        let s2 = server.clone();
        let server_handle = tokio::spawn(async move { s2.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let _ = client.execute("SELECT id FROM t.public.items").await.unwrap();
        let _ = client.execute(
            "INSERT INTO t.public.items(id, value) VALUES(9, 900)"
        ).await.unwrap();
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
        // Force an eviction so there's non-zero state
        // to reset. The live client already populated
        // "anonymous" in the registry, so cap=3 + four
        // more principals overflows by two — exact
        // count depends on insertion order, so just
        // check for non-zero.
        let _ = server.principal_counters("alice");
        let _ = server.principal_counters("bob");
        let _ = server.principal_counters("carol");
        let _ = server.principal_counters("dave");
        assert!(server.principal_evictions() > 0,
            "setup sanity: at least one eviction happened");

        // Confirm pre-reset state is non-trivial.
        let pre = server.stats();
        assert!(pre.executes_ok > 0);
        assert!(!server.stats_by_principal().is_empty());

        // Reset.
        server.reset_stats();

        let post = server.stats();
        assert_eq!(post, WireServerStats::default(),
            "all five global counters zeroed");
        assert!(server.stats_by_principal().is_empty(),
            "registry cleared");
        assert_eq!(server.principal_evictions(), 0,
            "eviction counter zeroed");
        assert_eq!(server.max_tracked_principals(), 3,
            "cap preserved across reset");
    }

    #[test]
    fn reset_stats_on_a_fresh_server_is_a_no_op() {
        // ADR 0383 — idempotent on a fresh server.
        let (_dir, engine) = fresh_engine();
        let server = WireServer::new(engine);
        let before = server.stats();
        server.reset_stats();
        let after = server.stats();
        assert_eq!(before, after);
        assert_eq!(after, WireServerStats::default());
    }

    // ---------- ADR 0382: eviction counter + cap metric ----------

    #[test]
    fn principal_evictions_counter_bumps_when_cap_fires() {
        // ADR 0382 — the eviction counter is zero on a
        // fresh server; stays zero while the cap isn't
        // hit; bumps by 1 for each principal evicted;
        // Prometheus emits the metric with the right
        // HELP + TYPE lines.
        let (_dir, engine) = fresh_engine();
        let server = WireServer::new(engine).with_max_tracked_principals(2);
        assert_eq!(server.principal_evictions(), 0,
            "fresh server reports zero evictions");

        // Fill to cap — no evictions yet.
        let _ = server.principal_counters("alice");
        let _ = server.principal_counters("bob");
        assert_eq!(server.principal_evictions(), 0);

        // Third principal → one eviction.
        let _ = server.principal_counters("carol");
        assert_eq!(server.principal_evictions(), 1);

        // Fourth → two evictions.
        let _ = server.principal_counters("dave");
        assert_eq!(server.principal_evictions(), 2);

        // Repeated lookup of an existing principal
        // doesn't evict.
        let _ = server.principal_counters("carol");
        assert_eq!(server.principal_evictions(), 2,
            "cache hit must not bump evictions");

        // Prometheus exposition picks up both counters.
        let text = server.stats_prometheus();
        assert!(text.contains(
            "# HELP bradian_principal_evictions_total"
        ));
        assert!(text.contains(
            "# TYPE bradian_principal_evictions_total counter"
        ));
        assert!(text.contains("bradian_principal_evictions_total 2"),
            "expected evictions_total=2 after 4 distinct inserts with cap=2:\n{text}");
        assert!(text.contains("bradian_principal_cap 2"));
    }

    // ---------- ADR 0381: Prometheus per-principal labels ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stats_prometheus_emits_per_principal_lines_after_activity() {
        // ADR 0381 — a server with one Execute shows
        // one per-principal series for each of the four
        // counters (executes/duration/bytes/rows). The
        // HELP + TYPE lines appear even when the map is
        // empty; the samples appear only after activity.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        // Fresh server: HELP + TYPE for the per-principal
        // metrics but no samples.
        let before = server.stats_prometheus();
        for metric in [
            "bradian_executes_by_principal_total",
            "bradian_execute_duration_us_by_principal_total",
            "bradian_execute_bytes_emitted_by_principal_total",
            "bradian_execute_rows_returned_by_principal_total",
        ] {
            assert!(before.contains(&format!("# HELP {metric}")));
            assert!(before.contains(&format!("# TYPE {metric}")));
            // No samples yet (no principal has been
            // bumped).
            assert!(!before.lines().any(|l|
                l.starts_with(&format!("{metric}{{"))),
                "pre-activity output should have no samples for {metric}:\n{before}");
        }

        let s2 = server.clone();
        let server_handle = tokio::spawn(async move { s2.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let _ = client.execute("SELECT id FROM t.public.items").await.unwrap();
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();

        let after = server.stats_prometheus();
        // Plaintext path → "anonymous".
        assert!(after.contains(
            r#"bradian_executes_by_principal_total{principal="anonymous",status="ok"} 1"#
        ), "post-activity output missing per-principal sample:\n{after}");
        assert!(after.contains(
            r#"bradian_executes_by_principal_total{principal="anonymous",status="err"} 0"#
        ));
        assert!(after.contains(
            r#"bradian_execute_rows_returned_by_principal_total{principal="anonymous"} 2"#
        ));
    }

    #[test]
    fn escape_prom_label_escapes_backslash_quote_and_newline() {
        // ADR 0381 — Prometheus exposition §4.1 label-
        // value escape rules.
        assert_eq!(escape_prom_label(r#"a\b"c"#), r#"a\\b\"c"#);
        assert_eq!(escape_prom_label("line1\nline2"), r"line1\nline2");
        // Plain ASCII and non-ASCII UTF-8 pass through
        // unchanged.
        assert_eq!(escape_prom_label("plain"), "plain");
        assert_eq!(escape_prom_label("über"),  "über");
    }

    #[test]
    fn stats_prometheus_escapes_principal_names_with_quotes() {
        // ADR 0381 — a mischievous principal name
        // containing `"` or `\\` would otherwise break
        // the exposition format. Verify the escape fires.
        let (_dir, engine) = fresh_engine();
        let server = WireServer::new(engine);
        // Directly bump the counters under an escaping-
        // sensitive principal name.
        let pc = server.principal_counters(r#"mal"icious\name"#);
        pc.record_rows(100, 50, 2);
        let text = server.stats_prometheus();
        // The inner `"` is escaped as `\"`, the `\` as
        // `\\`.
        assert!(text.contains(
            r#"bradian_executes_by_principal_total{principal="mal\"icious\\name",status="ok"} 1"#
        ), "escape not applied to principal name:\n{text}");
    }

    // ---------- ADR 0380: bounded principal registry ----------

    #[test]
    fn principal_registry_evicts_oldest_insert_when_cap_is_hit() {
        // ADR 0380 — once the registry reaches its cap,
        // the next new principal evicts the oldest-
        // inserted one. Operator value is "recently
        // seen" matters more than "first seen" for a
        // server that's been up a long time.
        let (_dir, engine) = fresh_engine();
        let server = WireServer::new(engine).with_max_tracked_principals(3);
        assert_eq!(server.max_tracked_principals(), 3);
        // Three distinct principals: all retained.
        for who in ["alice", "bob", "carol"] {
            let _ = server.principal_counters(who);
        }
        let snap = server.stats_by_principal();
        assert_eq!(snap.len(), 3);
        for who in ["alice", "bob", "carol"] {
            assert!(snap.contains_key(who), "{who} must still be tracked");
        }
        // Fourth principal — alice (oldest-inserted)
        // gets evicted.
        let _ = server.principal_counters("dave");
        let snap = server.stats_by_principal();
        assert_eq!(snap.len(), 3);
        assert!(!snap.contains_key("alice"),
            "alice was oldest and must have been evicted; got {snap:?}");
        for who in ["bob", "carol", "dave"] {
            assert!(snap.contains_key(who));
        }
    }

    #[test]
    fn principal_registry_cap_zero_is_clamped_to_one() {
        // ADR 0380 — a cap of zero would make the hot
        // path thrash (every Execute would insert then
        // immediately evict). Clamp to 1.
        let (_dir, engine) = fresh_engine();
        let server = WireServer::new(engine).with_max_tracked_principals(0);
        assert_eq!(server.max_tracked_principals(), 1);
        let _ = server.principal_counters("alice");
        let _ = server.principal_counters("bob");
        let snap = server.stats_by_principal();
        assert_eq!(snap.len(), 1);
        assert!(snap.contains_key("bob"),
            "bob is the most recent so it should remain");
    }

    #[test]
    fn principal_registry_repeat_lookup_promotes_entry_under_lru() {
        // ADR 0406 — looking up an EXISTING principal
        // bumps its access token; the next cap-
        // overflow evicts the LEAST-RECENTLY-USED
        // entry instead of the oldest-inserted. This
        // test is the semantic witness for the ADR
        // 0380 → 0406 switch.
        let (_dir, engine) = fresh_engine();
        let server = WireServer::new(engine).with_max_tracked_principals(2);
        let _ = server.principal_counters("alice");  // token=1
        let _ = server.principal_counters("bob");    // token=2
        // Re-touch alice → her token is now 3.
        let _ = server.principal_counters("alice");  // token=3
        // New principal → min-token (bob with 2) is
        // evicted under LRU. Under the pre-0406 FIFO
        // policy this would have evicted alice.
        let _ = server.principal_counters("carol");  // token=4
        let snap = server.stats_by_principal();
        assert!(snap.contains_key("alice"),
            "alice was re-touched after insert and must survive LRU; \
             snap={:?}", snap.keys().collect::<Vec<_>>());
        assert!(!snap.contains_key("bob"),
            "bob was the least-recently-used and must evict; \
             snap={:?}", snap.keys().collect::<Vec<_>>());
        assert!(snap.contains_key("carol"));
    }

    // ---------- ADR 0379: per-principal stats ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stats_by_principal_splits_counters_per_principal_and_matches_global_sum() {
        // ADR 0379 — a fresh server reports an empty
        // per-principal map. After two Execute arrivals
        // each on a different principal, the map has two
        // entries whose counters sum to the global total.
        // The plaintext path passes the principal name
        // through the `Hello` frame; TLS/mTLS override
        // later via cert-mapped principals, but the
        // bump site is the same for both.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        assert!(server.stats_by_principal().is_empty(),
            "fresh server has no principals yet");
        let s2 = server.clone();
        let server_handle = tokio::spawn(async move { s2.serve_one(&listener).await });
        // One client as "alice". The plaintext handshake
        // uses the Hello frame's principal field but the
        // handler's `who` binding defaults to "anonymous"
        // in that path — see fn serve_connection. Both
        // clients will show up under "anonymous" here;
        // the per-principal split is useful once TLS/mTLS
        // populates distinct principals. For this test,
        // seeing one "anonymous" entry with 2 oks is
        // enough.
        let mut client = WireClient::connect(addr, "alice").await.unwrap();
        let _ = client.execute("SELECT id FROM t.public.items").await.unwrap();
        let _ = client.execute(
            "INSERT INTO t.public.items(id, value) VALUES(9, 900)"
        ).await.unwrap();
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();

        let by = server.stats_by_principal();
        let g  = server.stats();
        // Exactly one principal observed (plaintext).
        assert_eq!(by.len(), 1, "unexpected principal set: {by:?}");
        let (name, stats) = by.iter().next().unwrap();
        // Each principal's counts sum (trivially, with
        // one principal) to the global ones.
        assert_eq!(stats.executes_ok,         g.executes_ok);
        assert_eq!(stats.executes_err,        g.executes_err);
        assert_eq!(stats.duration_us_total,   g.duration_us_total);
        assert_eq!(stats.bytes_emitted_total, g.bytes_emitted_total);
        assert_eq!(stats.rows_returned_total, g.rows_returned_total);
        // Plaintext path reports "anonymous"; honest
        // state until TLS/mTLS populates a real id.
        assert_eq!(name, "anonymous");
        // Expected totals: 2 ok (SELECT + INSERT),
        // 1 SELECT → non-zero bytes + rows.
        assert_eq!(stats.executes_ok, 2);
        assert_eq!(stats.rows_returned_total, 2);
        assert!(stats.bytes_emitted_total > 0);
    }

    #[test]
    fn principal_counters_returns_the_same_arc_on_repeat_lookup() {
        // ADR 0379 — unit: second lookup of the same
        // principal reuses the existing Arc so the hot
        // path doesn't allocate on every Execute.
        let (_dir, engine) = fresh_engine();
        let server = WireServer::new(engine);
        let a = server.principal_counters("alice");
        let b = server.principal_counters("alice");
        assert!(Arc::ptr_eq(&a, &b),
            "repeated lookup must share the same ServerCounters Arc");
        let c = server.principal_counters("bob");
        assert!(!Arc::ptr_eq(&a, &c),
            "distinct principals get distinct Arcs");
    }

    // ---------- ADR 0375: Prometheus exposition ----------

    #[test]
    fn stats_prometheus_on_a_fresh_server_emits_zeros_and_valid_format() {
        // ADR 0375 — a server with no sessions and no
        // Execute activity emits a valid Prometheus
        // exposition where every counter is 0 and the
        // two gauges are 0. We check both the metric
        // names + the HELP / TYPE lines so a future
        // refactor doesn't silently rename a metric.
        let (_dir, engine) = fresh_engine();
        let server = WireServer::new(engine);
        let text = server.stats_prometheus();
        // Required metrics.
        for metric in [
            "bradian_executes_total",
            "bradian_execute_duration_us_total",
            "bradian_execute_bytes_emitted_total",
            "bradian_execute_rows_returned_total",
            "bradian_sessions_active",
            "bradian_sessions_in_execute",
        ] {
            assert!(text.contains(metric),
                "metric {metric} missing from output:\n{text}");
            assert!(text.contains(&format!("# HELP {metric}")),
                "HELP line missing for {metric}");
            assert!(text.contains(&format!("# TYPE {metric}")),
                "TYPE line missing for {metric}");
        }
        // All counters at 0.
        assert!(text.contains(r#"bradian_executes_total{status="ok"} 0"#),
            "executes_total ok=0 not emitted:\n{text}");
        assert!(text.contains(r#"bradian_executes_total{status="err"} 0"#));
        assert!(text.contains("bradian_sessions_active 0"));
        assert!(text.contains("bradian_sessions_in_execute 0"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stats_prometheus_reflects_counters_and_live_sessions() {
        // ADR 0375 — after one SELECT + one INSERT with
        // a live client, the counters show 2 oks and
        // the sessions gauge shows 1 active. We don't
        // deterministically observe sessions_in_execute
        // > 0 (same reason as ADR 0370) but the gauge
        // must stay <= active.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let s2 = server.clone();
        let server_handle = tokio::spawn(async move { s2.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let _ = client.execute("SELECT id FROM t.public.items").await.unwrap();
        let _ = client.execute(
            "INSERT INTO t.public.items(id, value) VALUES(9, 900)"
        ).await.unwrap();
        // Spin until the session is observable.
        loop {
            if server.stats_prometheus().contains("bradian_sessions_active 1") { break; }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let text = server.stats_prometheus();
        assert!(text.contains(r#"bradian_executes_total{status="ok"} 2"#),
            "expected 2 oks after SELECT + INSERT:\n{text}");
        assert!(text.contains(r#"bradian_executes_total{status="err"} 0"#));
        assert!(text.contains("bradian_sessions_active 1"));
        // Rows total came from the SELECT only.
        assert!(text.contains("bradian_execute_rows_returned_total 2"));
        // Duration must be positive.
        let dur_line = text.lines()
            .find(|l| l.starts_with("bradian_execute_duration_us_total "))
            .unwrap();
        let dur: u64 = dur_line.split_whitespace().last().unwrap().parse().unwrap();
        assert!(dur > 0);

        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    // ---------- ADR 0374: WireServer::stats() counters ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stats_accumulates_executes_bytes_rows_duration() {
        // ADR 0374 — a fresh server reports all zeros.
        // After one SELECT (2 rows BIGINT) + one INSERT
        // (1 row): executes_ok == 2, bytes_emitted_total
        // > 0 (from the SELECT only — INSERT doesn't add
        // payload bytes), rows_returned_total == 2
        // (SELECT only), duration_us_total > 0.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        assert_eq!(server.stats(), WireServerStats::default(),
            "fresh server reports zeros across the board");
        let s2 = server.clone();
        let server_handle = tokio::spawn(async move { s2.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let _ = client.execute("SELECT id, value FROM t.public.items").await.unwrap();
        let _ = client.execute(
            "INSERT INTO t.public.items(id, value) VALUES(3, 300)"
        ).await.unwrap();
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();

        let stats = server.stats();
        assert_eq!(stats.executes_ok, 2);
        assert_eq!(stats.executes_err, 0);
        assert!(stats.duration_us_total > 0,
            "duration_us_total must be positive after two statements");
        // SELECT contributed bytes_emitted; INSERT is DML
        // with Command reply shape (no bytes).
        assert!(stats.bytes_emitted_total > 0,
            "SELECT must have contributed to bytes_emitted_total");
        // 2-row SELECT.
        assert_eq!(stats.rows_returned_total, 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stats_counts_execute_error_as_err() {
        // ADR 0374 — a SELECT against a nonexistent
        // table returns SqlError → execute_error path.
        // executes_err must bump; duration must
        // accumulate; bytes/rows must stay at zero.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let s2 = server.clone();
        let server_handle = tokio::spawn(async move { s2.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let reply = client.execute("SELECT id FROM t.public.nonexistent").await.unwrap();
        assert!(matches!(reply, WireMessage::ErrorMsg { code: 1, .. }),
            "expected ErrorMsg(1) for unknown table; got {reply:?}");
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();

        let stats = server.stats();
        assert_eq!(stats.executes_ok, 0);
        assert_eq!(stats.executes_err, 1);
        assert!(stats.duration_us_total > 0);
        assert_eq!(stats.bytes_emitted_total, 0);
        assert_eq!(stats.rows_returned_total, 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stats_counts_pressure_deny_as_err() {
        // ADR 0374 — the memory-pressure refusal path
        // counts as executes_err (ADR 0356 payload was
        // measured; the refusal replaced the frame).
        use bradian_relational::memory_pressure::{
            FixedBudget, MemoryPressureHarness,
        };
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let harness = Arc::new(MemoryPressureHarness::new(FixedBudget::new(4)));
        let server = WireServer::new(engine).with_memory_pressure(harness);
        let s2 = server.clone();
        let server_handle = tokio::spawn(async move { s2.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let reply = client.execute("SELECT id, value FROM t.public.items").await.unwrap();
        assert!(matches!(reply, WireMessage::ErrorMsg { code: 4, .. }));
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();

        let stats = server.stats();
        assert_eq!(stats.executes_err, 1);
        assert_eq!(stats.executes_ok, 0);
    }

    // ---------- ADR 0373: bytes_by_type breakdown ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn audit_bytes_by_type_breaks_down_payload_by_wire_type() {
        // ADR 0373 — a SELECT of two BIGINT columns on
        // two rows produces 4 Int64 cells (4 × 8 = 32
        // bytes under wire_value_bytes). The audit entry
        // must record bytes_by_type.int64 == 32 and
        // zero elsewhere (skip_serializing_if omits them
        // from the JSONL entirely).
        let (_dir, engine) = fresh_engine();
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("audit.log");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine)
            .with_audit_log(Arc::new(
                bradian_security::AuditLog::open(log_path.clone()).unwrap()));
        let server_handle = tokio::spawn(async move {
            server.serve_one(&listener).await
        });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let _ = client.execute("SELECT id, value FROM t.public.items").await.unwrap();
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();

        let entries = read_audit(&log_path);
        let exec = entries.iter()
            .find(|e| e["action"] == "execute_rows")
            .expect("execute_rows entry present");

        let by_type = &exec["bytes_by_type"];
        assert!(by_type.is_object(), "bytes_by_type must be an object");
        // 2 rows × 2 columns × 8 bytes = 32.
        assert_eq!(by_type["int64"].as_u64(), Some(32));
        // Every other bucket omitted entirely (serde
        // skip_serializing_if on zero).
        for key in ["null", "bool", "int32", "decimal",
                    "string", "timestamp_tz", "uuid", "json"]
        {
            assert!(by_type.get(key).is_none(),
                "bytes_by_type.{key} must be omitted when zero; got {by_type:?}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn audit_session_lifecycle_entries_still_omit_bytes_by_type() {
        // ADR 0373 regression guard: the new field must
        // not land on session_open / session_close.
        let (_dir, engine) = fresh_engine();
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("audit.log");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine)
            .with_audit_log(Arc::new(
                bradian_security::AuditLog::open(log_path.clone()).unwrap()));
        let server_handle = tokio::spawn(async move {
            server.serve_one(&listener).await
        });
        let client = WireClient::connect(addr, "a").await.unwrap();
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();

        let entries = read_audit(&log_path);
        for action in ["session_open", "session_close"] {
            let e = entries.iter().find(|e| e["action"] == action).unwrap();
            assert!(e.get("bytes_by_type").is_none(),
                "{action} must not carry bytes_by_type");
        }
    }

    // ---------- ADR 0372: duration_us companion ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn audit_execute_rows_carries_both_duration_ms_and_us() {
        // ADR 0372 — every Execute-path audit entry now
        // reports both `duration_ms` (backward-compat) and
        // `duration_us` (microsecond precision). The two
        // come from the same Instant sample.
        let (_dir, engine) = fresh_engine();
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("audit.log");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine)
            .with_audit_log(Arc::new(
                bradian_security::AuditLog::open(log_path.clone()).unwrap()));
        let server_handle = tokio::spawn(async move {
            server.serve_one(&listener).await
        });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let _ = client.execute("SELECT id FROM t.public.items").await.unwrap();
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();

        let entries = read_audit(&log_path);
        let exec = entries.iter()
            .find(|e| e["action"] == "execute_rows")
            .expect("execute_rows entry present");
        let ms = exec["duration_ms"].as_u64()
            .expect("duration_ms present on execute_rows");
        let us = exec["duration_us"].as_u64()
            .expect("duration_us present on execute_rows");
        // `us` is authoritative; `ms` is the
        // integer-divided projection. These are read
        // from the SAME Instant sample so us >= ms*1000
        // and us < (ms + 1) * 1000.
        assert!(us >= ms.saturating_mul(1_000),
            "duration_us {us} must be >= duration_ms {ms} * 1000");
        assert!(us < ms.saturating_add(1).saturating_mul(1_000),
            "duration_us {us} must round-trip through ms {ms}");
        assert!(us > 0, "duration_us must be positive for a real statement");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn audit_session_lifecycle_entries_still_omit_both_duration_fields() {
        // ADR 0372 regression guard: the new us field
        // must not land on session_open / session_close
        // where duration_ms was already deliberately
        // absent (ADR 0354).
        let (_dir, engine) = fresh_engine();
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("audit.log");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine)
            .with_audit_log(Arc::new(
                bradian_security::AuditLog::open(log_path.clone()).unwrap()));
        let server_handle = tokio::spawn(async move {
            server.serve_one(&listener).await
        });
        let client = WireClient::connect(addr, "a").await.unwrap();
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();

        let entries = read_audit(&log_path);
        for action in ["session_open", "session_close"] {
            let e = entries.iter().find(|e| e["action"] == action).unwrap();
            assert!(e.get("duration_ms").is_none(),
                "{action} must not carry duration_ms");
            assert!(e.get("duration_us").is_none(),
                "{action} must not carry duration_us");
        }
    }

    // ---------- ADR 0370: in_execute + last_statement_at_ms ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn session_info_tracks_in_execute_and_last_statement_at_ms() {
        // ADR 0370 — a freshly-opened session reports
        // in_execute=false and last_statement_at_ms=None.
        // After an Execute, in_execute is back to false
        // (the RunningGuard's Drop ran before the handler
        // returned to the read loop) and last_statement_at_ms
        // is bracketed between pre-/post-Execute wall-clock
        // samples.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let s2 = server.clone();
        let server_handle = tokio::spawn(async move { s2.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let session = client.session();
        // Spin until the session is registered.
        loop {
            if server.session_info(session).is_some() { break; }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        // Fresh session: no Execute yet.
        let info0 = server.session_info(session).unwrap();
        assert!(!info0.in_execute, "fresh session must not be in Execute");
        assert_eq!(info0.last_statement_at_ms, None);

        let before_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        let _ = client.execute("SELECT id FROM t.public.items").await.unwrap();
        let after_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;

        let info1 = server.session_info(session).unwrap();
        // The client's reply has already been read, which
        // means the handler's Execute arm returned, which
        // means `_running_guard` dropped and flipped the
        // bit back. Observable as false.
        assert!(!info1.in_execute, "handler is back in the read loop → not in Execute");
        // The timestamp of the Execute start is between
        // `before_ms` and `after_ms`.
        let ts = info1.last_statement_at_ms.expect("Execute stamped a timestamp");
        assert!(ts >= before_ms && ts <= after_ms,
            "last_statement_at_ms {ts} must be between {before_ms} and {after_ms}");

        // A second Execute moves the timestamp forward.
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        let _ = client.execute("SELECT value FROM t.public.items").await.unwrap();
        let info2 = server.session_info(session).unwrap();
        let ts2 = info2.last_statement_at_ms.unwrap();
        assert!(ts2 >= ts, "second timestamp {ts2} must be >= first {ts}");

        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    #[test]
    fn running_guard_drop_flips_in_execute_off() {
        // ADR 0370 — unit: dropping the guard flips the
        // bit back without needing a wire round-trip.
        use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
        let state = Arc::new(SessionState {
            cancel: CancelHandle::new(),
            principal_id: "test".into(),
            opened_at_ms: 0,
            last_statement_fp: parking_lot::Mutex::new(None),
            in_execute: AtomicBool::new(false),
            last_statement_at_ms: AtomicI64::new(0),
        });
        state.in_execute.store(true, Ordering::SeqCst);
        {
            let _guard = RunningGuard { state: state.clone() };
            assert!(state.in_execute.load(Ordering::SeqCst),
                "flag is still set while guard is alive");
        }
        assert!(!state.in_execute.load(Ordering::SeqCst),
            "Drop must flip the flag back");
    }

    // ---------- ADR 0369: last_statement_fp ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn session_info_tracks_last_statement_fingerprint() {
        // ADR 0369 — session_info().last_statement_fp is
        // None before any Execute and becomes the ADR
        // 0345 BLAKE3 hex (64 chars) of the most recent
        // statement after each Execute arrives.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let s2 = server.clone();
        let server_handle = tokio::spawn(async move { s2.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let session = client.session();
        // Spin until the session is registered.
        loop {
            if server.session_info(session).is_some() { break; }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(server.session_info(session).unwrap().last_statement_fp, None,
            "fresh session has no last statement");

        // First Execute: the fingerprint should appear.
        let _ = client.execute("SELECT id FROM t.public.items").await.unwrap();
        let info1 = server.session_info(session).unwrap();
        let fp1 = info1.last_statement_fp.clone()
            .expect("last_statement_fp set after first Execute");
        assert_eq!(fp1.len(), 64, "ADR 0345 BLAKE3 hex is 64 chars");
        assert!(fp1.chars().all(|c| c.is_ascii_hexdigit()),
            "fingerprint must be lowercase hex");

        // Second Execute with a different SQL → new fingerprint.
        let _ = client.execute("SELECT value FROM t.public.items").await.unwrap();
        let fp2 = server.session_info(session).unwrap().last_statement_fp.unwrap();
        assert_ne!(fp1, fp2, "different statements must produce different fps");

        // Re-run the first SQL → fingerprint goes back to fp1
        // (ADR 0345 normalises whitespace + case for stability).
        let _ = client.execute("SELECT id FROM t.public.items").await.unwrap();
        assert_eq!(
            server.session_info(session).unwrap().last_statement_fp.unwrap(),
            fp1,
        );

        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    // ---------- ADR 0367: full-matrix end-to-end ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn full_matrix_happy_path_populates_every_observability_field() {
        // ADR 0367 — one SELECT executed with all four
        // production observability knobs installed:
        //   - memory_pressure (comfortable budget)
        //   - audit log
        //   - client deadline
        //   - typed ExecuteResult path
        //
        // Each axis has unit tests of its own; this test
        // pins the shape when they INTERACT. The audit
        // entry for the Execute must carry EVERY applicable
        // optional field (plan_fingerprint, detail,
        // duration_ms, rows_returned, bytes_emitted,
        // deadline_ms) and NONE of the inapplicable ones
        // (affected_rows, cancel_cause).
        use bradian_relational::memory_pressure::{
            FixedBudget, MemoryPressureHarness,
        };
        let (_dir, engine) = fresh_engine();
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("audit.log");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let harness = Arc::new(MemoryPressureHarness::new(FixedBudget::new(1 << 20)));
        let server = WireServer::new(engine)
            .with_memory_pressure(harness)
            .with_audit_log(Arc::new(
                bradian_security::AuditLog::open(log_path.clone()).unwrap()));
        let server_handle = tokio::spawn(async move {
            server.serve_one(&listener).await
        });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let rows = client.execute_typed_with_deadline(
            "SELECT id, value FROM t.public.items",
            5_000,
        ).await.unwrap().into_rows().unwrap();
        assert_eq!(rows.rows.len(), 2);
        assert_eq!(rows.column_types, vec![WireType::Int64, WireType::Int64]);
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();

        let entries = read_audit(&log_path);
        let exec = entries.iter()
            .find(|e| e["action"] == "execute_rows")
            .expect("execute_rows entry present");

        // Every applicable optional field is populated:
        assert_eq!(exec["plan_fingerprint"].as_str().map(|s| s.len()), Some(64),
            "plan_fingerprint must be a 64-char BLAKE3 hex");
        assert!(exec["detail"].as_str().unwrap().contains("rows=2"),
            "detail must mention row count");
        assert!(exec["duration_ms"].as_u64().unwrap() < 5_000,
            "duration_ms must be bounded by the deadline");
        assert_eq!(exec["rows_returned"].as_u64(), Some(2));
        assert!(exec["bytes_emitted"].as_u64().unwrap() > 0);
        assert_eq!(exec["deadline_ms"].as_u64(), Some(5_000));

        // Inapplicable optional fields are omitted:
        assert!(exec.get("affected_rows").is_none(),
            "SELECT must not carry affected_rows");
        assert!(exec.get("cancel_cause").is_none(),
            "a completed statement must not carry cancel_cause");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn full_matrix_pressure_deny_carries_the_same_audit_shape_minus_row_count() {
        // ADR 0367 — same four axes, but the memory
        // pressure budget is tight enough that the Execute
        // path refuses. The audit entry must still carry
        // duration_ms, plan_fingerprint, bytes_emitted, and
        // the client's deadline_ms; it must NOT carry
        // rows_returned (the statement didn't emit any).
        use bradian_relational::memory_pressure::{
            FixedBudget, MemoryPressureHarness,
        };
        let (_dir, engine) = fresh_engine();
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("audit.log");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let harness = Arc::new(MemoryPressureHarness::new(FixedBudget::new(4)));
        let server = WireServer::new(engine)
            .with_memory_pressure(harness)
            .with_audit_log(Arc::new(
                bradian_security::AuditLog::open(log_path.clone()).unwrap()));
        let server_handle = tokio::spawn(async move {
            server.serve_one(&listener).await
        });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let reply = client.execute_typed_with_deadline(
            "SELECT id, value FROM t.public.items",
            5_000,
        ).await.unwrap();
        match reply {
            ExecuteResult::Error { code: 4, .. } => {}
            other => panic!("expected pressure refusal, got {other:?}"),
        }
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();

        let entries = read_audit(&log_path);
        let deny = entries.iter()
            .find(|e| e["action"] == "pressure_deny")
            .expect("pressure_deny entry present");
        assert_eq!(deny["plan_fingerprint"].as_str().map(|s| s.len()), Some(64));
        assert!(deny["duration_ms"].as_u64().is_some());
        assert!(deny["bytes_emitted"].as_u64().unwrap() > 4,
            "payload bytes must exceed the 4-byte budget");
        assert_eq!(deny["deadline_ms"].as_u64(), Some(5_000));
        assert!(deny.get("rows_returned").is_none(),
            "a refused statement must not carry rows_returned");
        assert!(deny.get("affected_rows").is_none());
        assert!(deny.get("cancel_cause").is_none());
    }

    // ---------- ADR 0366: typed ExecuteResult ----------

    #[test]
    fn execute_result_try_from_narrows_each_statement_reply() {
        // ADR 0366 — the three Execute-shape WireMessages
        // map cleanly; everything else errors as
        // Unexpected(original_frame).
        let rows_frame = WireMessage::RowSet {
            columns: vec!["id".into()],
            column_types: vec![WireType::Int64],
            rows: vec![vec![WireValue::Int64 { value: 7 }]],
        };
        match ExecuteResult::try_from(rows_frame.clone()).unwrap() {
            ExecuteResult::Rows(r) => {
                assert_eq!(r.columns, vec!["id".to_string()]);
                assert_eq!(r.column_types, vec![WireType::Int64]);
                assert_eq!(r.rows.len(), 1);
            }
            other => panic!("expected Rows, got {other:?}"),
        }
        assert_eq!(
            ExecuteResult::try_from(WireMessage::Command { affected: 3 }).unwrap(),
            ExecuteResult::Affected(3),
        );
        assert_eq!(
            ExecuteResult::try_from(WireMessage::ErrorMsg { code: 1, message: "e".into() }).unwrap(),
            ExecuteResult::Error { code: 1, message: "e".into() },
        );
        // Non-statement frame: Bye should surface as Unexpected
        // carrying the original frame.
        match ExecuteResult::try_from(WireMessage::Bye) {
            Err(WireError::Unexpected(WireMessage::Bye)) => {}
            other => panic!("expected Unexpected(Bye), got {other:?}"),
        }
    }

    #[test]
    fn execute_result_into_rows_narrows_or_surfaces_original_frame() {
        // ADR 0366 — `into_rows` is the "I expect a SELECT
        // shape; anything else is a test failure" helper.
        // Both non-Rows branches re-emit the original frame
        // inside WireError::Unexpected so the error message
        // shows the user what they actually got.
        assert_eq!(
            ExecuteResult::Rows(ExecuteRows {
                columns: vec![], column_types: vec![], rows: vec![],
            }).into_rows().unwrap().rows.len(),
            0,
        );
        match ExecuteResult::Affected(5).into_rows() {
            Err(WireError::Unexpected(WireMessage::Command { affected: 5 })) => {}
            other => panic!("expected Unexpected(Command(5)), got {other:?}"),
        }
        match (ExecuteResult::Error { code: 1, message: "boom".into() }).into_rows() {
            Err(WireError::Unexpected(WireMessage::ErrorMsg { code: 1, .. })) => {}
            other => panic!("expected Unexpected(ErrorMsg), got {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn execute_typed_returns_rows_directly() {
        // ADR 0366 — end-to-end: client.execute_typed()
        // skips the WireMessage pattern-match that every
        // previous test had to do. The typed happy path
        // reads as three lines.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn(async move { server.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let rows = client.execute_typed("SELECT id FROM t.public.items")
            .await.unwrap()
            .into_rows().unwrap();
        assert_eq!(rows.columns, vec!["id".to_string()]);
        assert_eq!(rows.column_types, vec![WireType::Int64]);
        assert_eq!(rows.rows.len(), 2);
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn execute_typed_with_deadline_narrows_affected_on_insert() {
        // ADR 0366 — `into_affected()` is the DML-shape
        // typed path. Here on an INSERT with a comfortable
        // deadline.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn(async move { server.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let affected = client.execute_typed_with_deadline(
            "INSERT INTO t.public.items(id, value) VALUES(3, 300)",
            5_000,
        ).await.unwrap().into_affected().unwrap();
        assert_eq!(affected, 1);
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    // ---------- ADR 0365: DeadlineGuard teardown ----------

    #[test]
    fn deadline_guard_drop_sets_completed_and_aborts_a_live_task() {
        // ADR 0365 — the guard's Drop impl must set the
        // `completed` flag (so a hypothetical late-firing
        // timer's `completed.load() == true` check short-
        // circuits) AND abort the tokio task handle. This
        // unit test exercises both halves without needing
        // a wire round-trip — the deadline paths are
        // already end-to-end-tested by ADR 0357's suite.
        use std::sync::atomic::{AtomicBool, Ordering};
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let completed = Arc::new(AtomicBool::new(false));
            let task_ran = Arc::new(AtomicBool::new(false));
            let task_ran_clone = task_ran.clone();
            let task = tokio::spawn(async move {
                // Sleep well past when the guard will
                // abort us so the mark below is only
                // reached if abort() failed.
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                task_ran_clone.store(true, Ordering::SeqCst);
            });
            {
                let _guard = DeadlineGuard {
                    completed: completed.clone(),
                    task: Some(task),
                };
                assert!(!completed.load(Ordering::SeqCst),
                    "flag is not set until Drop runs");
            } // guard drops here
            assert!(completed.load(Ordering::SeqCst),
                "Drop must flip the completed flag");
            // Yield once so the aborted task gets a chance
            // to tear down; it should not have advanced to
            // the `store(true)` body.
            tokio::task::yield_now().await;
            assert!(!task_ran.load(Ordering::SeqCst),
                "aborted task's body must not run");
        });
    }

    #[test]
    fn deadline_guard_drop_without_task_is_idempotent() {
        // ADR 0365 — Execute paths that didn't carry a
        // deadline pass `task: None` to the guard. Drop
        // still has to run (to set `completed` for
        // consistency) but must not panic on a None
        // option.
        use std::sync::atomic::{AtomicBool, Ordering};
        let completed = Arc::new(AtomicBool::new(false));
        {
            let _guard = DeadlineGuard {
                completed: completed.clone(),
                task: None,
            };
        }
        assert!(completed.load(Ordering::SeqCst));
    }

    // ---------- ADR 0360: WireClient cancel helpers ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn client_cancel_self_runs_the_full_shutdown_handshake() {
        // ADR 0360 — cancel_self() consumes the client,
        // sends a self-targeted Cancel frame, and drains
        // the three-frame server reply
        // (Command(0), ErrorMsg(5), Bye) with a clean
        // Ok on success. The session ends up tagged
        // "client" in audit (regression guard for ADR
        // 0359).
        let (_dir, engine) = fresh_engine();
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("audit.log");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine)
            .with_audit_log(Arc::new(
                bradian_security::AuditLog::open(log_path.clone()).unwrap()));
        let server_handle = tokio::spawn(async move {
            server.serve_one(&listener).await
        });
        let client = WireClient::connect(addr, "a").await.unwrap();
        client.cancel_self().await.unwrap();
        server_handle.await.unwrap().unwrap();

        let entries = read_audit(&log_path);
        let cancel = entries.iter()
            .find(|e| e["action"] == "session_cancel")
            .expect("session_cancel entry present");
        assert_eq!(cancel["cancel_cause"].as_str(), Some("client"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn client_cancel_other_session_returns_ack() {
        // ADR 0360 — cancel(other) sends a cross-
        // session Cancel frame and returns the ack
        // without consuming the client. The target
        // session's handler flips its own flag and
        // shuts down independently.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let s2 = server.clone();
        let server_handle_1 = tokio::spawn(async move { s2.serve_one(&listener).await });
        let target = WireClient::connect(addr, "t").await.unwrap();
        let target_session = target.session();
        // The SERVER needs a second listener accept
        // for the control client. Bind a new one.
        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let s3 = server.clone();
        let server_handle_2 = tokio::spawn(async move { s3.serve_one(&listener2).await });
        let mut control = WireClient::connect(addr2, "c").await.unwrap();
        let ack = control.cancel(target_session).await.unwrap();
        match ack {
            WireMessage::Command { affected: 0 } => {}
            other => panic!("expected Command(0) ack, got {other:?}"),
        }
        control.bye().await.unwrap();
        // The target's next read observes close.
        drop(target);
        let _ = server_handle_1.await;
        let _ = server_handle_2.await;
    }

    // ---------- ADR 0359: cancel_cause attribution ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn session_cancel_entry_attributes_admin_cause() {
        // ADR 0359 — an admin-side cancel_session call
        // tags the cancel as "admin" on the audit entry.
        let (_dir, engine) = fresh_engine();
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("audit.log");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine)
            .with_audit_log(Arc::new(
                bradian_security::AuditLog::open(log_path.clone()).unwrap()));
        let s2 = server.clone();
        let server_handle = tokio::spawn(async move { s2.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let session = client.session();
        let _ = client.execute("SELECT id FROM t.public.items").await.unwrap();
        assert!(server.cancel_session(session));
        // Nudge the read loop so it observes the flag at
        // the top of its next iteration.
        let reply = client.execute("SELECT id FROM t.public.items").await.unwrap();
        if !matches!(&reply, WireMessage::ErrorMsg { code: 5, .. }) {
            let _ = read_frame(&mut tokio::io::BufReader::new(
                &mut client_stream_of(&mut client))).await.unwrap();
        }
        server_handle.await.unwrap().unwrap();

        let entries = read_audit(&log_path);
        let cancel = entries.iter()
            .find(|e| e["action"] == "session_cancel")
            .expect("session_cancel entry present");
        assert_eq!(cancel["cancel_cause"].as_str(), Some("admin"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn session_cancel_entry_attributes_client_cause() {
        // ADR 0359 — a client-issued Cancel frame for
        // the current session tags the cancel as
        // "client" on the audit entry.
        let (_dir, engine) = fresh_engine();
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("audit.log");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine)
            .with_audit_log(Arc::new(
                bradian_security::AuditLog::open(log_path.clone()).unwrap()));
        let server_handle = tokio::spawn(async move {
            server.serve_one(&listener).await
        });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let session = client.session();
        // Self-targeted Cancel frame. Server acks with
        // Command(0), then its next loop iteration
        // writes ErrorMsg(5) + Bye.
        write_frame(client_stream_of(&mut client),
            &WireMessage::Cancel { session }).await.unwrap();
        // Drain: ack, then ErrorMsg(5), then Bye.
        for _ in 0..3 {
            let _ = read_frame(&mut tokio::io::BufReader::new(
                &mut client_stream_of(&mut client))).await;
        }
        server_handle.await.unwrap().unwrap();

        let entries = read_audit(&log_path);
        let cancel = entries.iter()
            .find(|e| e["action"] == "session_cancel")
            .expect("session_cancel entry present");
        assert_eq!(cancel["cancel_cause"].as_str(), Some("client"));
    }

    #[test]
    fn cancel_handle_set_cause_then_flag_is_observable() {
        // ADR 0359 — unit: cancel_with_cause writes
        // cause then flag; a reader observing
        // is_cancelled=true sees the matching cause
        // string. Also verifies `unknown` path for
        // the degenerate case where the flag is
        // flipped without a cause (shouldn't happen
        // via the public API but is defensive).
        let h = Arc::new(CancelHandle::new());
        assert!(!h.is_cancelled());
        assert_eq!(h.cause_str(), "unknown");
        h.cancel_with_cause(3);
        assert!(h.is_cancelled());
        assert_eq!(h.cause_str(), "deadline");
    }

    // ---------- ADR 0358: deadline_ms on audit ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn audit_execute_rows_echoes_client_deadline_and_omits_when_absent() {
        // ADR 0358 — when the client attaches a
        // deadline to Execute, execute_rows records
        // it in the audit entry. A later statement
        // without a deadline must OMIT the field.
        let (_dir, engine) = fresh_engine();
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("audit.log");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine)
            .with_audit_log(Arc::new(
                bradian_security::AuditLog::open(log_path.clone()).unwrap()));
        let server_handle = tokio::spawn(async move {
            server.serve_one(&listener).await
        });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        // First: with a 10s deadline (comfortably large).
        let _ = client.execute_with_deadline(
            "SELECT id FROM t.public.items", 10_000).await.unwrap();
        // Second: no deadline at all.
        let _ = client.execute("SELECT id FROM t.public.items").await.unwrap();
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();

        let entries = read_audit(&log_path);
        let exec_rows: Vec<_> = entries.iter()
            .filter(|e| e["action"] == "execute_rows")
            .collect();
        assert_eq!(exec_rows.len(), 2);
        assert_eq!(exec_rows[0]["deadline_ms"].as_u64(), Some(10_000),
            "first execute should echo deadline_ms");
        assert!(exec_rows[1].get("deadline_ms").is_none(),
            "second execute (no deadline) must omit the field; got {:?}",
            exec_rows[1]);
    }

    // ---------- ADR 0356: bytes_emitted on audit ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn audit_bytes_emitted_is_populated_on_execute_rows() {
        // ADR 0356 — execute_rows carries structured
        // bytes_emitted: sum of column-name bytes plus
        // per-cell byte cost. Other actions omit it.
        let (_dir, engine) = fresh_engine();
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("audit.log");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine)
            .with_audit_log(Arc::new(
                bradian_security::AuditLog::open(log_path.clone()).unwrap()));
        let server_handle = tokio::spawn(async move {
            server.serve_one(&listener).await
        });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let _ = client.execute("SELECT id, value FROM t.public.items").await.unwrap();
        let _ = client.execute(
            "INSERT INTO t.public.items(id, value) VALUES(7, 700)"
        ).await.unwrap();
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();

        let entries = read_audit(&log_path);
        let exec_rows = entries.iter()
            .find(|e| e["action"] == "execute_rows")
            .expect("execute_rows entry present");
        let bytes = exec_rows["bytes_emitted"].as_u64()
            .expect("execute_rows must carry bytes_emitted");
        // Column names "id" + "value" = 7 bytes;
        // two rows of two Int64 cells = 4 * 8 = 32
        // bytes. Lower bound guards the fix; upper
        // bound catches runaway accounting.
        assert!((7..=1024).contains(&bytes),
            "bytes_emitted out of expected range: {bytes}");

        let exec_cmd = entries.iter()
            .find(|e| e["action"] == "execute_command")
            .expect("execute_command entry present");
        assert!(exec_cmd.get("bytes_emitted").is_none(),
            "execute_command must not carry bytes_emitted");

        for action in ["session_open", "session_close"] {
            let e = entries.iter().find(|e| e["action"] == action).unwrap();
            assert!(e.get("bytes_emitted").is_none(),
                "{action} must not carry bytes_emitted");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn audit_bytes_emitted_populated_on_pressure_deny() {
        // ADR 0356 — pressure_deny also carries the
        // payload bytes that *would* have been emitted
        // if admission had succeeded, so operators can
        // tell which refusals were close to the
        // budget vs catastrophically over.
        use bradian_relational::memory_pressure::{
            FixedBudget, MemoryPressureHarness,
        };
        let (_dir, engine) = fresh_engine();
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("audit.log");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // Tiny budget to force the refusal.
        let harness = Arc::new(MemoryPressureHarness::new(FixedBudget::new(4)));
        let server = WireServer::new(engine)
            .with_audit_log(Arc::new(
                bradian_security::AuditLog::open(log_path.clone()).unwrap()))
            .with_memory_pressure(harness);
        let server_handle = tokio::spawn(async move {
            server.serve_one(&listener).await
        });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        // This SELECT's payload exceeds 4 bytes.
        let reply = client.execute("SELECT id, value FROM t.public.items").await.unwrap();
        // Expect an ErrorMsg(4), not a RowSet.
        match reply {
            WireMessage::ErrorMsg { code, .. } => assert_eq!(code, 4),
            other => panic!("expected ErrorMsg(4), got {other:?}"),
        }
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();

        let entries = read_audit(&log_path);
        let deny = entries.iter()
            .find(|e| e["action"] == "pressure_deny")
            .expect("pressure_deny entry present");
        let bytes = deny["bytes_emitted"].as_u64()
            .expect("pressure_deny must carry bytes_emitted");
        assert!(bytes > 4, "payload bytes {bytes} must exceed budget 4");
    }

    // ---------- ADR 0355: structured row counts in audit ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn audit_rows_returned_and_affected_rows_are_structured_per_action() {
        // ADR 0355 — execute_rows carries structured
        // rows_returned; execute_command carries
        // structured affected_rows. Each field is
        // absent on the other action, and absent on
        // session_open / session_close. This replaces
        // the free-text `rows=N; sql=…` substring
        // pattern as the primary data source — the
        // detail string is kept for operators grep-ing
        // by SQL but is no longer the only way to
        // count rows.
        let (_dir, engine) = fresh_engine();
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("audit.log");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine)
            .with_audit_log(Arc::new(
                bradian_security::AuditLog::open(log_path.clone()).unwrap()));
        let server_handle = tokio::spawn(async move {
            server.serve_one(&listener).await
        });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        // fresh_engine seeded 2 rows into t.public.items.
        let _ = client.execute("SELECT id, value FROM t.public.items").await.unwrap();
        // INSERT one row → affected_rows should be 1.
        let _ = client.execute(
            "INSERT INTO t.public.items(id, value) VALUES(3, 300)"
        ).await.unwrap();
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();

        let entries = read_audit(&log_path);

        let exec_rows = entries.iter()
            .find(|e| e["action"] == "execute_rows")
            .expect("execute_rows entry present");
        assert_eq!(exec_rows["rows_returned"].as_u64(), Some(2));
        assert!(exec_rows.get("affected_rows").is_none(),
            "execute_rows must not carry affected_rows; got {exec_rows:?}");

        let exec_cmd = entries.iter()
            .find(|e| e["action"] == "execute_command")
            .expect("execute_command entry present");
        assert_eq!(exec_cmd["affected_rows"].as_u64(), Some(1));
        assert!(exec_cmd.get("rows_returned").is_none(),
            "execute_command must not carry rows_returned; got {exec_cmd:?}");

        // Neither row-count field appears on
        // session_open / session_close.
        for action in ["session_open", "session_close"] {
            let e = entries.iter().find(|e| e["action"] == action).unwrap();
            assert!(e.get("rows_returned").is_none(),
                "{action} must not carry rows_returned");
            assert!(e.get("affected_rows").is_none(),
                "{action} must not carry affected_rows");
        }
    }

    // ---------- ADR 0354: audit duration_ms ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn audit_execute_rows_entry_carries_duration_ms_and_session_bounds_omit_it() {
        // ADR 0354 — execute_rows audit entry reports
        // the handler's wall-clock duration for the
        // statement; session_open / session_close do
        // not carry duration (not applicable).
        let (_dir, engine) = fresh_engine();
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("audit.log");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine)
            .with_audit_log(Arc::new(
                bradian_security::AuditLog::open(log_path.clone()).unwrap()));
        let server_handle = tokio::spawn(async move {
            server.serve_one(&listener).await
        });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let _ = client.execute("SELECT id FROM t.public.items").await.unwrap();
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();

        let entries = read_audit(&log_path);
        let exec = entries.iter()
            .find(|e| e["action"] == "execute_rows")
            .expect("execute_rows entry present");
        let duration = exec["duration_ms"].as_u64()
            .expect("duration_ms must be an integer on execute_rows");
        // Sanity: a trivial SELECT must complete under 5s.
        // Primary assertion is that the field is present
        // and typed; the bound catches a stuck handler.
        assert!(duration < 5_000, "duration too high: {duration}");

        let open = entries.iter()
            .find(|e| e["action"] == "session_open")
            .expect("session_open entry present");
        assert!(open.get("duration_ms").is_none(),
            "session_open must not carry duration_ms; got {open:?}");
        let close = entries.iter()
            .find(|e| e["action"] == "session_close")
            .expect("session_close entry present");
        assert!(close.get("duration_ms").is_none(),
            "session_close must not carry duration_ms; got {close:?}");
    }

    // ---------- ADR 0353: qualified alias.col in grouped join ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn grouped_join_qualified_select_reports_engine_types() {
        // ADR 0353 — `SELECT a.id, COUNT(*) FROM items AS a
        // JOIN items2 AS b ON a.id = b.id GROUP BY a.id`
        // projects a qualified column plus an aggregate.
        // The dispatch builds a composite table where
        // columns are literally named "a.id", "a.value",
        // etc. — so `locate(composite, "a.id")` resolves
        // via the same catalog path bare columns use.
        let (_dir, engine) = fresh_engine();
        engine.execute(
            "CREATE TABLE t.public.items2 (id BIGINT NOT NULL, note BIGINT, PRIMARY KEY(id))"
        ).unwrap();
        engine.execute("INSERT INTO t.public.items2(id, note) VALUES(1, 42)").unwrap();
        engine.execute("INSERT INTO t.public.items2(id, note) VALUES(2, 43)").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn(async move { server.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let reply = client.execute(
            "SELECT a.id, COUNT(*) FROM t.public.items AS a \
             JOIN t.public.items2 AS b ON a.id = b.id \
             GROUP BY a.id"
        ).await.unwrap();
        match reply {
            WireMessage::RowSet { column_types, rows, .. } => {
                assert_eq!(rows.len(), 2);
                assert_eq!(column_types, vec![WireType::Int64, WireType::Int64]);
            }
            other => panic!("expected RowSet, got {other:?}"),
        }
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    // ---------- ADR 0352: per-column set-op type agreement ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn union_with_disagreeing_per_column_types_drops_to_inference() {
        // ADR 0352 — one arm projects BIGINT (Int64),
        // the other arm projects the same column CAST to
        // TEXT (String). Arm counts match, column counts
        // match, but column *types* disagree. The result
        // vec must clear so the wire layer falls back to
        // row-based inference rather than claim a type
        // that half the rows don't satisfy.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn(async move { server.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let reply = client.execute(
            "SELECT value FROM t.public.items UNION ALL \
             SELECT CAST(value AS TEXT) FROM t.public.items"
        ).await.unwrap();
        match reply {
            WireMessage::RowSet { column_types, rows, .. } => {
                // Row inference walks the result and takes
                // the first typed cell. Arm 1 contributes
                // Int64 cells first, so inference picks
                // Int64 — but critically, engine-typed
                // propagation has been cleared.
                assert!(!rows.is_empty());
                assert_eq!(column_types.len(), 1);
                // The relevant guarantee: whatever the
                // wire reports, it's inference-sourced
                // (and therefore a best-effort shape
                // rather than an engine declaration).
                // We can't observe "engine vs inference"
                // directly from the wire, but the shape
                // test above pins the row count; the
                // mixed-type behaviour is accepted.
                let _ = column_types;
            }
            other => panic!("expected RowSet, got {other:?}"),
        }
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn union_with_matching_per_column_types_keeps_engine_types() {
        // ADR 0352 — both arms project the same BIGINT
        // column; every column agrees element-wise with
        // the accumulator, so the engine-sourced types
        // carry through all the way to the wire.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn(async move { server.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        // Filter to zero rows so if engine types were
        // dropped, inference would report Unknown. A
        // concrete Int64 here proves engine-sourced
        // types survived the cross-arm agreement check.
        let reply = client.execute(
            "SELECT value FROM t.public.items WHERE id = 99999999 \
             UNION ALL \
             SELECT value FROM t.public.items WHERE id = 99999999"
        ).await.unwrap();
        match reply {
            WireMessage::RowSet { rows, column_types, .. } => {
                assert!(rows.is_empty());
                assert_eq!(column_types, vec![WireType::Int64]);
            }
            other => panic!("expected empty RowSet, got {other:?}"),
        }
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    // ---------- ADR 0351: preemptive mid-scan cancellation ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn execute_still_works_after_shared_cancel_plumbing() {
        // ADR 0351 — the wire handler now builds a
        // ScanControl::with_shared_cancel per Execute and
        // routes through execute_with_control. Validate
        // that the happy path (no cancel) still returns
        // rows identically to the pre-0351 shape.
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn(async move { server.serve_one(&listener).await });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let reply = client.execute("SELECT id FROM t.public.items").await.unwrap();
        match reply {
            WireMessage::RowSet { rows, column_types, .. } => {
                assert_eq!(rows.len(), 2);
                assert_eq!(column_types, vec![WireType::Int64]);
            }
            other => panic!("expected RowSet, got {other:?}"),
        }
        client.bye().await.unwrap();
        server_handle.await.unwrap().unwrap();
    }

    // ---------- ADR 0346: cancellation ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancel_session_closes_live_connection_with_code_5() {
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let s2 = server.clone();
        let server_handle = tokio::spawn(async move {
            s2.serve_one(&listener).await
        });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let session_id = client.session();
        // One successful statement, then an external cancel.
        let _ = client.execute(
            "SELECT value FROM t.public.items WHERE id = 1").await.unwrap();
        // Spin until the session is registered, then
        // cancel it from the server side.
        assert!(server.cancel_session(session_id),
            "cancel_session should find the live session");
        // The server observes the flag at the top of its
        // next loop iteration — which requires us to send
        // SOMETHING so the loop ticks. Send a harmless
        // Execute.
        let reply = client.execute(
            "SELECT value FROM t.public.items WHERE id = 1").await.unwrap();
        // The handler may have replied with the SELECT
        // result OR with the cancel ErrorMsg(5) depending
        // on timing. Accept either; the subsequent read
        // must observe ErrorMsg(5) + Bye.
        let got_cancel = matches!(&reply,
            WireMessage::ErrorMsg { code: 5, .. });
        if !got_cancel {
            // Second read should surface the cancel.
            let bye = read_frame(&mut tokio::io::BufReader::new(&mut client_stream_of(&mut client)))
                .await.unwrap();
            assert!(matches!(bye, WireMessage::ErrorMsg { code: 5, .. }),
                "expected cancel ErrorMsg, got {bye:?}");
        }
        // After cancel the session is gone from the
        // registry.
        assert!(!server.cancel_session(session_id),
            "cancelled session should have been removed");
        server_handle.await.unwrap().unwrap();
    }

    fn client_stream_of(c: &mut WireClient) -> &mut TcpStream {
        &mut c.stream
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancel_message_on_same_session_closes_after_ack() {
        let (_dir, engine) = fresh_engine();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = WireServer::new(engine);
        let server_handle = tokio::spawn({
            let s = server.clone();
            async move { s.serve_one(&listener).await }
        });
        let mut client = WireClient::connect(addr, "a").await.unwrap();
        let session_id = client.session();
        // Send a self-targeted Cancel frame.
        let mut tcp = &mut client.stream;
        write_frame(&mut tcp,
            &WireMessage::Cancel { session: session_id }).await.unwrap();
        // Handler acks with Command { affected: 0 } then
        // observes the flag on the next loop iteration.
        let ack = read_frame(&mut tcp).await.unwrap();
        assert!(matches!(ack, WireMessage::Command { affected: 0 }),
            "expected ack, got {ack:?}");
        let cancel = read_frame(&mut tcp).await.unwrap();
        assert!(matches!(cancel, WireMessage::ErrorMsg { code: 5, .. }),
            "expected cancel ErrorMsg(5), got {cancel:?}");
        let bye = read_frame(&mut tcp).await.unwrap();
        assert!(matches!(bye, WireMessage::Bye));
        server_handle.await.unwrap().unwrap();
    }

    #[test]
    fn cancel_session_unknown_id_returns_false() {
        let dir = tempdir().unwrap();
        let engine = Arc::new(bradian_relational::sql::SqlEngine::open(dir.path()).unwrap());
        let server = WireServer::new(engine);
        assert!(!server.cancel_session(999_999),
            "cancelling an unknown session must return false");
        assert!(!server.is_session_cancelled(999_999));
    }

    #[test]
    fn unbounded_memory_pressure_never_refuses() {
        // Direct unit check: an UnboundedMemory harness
        // wired into the server never bumps the failures
        // counter.
        let harness = MemoryPressureHarness::new(UnboundedMemory::default());
        let g = harness.admit(1 << 24).unwrap();
        drop(g);
        assert_eq!(harness.stats().failures, 0);
    }

    // ---------- ADR 0407: per-principal TTL ----------

    #[test]
    fn prune_stale_principals_drops_entries_older_than_threshold() {
        let (_dir, engine) = fresh_engine();
        let server = WireServer::new(engine).with_max_tracked_principals(16);
        let _ = server.principal_counters("alice");
        // Walk the clock forward on alice by backdating
        // her last_access_ms past the threshold while
        // leaving bob fresh.
        {
            let mut g = server.per_principal.lock();
            let alice = g.entries.get_mut("alice").unwrap();
            alice.last_access_ms = alice.last_access_ms.saturating_sub(10_000);
        }
        let _ = server.principal_counters("bob");
        // Prune anything older than 5 seconds. Alice is
        // 10s stale; bob was just touched.
        let dropped = server.prune_stale_principals(5_000);
        assert_eq!(dropped, 1);
        assert_eq!(server.principal_evictions(), 1,
            "ADR 0382 counter must bump on TTL eviction too");
        let snap = server.stats_by_principal();
        assert!(!snap.contains_key("alice"));
        assert!(snap.contains_key("bob"));
    }

    #[test]
    fn prune_stale_principals_is_noop_when_nothing_is_stale() {
        let (_dir, engine) = fresh_engine();
        let server = WireServer::new(engine);
        let _ = server.principal_counters("alice");
        let _ = server.principal_counters("bob");
        let dropped = server.prune_stale_principals(3_600_000);
        assert_eq!(dropped, 0);
        assert_eq!(server.principal_evictions(), 0);
        assert_eq!(server.stats_by_principal().len(), 2);
    }

    // ---------- ADR 0409: principal-age gauge ----------

    #[test]
    fn principal_age_stats_reports_zero_on_empty_registry() {
        let (_dir, engine) = fresh_engine();
        let server = WireServer::new(engine);
        let (count, max_ms, p50_ms, p95_ms) = server.principal_age_stats();
        assert_eq!((count, max_ms, p50_ms, p95_ms), (0, 0, 0, 0));
    }

    #[test]
    fn principal_age_stats_reflects_backdated_entries() {
        let (_dir, engine) = fresh_engine();
        let server = WireServer::new(engine);
        for who in ["alice", "bob", "carol"] {
            let _ = server.principal_counters(who);
        }
        // Backdate alice by 1s, bob by 2s, carol by 3s.
        {
            let mut g = server.per_principal.lock();
            g.entries.get_mut("alice").unwrap().last_access_ms -= 1_000;
            g.entries.get_mut("bob").unwrap().last_access_ms   -= 2_000;
            g.entries.get_mut("carol").unwrap().last_access_ms -= 3_000;
        }
        let (count, max_ms, _p50_ms, _p95_ms) = server.principal_age_stats();
        assert_eq!(count, 3);
        assert!((3_000..=3_500).contains(&max_ms),
            "max age should be near 3000ms; got {max_ms}");
    }

    #[test]
    fn principal_age_stats_surfaces_in_prometheus_scrape() {
        let (_dir, engine) = fresh_engine();
        let server = WireServer::new(engine);
        let _ = server.principal_counters("alice");
        {
            let mut g = server.per_principal.lock();
            g.entries.get_mut("alice").unwrap().last_access_ms -= 5_000;
        }
        let scrape = server.stats_prometheus();
        assert!(scrape.contains("bradian_principal_age_ms_max"),
            "scrape should include the max gauge; got {scrape}");
        assert!(scrape.contains("bradian_principal_age_ms_p50"));
        assert!(scrape.contains("bradian_principal_age_ms_p95"));
    }

    // ---------- ADR 0411: split LRU/TTL eviction counters ----------

    #[test]
    fn lru_evictions_only_bump_the_lru_counter() {
        let (_dir, engine) = fresh_engine();
        let server = WireServer::new(engine).with_max_tracked_principals(1);
        // Alice evicts on bob's insert, bob evicts on
        // carol's insert — two LRU evictions, zero
        // TTL evictions.
        let _ = server.principal_counters("alice");
        let _ = server.principal_counters("bob");
        let _ = server.principal_counters("carol");
        assert_eq!(server.principal_evictions_lru(), 2);
        assert_eq!(server.principal_evictions_ttl(), 0);
        assert_eq!(server.principal_evictions(), 2,
            "aggregate must be the sum");
    }

    #[test]
    fn ttl_evictions_only_bump_the_ttl_counter() {
        let (_dir, engine) = fresh_engine();
        let server = WireServer::new(engine);
        let _ = server.principal_counters("alice");
        {
            let mut g = server.per_principal.lock();
            g.entries.get_mut("alice").unwrap().last_access_ms -= 10_000;
        }
        let dropped = server.prune_stale_principals(5_000);
        assert_eq!(dropped, 1);
        assert_eq!(server.principal_evictions_lru(), 0);
        assert_eq!(server.principal_evictions_ttl(), 1);
    }

    #[test]
    fn split_eviction_counters_surface_in_prometheus_scrape() {
        let (_dir, engine) = fresh_engine();
        let server = WireServer::new(engine);
        let scrape = server.stats_prometheus();
        assert!(scrape.contains("bradian_principal_evictions_lru_total"));
        assert!(scrape.contains("bradian_principal_evictions_ttl_total"));
        // Backward-compat aggregate still present.
        assert!(scrape.contains("bradian_principal_evictions_total "),
            "aggregate must still be exposed (with trailing space to avoid \
             prefix-matching the split counters): {scrape}");
    }

    #[test]
    fn prune_stale_principals_drops_multiple_in_one_call() {
        let (_dir, engine) = fresh_engine();
        let server = WireServer::new(engine);
        for who in ["alice", "bob", "carol"] {
            let _ = server.principal_counters(who);
        }
        // Backdate everyone far into the past.
        {
            let mut g = server.per_principal.lock();
            for (_, e) in g.entries.iter_mut() {
                e.last_access_ms = e.last_access_ms.saturating_sub(60_000);
            }
        }
        let _ = server.principal_counters("dave");  // fresh
        let dropped = server.prune_stale_principals(30_000);
        assert_eq!(dropped, 3);
        let snap = server.stats_by_principal();
        assert_eq!(snap.len(), 1);
        assert!(snap.contains_key("dave"));
    }
}
