# ADR 0361 — `WireServer::active_sessions()` enumeration

## Status

Accepted. Admin-visibility primitive. Before this
slice, callers could `cancel_session(id)` or
`is_session_cancelled(id)` but had no way to *list*
live session ids — session ids are assigned by an
atomic counter so there's nothing to guess from.

## Context

ADR 0360 shipped first-class client-side cancellation
helpers. The server side now needs the companion
primitive: given a running `WireServer`, which
sessions are alive right now?

This matters for admin tooling embedded in the same
process:

- "Cancel every session running longer than N
  minutes" needs to enumerate before deciding.
- "Report how many sessions are currently connected"
  for metrics.
- Integration tests that want to wait for session
  registration before issuing an admin cancel.

The underlying registry (the `cancellations: Mutex<HashMap<u64, Arc<CancelHandle>>>`
installed by ADR 0346 + 0359) already keyed by
session id — the enumeration is a one-line method,
but it has to go on the public surface.

## Decision

```rust
impl WireServer {
    /// ADR 0361 — enumerate currently-registered
    /// session ids in ascending order. Admin tooling
    /// calls this before `cancel_session` to decide
    /// which to target. Snapshot semantics: callers
    /// must tolerate `cancel_session` returning
    /// `false` as a normal race outcome.
    pub fn active_sessions(&self) -> Vec<u64>;
}
```

Implementation: lock the registry, copy keys into a
`Vec`, sort, release. Sorting is cheap at the sizes
we care about (admin-side tooling rarely enumerates
more than a handful of sessions). Ascending order
gives callers a stable iteration shape.

Snapshot semantics are documented: a session may
close between `active_sessions()` and the subsequent
`cancel_session(id)`. The existing `cancel_session`
return is `bool`, so callers already have the API
shape to handle "session gone" as a normal race.

## Scope

**In scope:**
- `WireServer::active_sessions(&self) -> Vec<u64>`.
- 1 new test (85 wire tests total):
  `active_sessions_lists_live_ids_and_drops_them_on_close`
  — enumerate before clients → empty; register
  two clients → list contains both in order; close
  one → list has just the survivor; close the
  other → empty again. Uses a bounded-spin wait
  loop (100 × 10ms) to handle scheduler races
  where the handler hasn't yet installed the
  session in the registry after `connect`.

**Out of scope** (dedicated follow-ups):
- **Per-session metadata.** An operator who wants
  session age, principal, or last-SQL-fingerprint
  per entry needs `session_info(id) -> SessionInfo`.
  Separate slice because it requires tracking
  per-session state beyond the cancel handle.
- **Observable registration hook.** The spin-wait in
  the test is a workaround for tokio scheduler
  races; an admission-level notification (or a
  version counter on the registry) would eliminate
  it. Not worth it yet.

## Consequences

- Admin tooling and integration tests get a
  first-class way to see which sessions are live.
- The underlying registry remains `pub(crate)`; only
  the enumeration API is exposed.
- Workspace is green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`. 85 wire tests pass.
- Pre-existing `base_expression_bundle::cast_bad_target_rejected`
  failure remains unrelated.
