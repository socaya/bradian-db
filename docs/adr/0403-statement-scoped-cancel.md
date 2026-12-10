# ADR 0403 — Statement-scoped cancel preserving the session

## Status

Accepted. Closes the "Statement-scoped vs session-
scoped cancel" follow-up from ADR 0357 §Scope.

## Context

ADR 0357 shipped client-attached statement
deadlines. §Scope flagged:

> **Statement-scoped cancellation without session
> termination.** Currently deadline-triggered
> timeout ends whole session; scoping to single
> statement requires separate per-statement cancel
> Arc.

A long-lived TCP wire client that sets a `deadline_ms`
on each Execute expects "if this one statement
exceeds the deadline, abort it and let me send the
next one." Today the session ends — the client has
to reconnect after every deadline miss. That's
fine for short-running scripts, bad for anything
resembling a REPL or a workload scheduler.

## Decision

The deadline cause (3) now triggers a
**statement-scoped** cancel. Admin (1) and client
(2) causes keep their ADR 0346 session-ending
semantics unchanged.

### `CancelHandle::reset()`

New method that clears both the flag and the
cause atom. Called by the top-of-loop when a
statement-scoped cancel is observed.

### Top-of-loop branch

The `handle_connection` loop's cancel check used
to be:

```rust
if cancel_flag.load() {
    write ErrorMsg(5) + Bye
    audit session_cancel
    return;  // close
}
```

Now:

```rust
if cancel_flag.load() {
    let cause = state.cancel.cause_str();
    if cause == "deadline" {
        // Statement-scoped: the exec_error branch
        // already notified the client. Reset and
        // keep reading.
        state.cancel.reset();
        audit statement_cancel { cancel_cause: "deadline" }
        continue;
    }
    // Session-scoped (admin / client):
    write ErrorMsg(5) + Bye
    audit session_cancel
    return;
}
```

### New audit action: `statement_cancel`

Carries `cancel_cause: "deadline"` and the usual
`target: "session={id}"`. Distinct from
`session_cancel` so operators can see which
statements got cut off without the session having
been admin-cancelled.

### Client view

- One Execute returns `ErrorMsg(1, "cancelled")`
  (via the exec_error branch) when the scan
  observed the flipped flag.
- The TCP stream stays open.
- A subsequent Execute runs normally.

### What still ends the session

- `WireServer::cancel_session(sid)` (cause=1
  admin) → `ErrorMsg(5)` + `Bye` + close.
- Peer `Cancel` message (cause=2 client) → same.
- EOF / write error / wire-decode error → same
  session-close paths as before.

## Test gate

`crates/bradian-serving/tests/deadline_cancellation_e2e.rs`
gains `statement_cancel_from_os_thread_lets_session_run_another_execute`.
Approach:

1. Spawn `serve_one`.
2. Connect a client.
3. Spawn an OS thread that calls a new test-only
   helper
   `WireServer::cancel_session_with_cause_for_test(sid, 3)`
   after ~50ms (feature-gated behind `test-helpers`).
   This simulates the ADR 0357 deadline watcher
   deterministically — the watcher's tokio task
   doesn't reliably fire under a sync-blocked
   worker (ADR 0390 §Scope).
4. Client's first Execute returns ErrorMsg (code
   1 or 5, both legal).
5. Client's SECOND Execute on the same connection
   succeeds with a real row-set.
6. Audit log contains `statement_cancel` with
   `cancel_cause: "deadline"` and NO
   `session_cancel`.

The existing ADR 0390 admin-cancel test
(`admin_cancel_fires_mid_scan_and_audits_cause_admin`)
continues to pass unchanged: admin-cause still
tears the session down.

## Scope

**In scope:**
- `CancelHandle::reset()`.
- One top-of-loop cause-dispatch branch.
- New `statement_cancel` audit action.
- Feature-gated
  `cancel_session_with_cause_for_test` helper.
- One new integration test.

**Out of scope — still-open follow-ups:**
- **HTTP-bridge equivalent.** `/api/wire/v1/execute`
  is already single-request-per-response; the
  session-preservation concern doesn't apply.
  `/api/wire/v1/stream` likewise completes one
  request per invocation.
- **Reactive deadline fires through sync-blocked
  worker.** Still a tokio-timer limitation (ADR
  0390 §Scope). Production scans that make
  periodic engine checkpoints hit the deadline;
  pathological sync-blocked scans may not. Not
  fixed here.
- **Preemptive cancellation for non-SELECT
  paths.** INSERT / UPDATE / DELETE still can't
  be cancelled mid-commit safely (ADR 0357
  §Scope). Deadline on a DML that has already
  started committing is a no-op.
- **`statement_cancel` cause attribution for
  non-deadline origins.** Today only `deadline`
  takes the statement-scoped path. If a future
  ADR adds a `Cancel` frame variant with
  statement scope, the branch extends to that
  cause.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --features
  "cancellation-test-hooks test-helpers" --test
  deadline_cancellation_e2e --locked` runs 4
  tests (was 3), all passing.
- `cargo test -p bradian-serving --lib` runs 128
  tests, all passing — no existing wire test
  breaks.
- `cargo test --workspace --locked` remains green
  modulo the pre-existing jwks timing flake.
- Clippy clean under default + both feature
  combinations.
- TCP wire clients can now use deadlines as a
  real-world backpressure tool without worrying
  about reconnection cost on every timeout.
