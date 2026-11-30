# ADR 0365 — `DeadlineGuard` collapses ADR 0357 teardown

## Status

Accepted. Closes the second §3 observation in
`REVIEW-ADR-0344-0361.md`:

> The deadline watcher's `completed.store(true)` then
> `h.abort()` is repeated at every Execute exit path
> (success, pressure deny, continue). A guard struct
> that handles both on drop would collapse that pattern
> the way `CancelGuard` already does for the registry.

## Context

ADR 0357 shipped the client-attached statement deadline.
Its correctness primitive was a two-step teardown at
every Execute exit:

```rust
completed.store(true, Ordering::SeqCst);
if let Some(h) = deadline_task { h.abort(); }
```

By the end of ADR 0359 this pattern was duplicated at
three sites inside the Execute arm: the RowSet continue,
the pressure_deny continue, and the fallthrough reply
write. A future exit path (new variant on `SqlResultSet`,
a new refusal branch, an inline `return`) would need the
author to remember both halves. ADR 0346's `CancelGuard`
had already shown the right shape — a Drop-based RAII
wrapper — for the sibling cancel-registry teardown.

## Decision

New wire-local `DeadlineGuard`:

```rust
struct DeadlineGuard {
    completed: Arc<AtomicBool>,
    task:      Option<tokio::task::JoinHandle<()>>,
}

impl Drop for DeadlineGuard {
    fn drop(&mut self) {
        self.completed.store(true, Ordering::SeqCst);
        if let Some(h) = self.task.take() { h.abort(); }
    }
}
```

Bound to the Execute arm's scope via
`let _deadline_guard = DeadlineGuard { … };` right after
the ADR 0357 deadline task is spawned. Any exit route —
`continue`, fallthrough, early `return`, panic unwind —
runs the same two steps in Drop. The three previous
hand-written teardown blocks are deleted.

### Why `Option<JoinHandle>`

`JoinHandle::abort()` consumes nothing but
`Drop::drop(&mut self)` gets `&mut`, not `self`.
`Option::take()` is the standard "move out of a
`&mut T`" idiom. Execute paths that don't have a
deadline pass `task: None` and Drop still runs the
`completed` store (harmless but keeps the semantics
consistent).

### `completed.store(true)` ordering

Writing `completed = true` before `task.abort()` is
important: the deadline task's inner check is
`if !completed.load(Ordering::SeqCst) { handle.cancel_with_cause(3); }`.
If the task has already woken from its sleep and is
between the load and the cancel call, `abort()` might
not fire in time — but the earlier `store(true)` means
the load sees `true` and the task short-circuits.

## Scope

**In scope:**
- `DeadlineGuard` struct + `Drop` impl.
- Three manual teardown blocks removed from the Execute
  arm (pressure_deny continue, RowSet continue,
  fallthrough reply write).
- 2 new unit tests (86 wire tests total):
  1. `deadline_guard_drop_sets_completed_and_aborts_a_live_task`
     — exercises both halves of Drop; proves the
     aborted task's body never runs even after a
     `yield_now`.
  2. `deadline_guard_drop_without_task_is_idempotent`
     — the no-deadline Execute paths pass `task: None`;
     Drop still runs the `completed` store without
     panicking.

**Out of scope:**
- **Converting `CancelGuard` into a Debug-derivable
  struct.** The existing `CancelGuard` and this new
  `DeadlineGuard` are both local Drop wrappers; no
  need to unify them. If a third such guard appears, a
  shared `DropGuard<F: FnOnce()>` primitive would be
  worth it.

## Consequences

- Three hand-coded teardown blocks → one RAII guard.
- Adding a new Execute exit path (unlikely but legal)
  can no longer forget the `completed.store(true)`
  half, which is the correctness-critical one.
- 86 wire tests pass; workspace green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`.
