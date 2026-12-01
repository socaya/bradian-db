# ADR 0368 — Per-session metadata on `WireServer`

## Status

Accepted. Closes the explicit ADR 0361 follow-up:

> **Per-session metadata.** `active_sessions()` returns
> ids only. Admin tooling wanting session age,
> principal, or last-SQL-fingerprint per entry needs
> `session_info(id) -> SessionInfo`.

Admin tooling and ops dashboards now see the principal
owning each session, the UNIX-ms timestamp it opened,
and its current cancellation state + cause.

## Context

ADR 0361 shipped `WireServer::active_sessions() -> Vec<u64>`
— just session ids. Useful as a "which ones exist"
primitive but anemic for anything else:

- "Cancel every session older than N minutes" needs the
  open timestamp.
- "Who ran the query that triggered the alert" needs
  the principal.
- "Is this session already being torn down?" needs the
  cancel state + attribution.

The per-session registry entry (ADRs 0346/0359) was
`Arc<CancelHandle>` — just the cancel plumbing. No room
for metadata.

## Decision

Extend the registry value from `Arc<CancelHandle>` to
`Arc<SessionState>`:

```rust
pub(crate) struct SessionState {
    pub(crate) cancel:       CancelHandle,
    pub(crate) principal_id: String,
    pub(crate) opened_at_ms: i64,
}
```

`CancelHandle` is now a plain field of `SessionState`
(not separately Arc'd) because `SessionState` is itself
Arc'd. The two `Arc<AtomicBool>` / `Arc<AtomicU8>` fields
inside `CancelHandle` keep their existing semantics — the
scan-control cancel-arc share from ADR 0351 still works.

New public API:

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub session:       u64,
    pub principal_id:  String,
    pub opened_at_ms:  i64,
    pub cancelled:     bool,
    pub cancel_cause:  String,   // "admin" | "client" | "deadline" | "unknown"
}

impl WireServer {
    pub fn session_info(&self, session: u64) -> Option<SessionInfo>;
    pub fn all_session_info(&self) -> Vec<SessionInfo>;
}
```

Both methods snapshot out of the registry mutex before
returning, so callers never hold the lock across
arbitrary work. `all_session_info()` sorts by session id
(ascending) to match `active_sessions()`'s shape
invariant.

The ADR 0346 `CancelGuard` continues to tear down the
entry on handler loop exit; principal + timestamp live
exactly as long as the registered session does.

## Scope

**In scope:**
- `SessionState` (crate-private) + `SessionInfo` (public).
- `session_info(id)` + `all_session_info()` on
  `WireServer`.
- Handler loop builds the state with `principal_id:
  who.clone()` and `opened_at_ms: SystemTime::now()`.
- Internal rewiring: `state.cancel.flag.clone()` instead
  of `handle.flag.clone()` at three call sites inside
  the handler, plus the crate-local cancel admin API
  (`cancel_session_with_cause` reads
  `state.cancel.cancel_with_cause`).
- 3 new tests (95 wire tests total):
  1. `session_info_carries_principal_and_open_timestamp`
     — the returned snapshot matches the plaintext
     principal ("anonymous" until TLS lands) and the
     open timestamp is bracketed between
     `before_ms` and `after_ms`; unknown id returns
     `None`.
  2. `all_session_info_lists_every_session_sorted_by_id`
     — two live clients produce two entries in
     ascending session id order.
  3. `session_info_reports_cancelled_with_cause_after_admin_cancel`
     — after `cancel_session(id)` the snapshot shows
     `cancelled: true, cancel_cause: "admin"` even
     before the handler loop drains and removes the
     entry.

**Out of scope** (dedicated follow-ups):
- **Last-SQL-fingerprint per entry.** Would need
  the handler to write every statement's BLAKE3 hash
  back into the `SessionState`. The write would need
  interior mutability (current `SessionState` fields
  are all plain owned values). Separate observability
  slice.
- **Running / idle flag.** Same reason — needs the
  handler to flip a "currently in Execute" bit on
  enter/exit.

## Consequences

- Admin tooling can enumerate sessions with meaningful
  filters ("age > 60s and principal ≠ 'anonymous'").
- Internal shape of the cancellation registry changed
  but the observable API is strictly additive —
  `cancel_session(id)`, `active_sessions()`,
  `is_session_cancelled(id)` keep their contracts.
- 95 wire tests pass; workspace green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`.
