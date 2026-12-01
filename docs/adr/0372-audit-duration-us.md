# ADR 0372 — Microsecond companion to `duration_ms`

## Status

Accepted. Closes the explicit ADR 0354 follow-up:

> **Microsecond precision.** Milliseconds match the
> existing `timestamp_ms` precision and keeps the JSONL
> readable; sub-ms measurements can be added in a
> follow-up if operators need them.

Operators debugging microbenchmarks, allocator stalls,
or tight-latency paths now get sub-ms resolution on every
Execute-path audit entry.

## Context

ADR 0354's `duration_ms` was the right default — it
matches the existing `timestamp_ms` field's precision and
keeps the JSONL short. But a 100 µs statement and a 900 µs
statement both report `duration_ms: 0` (or sometimes `1`
depending on where the interval rounds), which is useless
for the operators chasing those statements.

The `Instant::elapsed()` sample is already taken on every
Execute exit. It carries nanosecond precision; projecting
to `as_micros()` is free.

## Decision

Additive. Keep `duration_ms` unchanged for existing
dashboards; add a sibling `duration_us: Option<u64>` on
`AuditEntry`:

```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
pub duration_us: Option<u64>,
```

The wire handler's `elapsed_ms` closure gets a companion
`elapsed_us`:

```rust
let elapsed_ms = || Some(start.elapsed().as_millis() as u64);
let elapsed_us = || Some(start.elapsed().as_micros() as u64);
```

Both read from the same `Instant`. Every Execute-path
call site now writes both — five sites updated
mechanically via the `WireAuditFields` builder (ADR 0364)
so the pattern is `duration_ms: elapsed_ms(),
duration_us: elapsed_us(),`.

### Why additive, not replace

Operator dashboards that already query `.duration_ms`
keep working. A future release can deprecate the ms
field (the us value divided by 1000 reproduces it
exactly), but there's no reason to break anyone now.

### Per-entry cost

One more `u64` in the JSONL per Execute-path entry.
`"duration_us":12345,` is ~18 bytes vs the ~85-byte
already-shipped entries carrying plan_fingerprint and
detail. Rounding error in log size.

## Scope

**In scope:**
- `duration_us: Option<u64>` on `AuditEntry` with
  `#[serde(default, skip_serializing_if = "Option::is_none")]`.
- `duration_us` on `WireAuditFields`.
- `elapsed_us()` companion closure in the Execute
  arm.
- Five Execute-path call sites updated:
  `authz_deny`, `pressure_deny`, `execute_rows`,
  `execute_command`, `execute_error`.
- 2 new tests (100 wire tests total):
  1. `audit_execute_rows_carries_both_duration_ms_and_us`
     — both fields present; `us >= ms * 1000` and
     `us < (ms + 1) * 1000` proving they come from
     the same Instant sample.
  2. `audit_session_lifecycle_entries_still_omit_both_duration_fields`
     — regression guard: the new field doesn't
     accidentally land on `session_open` /
     `session_close`.

**Out of scope** (dedicated follow-ups):
- **Nanosecond precision.** `as_nanos()` would overflow
  `u64` for statements running longer than 213 years —
  not a practical concern, but a JSONL integer field
  that could confuse clients that assume ms is fine.
  No current operator asked for ns.
- **Per-phase breakdown.** The ADR 0354 "per-phase
  split" (parse / plan / scan / emit) is a separate,
  larger slice — it needs multiple `Instant` samples
  in the engine, not just at the Execute arm
  boundaries.
- **Deprecation of `duration_ms`.** Keep both for now;
  flip the deprecation attribute whenever downstream
  dashboards are confirmed migrated.

## Consequences

- Operators chasing sub-ms behaviour read
  `jq '.duration_us'` instead of trying to infer
  from a floor-rounded `duration_ms`.
- JSONL stays forward- and backward-compatible: old
  readers skip the unknown field; new readers
  tolerate its absence.
- 100 wire tests pass; workspace green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`.
