# ADR 0359 — Cancellation cause attribution

## Status

Accepted. Closes the second ADR 0358 follow-up:

> **`cancel_cause` on `session_cancel`.** Attributing
> the flipped flag to deadline vs admin
> (`cancel_session`) vs client (`Cancel` message)
> requires a second shared atomic so the deadline
> task, admin path, and client-message path can each
> tag their cause before flipping the bit. Separate
> slice because it touches ADR 0346 cancellation
> plumbing.

Every `session_cancel` audit entry now reports a
structured `cancel_cause: Option<String>` with one
of `"admin"`, `"client"`, `"deadline"`.

## Context

Three independent paths flip the per-session
cancellation flag (ADR 0346):

1. `WireServer::cancel_session(id)` — admin.
2. `WireMessage::Cancel { session }` arriving on the
   wire — client (self-targeted or cross-session).
3. The ADR 0357 deadline task firing after
   `deadline_ms` elapses — deadline.

Before this slice, the handler couldn't distinguish
them at audit time because the shared primitive was
a single `Arc<AtomicBool>`. An operator reading the
log for "which cancels were deadline-driven?" had no
structured way to query.

## Decision

Replace the registry value type with a `CancelHandle`
struct holding both `Arc<AtomicBool>` (flag) and
`Arc<AtomicU8>` (cause tag). The flag Arc is still
the one shared with `ScanControl::with_shared_cancel`
per ADR 0351 — the refactor is strictly additive.

```rust
pub(crate) struct CancelHandle {
    pub(crate) flag:  Arc<AtomicBool>,
    pub(crate) cause: Arc<AtomicU8>,
}

impl CancelHandle {
    /// Writers set cause THEN flip flag; SeqCst ordering
    /// ensures a reader that observes flag=true can load
    /// the cause value that was set before.
    pub(crate) fn cancel_with_cause(&self, cause: u8);
    pub(crate) fn is_cancelled(&self) -> bool;
    pub(crate) fn cause_str(&self) -> &'static str;
}
```

Cause encoding: `1 = admin`, `2 = client`,
`3 = deadline`, `0 = unknown` (defensive default).

Each cancellation path tags its cause:

| Path                                                 | Cause      |
|------------------------------------------------------|------------|
| `WireServer::cancel_session`                         | `admin`    |
| `WireMessage::Cancel` for the handling session       | `client`   |
| `WireMessage::Cancel` for another session (cross)    | `client`   |
| ADR 0357 deadline task's late-firing flip            | `deadline` |

A new crate-private
`cancel_session_with_cause(id, cause)` lets the
cross-session Cancel path tag "client" even though
it routes through the same registry lookup as the
admin path.

Reader (handler top-of-loop) calls
`handle.cause_str()` after observing `is_cancelled()
== true` and includes it in the `session_cancel`
audit entry's new `cancel_cause` field.

## Scope

**In scope:**
- `CancelHandle` struct replacing the raw
  `Arc<AtomicBool>` in the session registry.
- Three writer sites tagged with distinct causes
  before flipping the shared flag.
- `cancel_cause: Option<String>` field on
  `bradian_security::AuditEntry` with
  `skip_serializing_if` + `#[serde(default)]`.
- 3 new tests (82 wire tests total):
  1. `cancel_handle_set_cause_then_flag_is_observable`
     — unit: `cancel_with_cause(3)` produces
     `is_cancelled() == true` and
     `cause_str() == "deadline"`.
  2. `session_cancel_entry_attributes_admin_cause`
     — end-to-end: admin `cancel_session` →
     audit `cancel_cause == "admin"`.
  3. `session_cancel_entry_attributes_client_cause`
     — end-to-end: self-targeted `Cancel` frame →
     audit `cancel_cause == "client"`.

**Out of scope** (dedicated follow-up):
- **Deterministic deadline-cause integration test.**
  Testing that the deadline task's flip produces
  `cancel_cause == "deadline"` deterministically
  requires either a sleep-based SQL statement or a
  synthetic blocking scan — same harness the ADR
  0351 mid-scan test needs.

## Consequences

- An operator running
  `jq 'select(.action == "session_cancel") | .cancel_cause' audit.log | sort | uniq -c`
  gets a histogram of cancellation causes in
  deployment.
- The three cancellation paths remain independent —
  no shared mutex, just a two-atomic per-session
  handle.
- Workspace is green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`. 82 wire tests pass.
- Pre-existing `base_expression_bundle::cast_bad_target_rejected`
  failure remains unrelated.
