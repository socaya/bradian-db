# ADR 0390 — End-to-end wire-level cancellation integration test

## Status

Accepted. Closes top-10 gap-register item #2 (the
end-to-end cancellation + deadline integration test
flagged by ADRs 0351 / 0357 / 0359 / 0362).

Also reports an honest finding about the tokio-task
scheduling interaction with sync-blocked workers that
limits what "end-to-end deadline" the Bradian wire
protocol can actually prove in a test.

## Context

ADR 0362 shipped a deterministic mid-scan
cancellation test, but only against the engine's
`SqlEngine::execute_with_control` boundary. The
shared follow-up across ADRs 0351 / 0357 / 0359 /
0362 asked for a test exercising the FULL wire path:

> TCP → Hello → Execute → RowSet-or-ErrorMsg →
> audit JSONL with cancel_cause attribution.

The wire handler creates a `ScanControl` per Execute
(ADR 0351) that shares its cancel flag with the
session's `CancelHandle` (ADR 0359). Three code paths
flip that flag:

- **Admin** — `WireServer::cancel_session(sid)`
  called by server-side code (ADR 0351, cause=1).
- **Client** — a `Cancel` wire message on any
  connection targeting session `sid` (ADR 0346,
  cause=2).
- **Deadline** — the ADR 0357 `DeadlineGuard`'s
  `tokio::spawn`'d watcher firing after
  `deadline_ms` elapses (cause=3).

All three converge on the same `ScanControl::check()`
loop, so proving any one path proves the cancel
plumbing end-to-end.

## Decision

Ship a new integration test file
`crates/bradian-serving/tests/deadline_cancellation_e2e.rs`
with three cases, gated by a new
`cancellation-test-hooks` feature on
`bradian-serving` that propagates the existing
bradian-relational feature:

- **Positive (admin-cancel):** 50-row seeded table
  with a per-row 20ms sleep row hook. An OS thread
  calls `WireServer::cancel_session(sid)` ~50ms after
  the Execute starts. Assertions: client sees
  `ErrorMsg(code=1|5)`; audit JSONL contains
  `session_cancel` with `cancel_cause="admin"`;
  session is torn down.
- **Negative (no cancel):** same slow scan, no
  canceller. Scan completes, `execute_rows` lands in
  audit with `rows_returned=10`, no entry carries
  `cancel_cause`.
- **Negative (comfortable deadline):** 10_000ms
  deadline on a 10-row scan. Completes normally;
  `execute_rows` echoes `deadline_ms=10_000` per
  ADR 0357; no `cancel_cause`.

To slow the scan deterministically, propagate the
`cancellation-test-hooks` feature up from
`bradian-relational` and expose a new
`WireServer::with_row_hook(mut self, hook)` builder
that installs the hook on every Execute's
`ScanControl`.

## The deadline-path finding

**The test deliberately does NOT use the
deadline-timer path to flip the flag.** Here's why:

The ADR 0357 `DeadlineGuard` spawns the watcher via
`tokio::spawn(async move { tokio::time::sleep(ms).await; … })`.
That task is queued on the handler worker's local
LIFO slot. The handler worker then IMMEDIATELY calls
`self.engine.execute_with_control(&sql, &control)` —
a synchronous function with no `.await` between the
spawn and the sync work. The worker blocks in sync
code; tokio's work-stealing scheduler does not pull
tasks out of the LIFO slot of a sync-blocked worker.

In production, scans are CPU-bound, not
sleep-bound, so the same interaction applies:
whether the deadline watcher ACTUALLY fires during a
long-running sync scan depends on how long the
handler worker can go between implicit scheduler
opportunities — in practice, zero opportunities,
because the scan path contains no `.await`.

Reproducing the finding explicitly:

```rust
// This fails — the canceller task never runs
// while the handler is sync-blocked in the scan:
let canceller = tokio::spawn(async move {
    tokio::time::sleep(Duration::from_millis(50)).await;
    s.cancel_session(sid);
});
```

```rust
// This succeeds — an OS thread is scheduled by
// the kernel, not by tokio's work-queue:
let canceller = std::thread::spawn(move || {
    std::thread::sleep(Duration::from_millis(50));
    s.cancel_session(sid);
});
```

The test uses the OS-thread pattern (and
`WireServer::cancel_session`, which is a sync
`&self` method that doesn't need a tokio context).
So the test reliably proves the **shared cancel
plumbing** works end-to-end. It does **not** prove
the deadline timer reliably fires during a long
sync-blocked scan — that's a real, separately-
trackable limitation.

## Scope

**In scope:**
- New `cancellation-test-hooks` cargo feature on
  `bradian-serving`, propagating
  `bradian-relational/cancellation-test-hooks`.
- New field + builder:
  `WireServer::row_hook: Option<Arc<dyn Fn(usize) +
  Send + Sync>>` plus `with_row_hook`. Gated by the
  feature; zero cost in production builds.
- One line of plumbing in the Execute arm's
  `ScanControl` setup to install the hook (also
  gated).
- Three integration tests as described above.

**Out of scope — explicit follow-ups:**
- **Deadline-timer-fires end-to-end.** Needs either
  (a) `tokio::task::spawn_blocking` for the scan so
  the handler worker yields back to tokio before
  the sync call, (b) a dedicated OS-thread deadline
  watcher mirror of the tokio watcher, or (c) sleep-
  based SQL (not in the G12 profile). All three
  are Gate 1 follow-ups; none is in this slice.
- **Client-side Cancel-message e2e.** Same tokio-
  scheduling limitation — the controller client is
  async and ends up on the same stuck LIFO slot
  pattern as the deadline. Needs the same remedies
  as above.
- **Audit `cancel_cause` on `execute_error`.** The
  wire handler's `execute_error` branch (ADR 0359)
  does not currently stamp `cancel_cause` even when
  the underlying `SqlError` was a cancellation;
  only the top-of-loop `session_cancel` entry
  carries the cause. Attributing it on
  `execute_error` too is a small, independent slice.
- **Statement-scoped vs session-scoped cancel.** The
  current wire handler tears down the session on
  cancel (ADR 0357 §teardown). ADR 0357 §Scope
  flagged "statement-scoped cancellation preserving
  the session" as a follow-up; still open.

## Consequences

- Workspace-wide default build unchanged (feature
  off by default, zero-cost compile-outs).
- `cargo test -p bradian-serving --features
  cancellation-test-hooks --test
  deadline_cancellation_e2e --locked` runs 3 tests,
  all passing, in under 1 second.
- `cargo test --workspace --locked` (default
  features) still fully green; clippy clean.
- The gap register's #2 is honestly closed at the
  "shared cancel plumbing works end-to-end"
  granularity — with the tokio-task-scheduling
  limitation explicitly recorded here for future
  work.
