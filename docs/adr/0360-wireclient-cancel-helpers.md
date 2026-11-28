# ADR 0360 — `WireClient` cancellation helpers

## Status

Accepted. First-class client-side helpers for ADR 0346
cancellation. Before this slice, a client that wanted
to send a `Cancel` frame had to reach into the module
internals to construct and write the `WireMessage::Cancel`
by hand.

## Context

ADRs 0346/0351/0357/0359 built out server-side
cancellation (cooperative flag, mid-scan preemption,
client-attached deadline, cause attribution). The
client half of the protocol never got the matching
helper — `WireClient` exposed `execute`,
`execute_with_deadline`, `bye`, and `session`, but no
`cancel`.

Users writing integration tests and admin tooling
have been emitting the raw `WireMessage::Cancel`
frame themselves. That works but:

1. It leaks an internal enum into user code.
2. The handshake is a fixed three-frame reply
   (ack, cancel notification, Bye), which nobody
   wants to drain by hand.
3. Cross-session cancellation and self-cancellation
   have different shutdown contracts — self-cancel
   consumes the client; cross-session leaves it
   alive.

## Decision

Two new `WireClient` methods:

```rust
/// Send a Cancel frame; return the ack. Cross-session use.
pub async fn cancel(&mut self, session: u64) -> WireResult<WireMessage>;

/// Cancel our own session and drain the full
/// handshake (ack, ErrorMsg(5), Bye). Consumes the
/// client.
pub async fn cancel_self(self) -> WireResult<()>;
```

`cancel(session)` is the thin wrapper — write the
frame, read one reply. Callers targeting their own
session can do the same but will see the three-frame
shutdown sequence on subsequent reads.

`cancel_self()` is the fully-drained form: it owns
the client and reads exactly three frames, returning
`Ok(())` on `Command(0) → ErrorMsg(code=5) → Bye`
(tolerating EOF on the final frame since the server
may already have closed the half). Any deviation
returns `WireError::Unexpected`.

## Scope

**In scope:**
- `WireClient::cancel(&mut self, session: u64)` for
  cross-session targeting (or self-targeting where
  the caller wants to drain manually).
- `WireClient::cancel_self(self)` for the full
  consume-and-drain shutdown.
- 2 new tests (84 wire tests total):
  1. `client_cancel_self_runs_the_full_shutdown_handshake`
     — a fresh client calls `cancel_self()`, the
     call returns `Ok`, and the audit entry records
     `cancel_cause == "client"` (ADR 0359
     regression guard).
  2. `client_cancel_other_session_returns_ack` — a
     second control client calls
     `cancel(target_session)`, receives the
     `Command(0)` ack, and remains usable for a
     subsequent `bye()`.

**Out of scope** (dedicated follow-up):
- **A `SessionHandle` wrapper.** Admin tooling that
  manages many sessions (list, cancel, probe)
  deserves a richer `WireServer::session(id)`
  returning a handle. Separate slice.

## Consequences

- Integration tests and admin tooling stop reaching
  into `WireMessage::Cancel` directly.
- The two shutdown contracts (consume vs stay-alive)
  are first-class in the type signature.
- Workspace is green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`. 84 wire tests pass.
- Pre-existing `base_expression_bundle::cast_bad_target_rejected`
  failure remains unrelated.
