//! Append-only audit log. JSON Lines for operator ease.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;

use bradian_core::BradianResult;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

/// ADR 0373 — per-WireType breakdown of
/// `bytes_emitted`. Each field is the cumulative byte
/// cost of cells of that type in the Execute reply.
/// Fields default to zero and are skipped by serde when
/// zero, so a result set with only Int64 cells writes
/// just `"bytes_by_type":{"int64":24}`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BytesByType {
    #[serde(default, skip_serializing_if = "is_zero")]
    pub null:         u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub bool:         u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub int32:        u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub int64:        u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub decimal:      u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub string:       u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub timestamp_tz: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub uuid:         u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub json:         u64,
}

fn is_zero(n: &u64) -> bool { *n == 0 }

/// ADR 0384 — per-WireType cell COUNT breakdown of
/// an Execute reply. Shape mirrors `BytesByType`
/// exactly so operators can pair the two:
///
/// ```text
/// mean_bytes_per_cell = bytes_by_type.int64
///                     / cells_by_type.int64
/// ```
///
/// Zero-valued buckets omitted via the shared
/// `is_zero` helper.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CellsByType {
    #[serde(default, skip_serializing_if = "is_zero")]
    pub null:         u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub bool:         u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub int32:        u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub int64:        u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub decimal:      u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub string:       u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub timestamp_tz: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub uuid:         u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub json:         u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AuditEntry {
    pub timestamp_ms: i64,
    pub principal_id: String,
    pub action: String,
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// ADR 0354 — wall-clock milliseconds the wire
    /// handler spent processing this action. Present on
    /// Execute-path actions (`execute_rows`,
    /// `execute_command`, `execute_error`,
    /// `pressure_deny`, `authz_deny`); absent on
    /// `session_open` / `session_close` / `session_cancel`
    /// where the measurement doesn't apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// ADR 0372 — microsecond-precision companion to
    /// `duration_ms`. Populated from the same
    /// `Instant::elapsed()` sample; operators who need
    /// sub-millisecond resolution (microbenchmarks,
    /// allocator-stall debugging) read this field, while
    /// older dashboards that query `.duration_ms` keep
    /// working unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_us: Option<u64>,
    /// ADR 0355 — count of rows emitted by a SELECT.
    /// Present on `execute_rows`; absent on every other
    /// action (including `execute_command` which reports
    /// `affected_rows` instead).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows_returned: Option<u64>,
    /// ADR 0355 — count of rows affected by INSERT /
    /// UPDATE / DELETE. Present on `execute_command`;
    /// absent on every other action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affected_rows: Option<u64>,
    /// ADR 0356 — payload bytes the wire handler
    /// serialised for emission (sum of column-name
    /// bytes plus per-cell byte cost). Present on
    /// `execute_rows` and `pressure_deny` (the refusal
    /// case still knows the payload it was about to
    /// admit); absent on every other action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_emitted: Option<u64>,
    /// ADR 0373 — per-WireType breakdown of
    /// `bytes_emitted`. Present whenever `bytes_emitted`
    /// is populated. Operators chasing a big result set
    /// can see whether the cost sits in one giant Json
    /// cell or a million small Int64s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_by_type: Option<BytesByType>,
    /// ADR 0384 — cell COUNT breakdown by WireType.
    /// Present whenever `bytes_by_type` is populated
    /// (execute_rows + pressure_deny). Operators pair
    /// the two to compute mean cell size per type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cells_by_type: Option<CellsByType>,
    /// ADR 0358 — client-attached statement deadline
    /// (ADR 0357) echoed into audit so operators can
    /// spot near-miss timeouts by comparing
    /// `duration_ms` against `deadline_ms`. Present on
    /// Execute-path actions when the client set one;
    /// absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
    /// ADR 0359 — attribution of a cancellation.
    /// Present on `session_cancel` entries; one of
    /// `"admin"` (admin-side `WireServer::cancel_session`),
    /// `"client"` (incoming `WireMessage::Cancel` frame),
    /// `"deadline"` (ADR 0357 statement timeout fired).
    /// Absent on every other action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_cause: Option<String>,
    /// ADR 0416 — Subject DN OU component of the
    /// client's mTLS cert when the trusted-upstream
    /// header forwards one (ADR 0415 parser).
    /// Operators encode roles in OU
    /// (`OU=analysts`, `OU=ops`); exposing it in
    /// audit lets dashboards aggregate by role
    /// without needing to key on CN directly.
    /// Absent when no XFCC header was parsed or
    /// the Subject had no OU.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal_ou: Option<String>,
    /// ADR 0442 — ALL OU components of the
    /// Subject DN, preserving multi-value
    /// RDNs like
    /// `CN=alice,OU=analysts,OU=finance,OU=remote`.
    /// `principal_ou` continues to hold the
    /// FIRST OU (backward-compat); this field
    /// exposes the full set for dashboards
    /// wanting to aggregate across every
    /// department tag an operator attached to
    /// the cert. Empty when the Subject had
    /// zero OUs; skipped from JSON when empty
    /// so pre-0442 readers keep working.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub principal_ou_all: Vec<String>,
    /// ADR 0416 — SPIFFE URI (or any
    /// SubjectAltName URI) forwarded via the
    /// Envoy XFCC `URI=` key. Common Istio
    /// pattern: `spiffe://cluster.local/ns/db/sa/alice`.
    /// Absent when no URI was present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal_uri: Option<String>,
    /// ADR 0447 — every SAN URI extracted from
    /// the nginx-sibling `ssl-client-san-uri`
    /// header, in header order, after ADR 0446
    /// type-prefix stripping. `principal_uri`
    /// above still holds the FIRST entry
    /// (backward-compat). Mirrors
    /// `principal_ou_all` (ADR 0442): empty-vec
    /// serialization is skipped so pre-0447
    /// JSONL readers see no new field until a
    /// multi-SAN cert shows up. The XFCC path
    /// (ADR 0416) normalises to a one-element
    /// vec when a URI= is present so this
    /// field is the uniform cross-path handle.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub principal_sans: Vec<String>,
    /// ADR 0456 — every expected SPIFFE
    /// trust-domain prefix at the time of
    /// this rejection. Populated on
    /// `spiffe_rejected` / `spiffe_suppressed`
    /// entries only. Mirrors the ADR 0455
    /// human-readable `detail` as structured
    /// data so SIEM pipelines can filter by
    /// allow-listed zone without regexing
    /// the string. Empty-vec
    /// `skip_serializing_if` preserves
    /// backward-compat: entries that
    /// predate ADR 0456 or that come from
    /// non-SPIFFE paths serialize without
    /// the field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expected_prefixes: Vec<String>,
    /// ADR 0398 — microseconds the handler spent
    /// INSIDE `SqlEngine::execute_with_control`
    /// (parse + plan + scan + emit, lumped since
    /// the engine doesn't yet expose finer phase
    /// boundaries — that's a separate follow-up
    /// from ADR 0354). Present on HTTP-bridge
    /// Execute-path entries. `duration_us` is the
    /// total handler wall-clock; subtracting
    /// `phase_engine_us` yields the serialize +
    /// handler-setup overhead, which operators
    /// chasing "why is the response slow" can
    /// compare against the engine time to see which
    /// side dominates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase_engine_us: Option<u64>,
}

#[derive(Debug)]
pub struct AuditLog {
    path: PathBuf,
    lock: Mutex<()>,
}

impl AuditLog {
    pub fn open(path: PathBuf) -> BradianResult<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        Ok(Self {
            path,
            lock: Mutex::new(()),
        })
    }

    pub fn record(&self, entry: &AuditEntry) -> BradianResult<()> {
        let _g = self.lock.lock();
        let mut f = OpenOptions::new().create(true).append(true).open(&self.path)?;
        let line = serde_json::to_string(entry)?;
        f.write_all(line.as_bytes())?;
        f.write_all(b"\n")?;
        Ok(())
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn append_single_entry() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("audit.log");
        let log = AuditLog::open(path.clone()).unwrap();
        log.record(&AuditEntry {
            timestamp_ms: 1,
            principal_id: "alice".into(),
            action: "query".into(),
            target: "ds/p".into(),
            plan_fingerprint: Some("abc".into()),
            detail: None,
            duration_ms: None,
            duration_us: None,
            rows_returned: None,
            affected_rows: None,
            bytes_emitted: None,
            bytes_by_type: None,
            cells_by_type: None,
            deadline_ms: None,
            cancel_cause: None, phase_engine_us: None,
            principal_ou: None,
            principal_ou_all: Vec::new(),
            principal_uri: None,
            principal_sans: Vec::new(),
            expected_prefixes: Vec::new(),
        })
        .unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.ends_with(b"\n"));
        assert!(std::str::from_utf8(&bytes).unwrap().contains("alice"));
    }

    #[test]
    fn duration_ms_round_trips_present_and_absent() {
        // ADR 0354 — the new duration_ms field is
        // present when the handler measured it, absent
        // (and omitted from JSON) when it didn't apply.
        let dir = tempdir().unwrap();
        let path = dir.path().join("audit.log");
        let log = AuditLog::open(path.clone()).unwrap();
        log.record(&AuditEntry {
            timestamp_ms: 1,
            principal_id: "alice".into(),
            action: "execute_rows".into(),
            target: "t.public.items".into(),
            plan_fingerprint: Some("fp".into()),
            detail: None,
            duration_ms: Some(42),
            duration_us: None,
            rows_returned: None,
            affected_rows: None,
            bytes_emitted: None,
            bytes_by_type: None,
            cells_by_type: None,
            deadline_ms: None,
            cancel_cause: None, phase_engine_us: None,
            principal_ou: None,
            principal_ou_all: Vec::new(),
            principal_uri: None,
            principal_sans: Vec::new(),
            expected_prefixes: Vec::new(),
        }).unwrap();
        log.record(&AuditEntry {
            timestamp_ms: 2,
            principal_id: "alice".into(),
            action: "session_open".into(),
            target: "session=1".into(),
            plan_fingerprint: None,
            detail: None,
            duration_ms: None,
            duration_us: None,
            rows_returned: None,
            affected_rows: None,
            bytes_emitted: None,
            bytes_by_type: None,
            cells_by_type: None,
            deadline_ms: None,
            cancel_cause: None, phase_engine_us: None,
            principal_ou: None,
            principal_ou_all: Vec::new(),
            principal_uri: None,
            principal_sans: Vec::new(),
            expected_prefixes: Vec::new(),
        }).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("\"duration_ms\":42"), "line 0: {}", lines[0]);
        assert!(!lines[1].contains("duration_ms"), "line 1 should omit: {}", lines[1]);
        // Round-trip parse — serde_json tolerates both shapes.
        let a: AuditEntry = serde_json::from_str(lines[0]).unwrap();
        let b: AuditEntry = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(a.duration_ms, Some(42));
        assert_eq!(b.duration_ms, None);
    }

    #[test]
    fn row_count_fields_round_trip_structurally() {
        // ADR 0355 — rows_returned and affected_rows
        // are structured integer fields, each tied to
        // its own action (execute_rows vs
        // execute_command). Neither appears on the
        // other action's entry, and absent values are
        // omitted from the JSON entirely.
        let dir = tempdir().unwrap();
        let path = dir.path().join("audit.log");
        let log = AuditLog::open(path.clone()).unwrap();
        log.record(&AuditEntry {
            timestamp_ms: 1,
            principal_id: "alice".into(),
            action: "execute_rows".into(),
            target: "t.public.items".into(),
            plan_fingerprint: None,
            detail: None,
            duration_ms: Some(5),
            duration_us: None,
            rows_returned: Some(1234),
            affected_rows: None,
            bytes_emitted: None,
            bytes_by_type: None,
            cells_by_type: None,
            deadline_ms: None,
            cancel_cause: None, phase_engine_us: None,
            principal_ou: None,
            principal_ou_all: Vec::new(),
            principal_uri: None,
            principal_sans: Vec::new(),
            expected_prefixes: Vec::new(),
        }).unwrap();
        log.record(&AuditEntry {
            timestamp_ms: 2,
            principal_id: "alice".into(),
            action: "execute_command".into(),
            target: "t.public.items".into(),
            plan_fingerprint: None,
            detail: None,
            duration_ms: Some(3),
            duration_us: None,
            rows_returned: None,
            affected_rows: Some(7),
            bytes_emitted: None,
            bytes_by_type: None,
            cells_by_type: None,
            deadline_ms: None,
            cancel_cause: None, phase_engine_us: None,
            principal_ou: None,
            principal_ou_all: Vec::new(),
            principal_uri: None,
            principal_sans: Vec::new(),
            expected_prefixes: Vec::new(),
        }).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[0].contains("\"rows_returned\":1234"));
        assert!(!lines[0].contains("affected_rows"));
        assert!(lines[1].contains("\"affected_rows\":7"));
        assert!(!lines[1].contains("rows_returned"));
        // Round-trip.
        let a: AuditEntry = serde_json::from_str(lines[0]).unwrap();
        let b: AuditEntry = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(a.rows_returned, Some(1234));
        assert_eq!(a.affected_rows, None);
        assert_eq!(b.rows_returned, None);
        assert_eq!(b.affected_rows, Some(7));
    }
}
