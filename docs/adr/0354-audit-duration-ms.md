# ADR 0354 — Wall-clock duration on Execute-path audit entries

## Status

Accepted. Adds `duration_ms: Option<u64>` to
`bradian_security::AuditEntry` and populates it from the
wire handler so operators can grep slow queries from the
audit JSONL directly.

## Context

ADR 0339 shipped the audit log at the wire handler;
ADR 0345 added a BLAKE3 statement fingerprint field.
Neither carried timing. An operator who wants to find
the five slowest statements for a given principal has
to cross-reference the audit log against external
tracing data — which the current loopback-only
deployment doesn't have.

The wire handler already receives `Execute` and later
writes its reply through a single code path per outcome
(`execute_rows`, `execute_command`, `execute_error`,
`pressure_deny`, `authz_deny`). Stamping an
`Instant::now()` at the top of the Execute arm and
reading `elapsed()` at each audit_record call is the
natural place to source the measurement.

## Decision

Extend the shared `AuditEntry` struct with a new
optional field:

```rust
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
    /// handler spent processing this action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}
```

`skip_serializing_if` keeps the JSONL line compact when
duration isn't applicable; `#[serde(default)]` keeps
existing on-disk entries backward-compatible.

The wire handler's `audit_record(...)` method grows a
new `duration_ms: Option<u64>` parameter. All ten call
sites pass:

- `Some(elapsed)` for Execute-path actions
  (`authz_deny`, `pressure_deny`, `execute_rows`,
  `execute_command`, `execute_error`) where `elapsed`
  is the elapsed wall-clock from the top of the Execute
  arm.
- `None` for `session_open`, `session_cancel`, and the
  three `session_close` variants where no statement-
  level measurement exists.

## Scope

**In scope:**
- `duration_ms: Option<u64>` on `AuditEntry` with
  serde round-trip for both shapes.
- Wire-handler timing stamped per `Execute` and
  threaded through every Execute-path audit call.
- 2 new tests:
  1. `audit::tests::duration_ms_round_trips_present_and_absent`
     — present/absent entries both serialise and
     deserialise correctly; omitted field leaves no
     trace in JSON.
  2. `wire::tests::audit_execute_rows_entry_carries_duration_ms_and_session_bounds_omit_it`
     — end-to-end run: `execute_rows` carries a
     bounded (<5s) integer `duration_ms`;
     `session_open` and `session_close` omit the key
     entirely.

**Out of scope** (dedicated follow-ups):
- **Microsecond precision.** Milliseconds matches
  the existing `timestamp_ms` precision and keeps
  the JSONL readable; sub-ms measurements can be
  added in a follow-up if operators need them.
- **Breakdown by phase.** The current duration
  wraps the whole Execute: parse + plan + scan +
  emit. Per-phase splits (planner time vs scan time
  vs emit time) are a separate observability slice.
- **Memory-pressure-deny timing.** Currently the
  `pressure_deny` entry's duration captures the
  time from Execute start up to the refusal — which
  is correct but doesn't call out how long the
  actual execute took before refusal. The current
  shape is adequate.

## Consequences

- An operator running `jq '.duration_ms' audit.log |
  sort -n` sees a histogram of per-statement wall-
  clock times.
- JSONL on-disk format stays compatible — older
  readers ignore the unknown field; new readers
  tolerate its absence.
- Workspace is green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`. 74 wire tests pass.
- Pre-existing `base_expression_bundle::cast_bad_target_rejected`
  failure remains unrelated.
