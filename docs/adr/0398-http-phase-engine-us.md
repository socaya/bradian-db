# ADR 0398 — `phase_engine_us` on the HTTP SQL bridge

## Status

Accepted. Partial closure of the ADR 0354 "Per-
phase duration breakdown" follow-up, scoped to
what can be observed WITHOUT instrumenting the
engine internals.

## Context

ADR 0354 flagged per-phase duration breakdown
(parse / plan / scan / emit) as a deferred
observability improvement. Operators reading
`/audit/tail` see a single `duration_us` that
wraps everything — they can't tell whether a slow
response is engine-bound (the scan itself is slow)
or transport-bound (the JSON encode of a huge
result set).

A true parse/plan/scan/emit split needs engine
instrumentation at every phase boundary.
`SqlEngine::execute_impl` runs through CTE,
IN-subquery, EXISTS-subquery, set-op split,
UNION-arm, and finally single-arm passes — none of
them have clean parse/plan/scan boundaries today.
That instrumentation is a separate engine ADR.

What we CAN measure today without touching the
engine: the wall-clock time INSIDE
`execute_with_control`, versus the time the HTTP
handler spent before/after it. That alone splits
the response-time budget into two useful halves.

## Decision

Add one field, `phase_engine_us: u64`, to:

- `AuditEntry` (optional, `None` on TCP wire path
  and `session_*` entries) — `bradian_security::AuditEntry`.
- `WireExecuteResponse::{RowSet, Command, ErrorMsg}`
  — required `u64`, zero when the error fired
  before the engine ran.
- `WireStreamFrame::{End, Command, Error}` — same
  shape as the execute variants.

Measurement: `let engine_start = Instant::now();`
immediately before `execute_with_control`, then
`let phase_engine_us = engine_start.elapsed()`
immediately after. The value is carried into the
response and the audit record on every path.

Computed values an operator cares about:

```text
phase_transport_us = duration_us - phase_engine_us
```

An operator seeing `duration_us: 450ms, phase_engine_us: 50ms`
knows the engine was cheap and the transport
(ADR 0356 byte accounting, ADR 0373/0384 per-type
breakdown, JSON serialization) dominated — pointing
them at ADR 0395 streaming or a smaller `limit`.
Conversely `duration_us: 450ms, phase_engine_us: 440ms`
is an engine-side problem; adjust the SQL or
indexes.

### UI

Query Workbench's row-set pane now shows the
total `duration_us` with a dotted-underline
tooltip:

```
engine 450 µs + handler/serialize 1.2 ms
```

Operators who care glance at the tooltip; those
who don't see the same pill they always did.

## Three new integration tests

Added to `crates/bradian-serving/tests/wire_execute_endpoint.rs`:

- `phase_engine_us_is_populated_and_strictly_less_than_duration_us`
  — asserts non-zero `phase_engine_us` on a
  `row_set` response, strictly `≤ duration_us`,
  AND audit entry carries the matching value.
- `phase_engine_us_also_populated_on_command_and_error`
  — same field on `command` (INSERT) and
  `error_msg` (unknown-column parse error) paths.
- Existing 11 execute + 7 stream tests continue
  to pass (the field is additive for them).

## Scope

**In scope:**
- One `AuditEntry` field (optional).
- One required field on three `WireExecuteResponse`
  variants + three `WireStreamFrame` variants.
- Timer insertion around every `execute_with_control`
  call in the HTTP bridge.
- UI tooltip on the row-set pane.
- Three integration tests.

**Out of scope — still-open follow-ups:**
- **Engine-level parse/plan/scan/emit split.**
  Needs instrumentation at `SqlEngine::execute_impl`'s
  pass boundaries. The ADR 0354 follow-up stays
  open; this slice is not a substitute.
- **TCP wire path phase_engine_us.** The TCP
  handler also calls `execute_with_control` — the
  same timer could be inserted there. Deferred
  because operators of the TCP path have different
  tooling (direct access to `stats_prometheus`);
  no acute pain point today.
- **Serialize-phase split.** Sub-splitting the
  transport half into `phase_serialize_us +
  phase_json_encode_us + phase_handler_setup_us`
  needs timers at each step. Deferred;
  `duration_us - phase_engine_us` is already the
  signal operators need.
- **Prometheus / OpenTelemetry phase histogram.**
  A proper phase metric with HDR buckets is
  tracked under the ADR 0374 HDR follow-up.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 13 tests
  (was 11), all passing.
- `cargo test -p bradian-serving --test
  wire_stream_endpoint --locked` runs 7 tests,
  all passing.
- `cargo test --workspace --locked` remains
  green; clippy clean.
- UI typecheck + 11 vitest smoke tests pass.
  Bundle unchanged (tooltip is title-attr, no
  new JS code paths).
- Operators now have an honest split between
  engine time and transport overhead on every
  HTTP SQL response and audit entry. True
  parse/plan/scan/emit remains tracked as a
  separate engine-instrumentation follow-up.
