# ADR 0392 — Full-matrix end-to-end integration test

## Status

Accepted. Closes top-10 gap-register item #4 — the
"no end-to-end test exercises the full matrix"
callout in `docs/implementation/REVIEW-ADR-0344-0361.md`
§3.

## Context

Four wire-level observability axes shipped
independently and had been individually tested, but
no test exercised all four at the same time:

- **Memory-pressure gate (ADR 0337)** — admission on
  every `RowSet` emission via
  `WireServer::with_memory_pressure(harness)`.
  Refusal replies `ErrorMsg { code: 4 }` and keeps
  the session alive.
- **Client deadline (ADR 0357 + 0365)** — every
  Execute-path audit entry echoes `deadline_ms`;
  deadline-triggered cancellation uses the same
  shared cancel flag as ADR 0351 admin-cancel and
  ADR 0346 client-cancel, with
  `cancel_cause="deadline"` on the final
  `session_cancel` audit entry.
- **Shared cancel flag (ADR 0351 + 0359)** — admin
  cancel over `WireServer::cancel_session(sid)`
  shares the per-session `CancelHandle` with the
  `ScanControl` of every Execute, so a mid-scan
  flip aborts the scan at the next row's `check()`.
- **Audit JSONL (ADRs 0339 + 0345 → 0373 → 0384)**
  — every outcome writes a typed `AuditEntry` with
  the appropriate action, `duration_us`,
  `rows_returned`, `bytes_emitted`, `bytes_by_type`,
  `cells_by_type`, `deadline_ms`, and (on
  cancellation) `cancel_cause`.

ADR 0390 shipped an admin-cancel e2e covering the
shared-cancel path. ADR 0391 shipped the multi-
principal registry test. ADR 0337 has its own
pressure-deny unit tests. Each ADR validated its
slice, but none proved that the four axes compose
correctly when stacked.

## Decision

Ship a new integration test file
`crates/bradian-serving/tests/full_matrix_e2e.rs`
with three scenarios, all gated by
`#[cfg(all(feature = "test-helpers", feature =
"cancellation-test-hooks"))]` so the same cargo
command exercises ADRs 0390 + 0391 + 0392 together.

### Three scenarios

- **`a_happy_path_all_four_axes_active_execute_rows_carries_every_field`**
  — 1 MiB budget, 10 000ms deadline, 1ms-per-row
  hook, audit log attached. 10-row SELECT succeeds.
  Assert the single `execute_rows` entry carries:
  `principal_id="alice"`, `rows_returned=10`,
  `bytes_emitted>0`, `deadline_ms=10000`,
  `duration_us>0`, `bytes_by_type.int64>0`,
  `cells_by_type.int64=20` (2 cols × 10 rows), no
  `cancel_cause`.
- **`b_pressure_deny_under_comfortable_deadline_keeps_session_alive`**
  — 64-byte budget (every admission fails),
  10 000ms deadline. Two consecutive Executes return
  `ErrorMsg(code=4)`; both `pressure_deny` audit
  entries still carry `deadline_ms`, the would-be
  `bytes_emitted`, and `bytes_by_type` + `cells_by_type`
  — the operator sees *what size got refused*.
  Session survives both denials (ADR 0337 §survivability).
- **`c_admin_cancel_overrides_deadline_and_pressure_and_audits_cause`**
  — comfortable 1 MiB budget, comfortable 10 000ms
  deadline, 20ms-per-row hook on 100 rows (~2 s
  scan). OS-thread calls
  `WireServer::cancel_session(sid)` at ~50ms.
  Assert: client receives ErrorMsg (code 1 or 5),
  `session_cancel` audit entry has
  `principal_id="carol"` and `cancel_cause="admin"`,
  no `pressure_deny` lands anywhere in this
  scenario, `session_open` always present.

### Why admin-cancel not deadline-fires

The honest finding documented in ADR 0390 — the ADR
0357 `tokio::spawn`'d deadline watcher does not
reliably fire while the handler worker is sync-
blocked in `execute_with_control` because tokio's
work-stealer cannot pull from a stuck LIFO slot —
still applies here. Scenario C deliberately uses
the admin-cancel path (an OS thread calling the
sync `cancel_session` method), which bypasses that
limitation and reliably proves the shared cancel
plumbing composes with memory-pressure + audit +
deadline-echo.

## Scope

**In scope:**
- One new integration test file with three
  scenarios.
- Reuse of existing `test-helpers` (ADR 0391) and
  `cancellation-test-hooks` (ADR 0390) features;
  no new feature flags.

**Out of scope — explicit follow-ups:**
- **Deadline-fires-during-sync-scan.** Same ADR 0390
  §Scope limitation; requires either
  `spawn_blocking` for scans or an OS-thread
  deadline mirror. Still open.
- **Three-way race (deadline + admin + pressure
  racing at the same time).** The current three
  scenarios cover each cause in isolation; proving
  the race-ordering guarantees (first-committer-
  wins on the `CancelHandle`) is a separate slice.
- **Large-dataset memory-pressure fault injection
  through the full matrix.** `FailAfterBytes`
  (ADR 0337 policy) would let us test the N-th-
  success-then-fail pattern under the full matrix.
  Out of scope; the current scenarios use the
  fixed-budget policy, which is enough to prove
  composition.
- **Cross-engine (DomainSqlEngine / MvccSqlEngine
  / HistorySqlEngine) full-matrix coverage.** The
  wire handler today routes only `SqlEngine`
  Execute; session-engine wiring remains the
  separate follow-up tracked by ADR 0351.

## Consequences

- Workspace-wide default build unchanged (feature
  off by default, zero-cost compile-outs).
- `cargo test -p bradian-serving --features
  "test-helpers cancellation-test-hooks" --test
  full_matrix_e2e --locked` runs 3 tests, all
  passing, in ~2 seconds.
- `cargo test --workspace --locked` (default
  features) remains fully green.
- Clippy clean under default,
  `test-helpers + cancellation-test-hooks`, and
  individual feature combinations.
- The gap register's #4 is honestly closed. The
  compose-correctness claim is now proven for
  three of the four combinations an operator can
  encounter; the fourth (deadline-fires-during-
  sync-scan) remains documented as a separate
  follow-up carried forward from ADR 0390.
