# ADR 0369 — Last-statement fingerprint on `SessionInfo`

## Status

Accepted. Closes the first explicit ADR 0368 follow-up:

> **Last-SQL-fingerprint per entry.** Would need the
> handler to write every statement's BLAKE3 hash back
> into the `SessionState`. The write would need
> interior mutability (current `SessionState` fields
> are all plain owned values).

Admin tooling can now ask "what's session 42 running
right now?" without racing the audit JSONL.

## Context

ADR 0345 added the BLAKE3 statement fingerprint to every
Execute-path audit entry. That lets an operator correlate
statements across the log file, but doesn't answer the
realtime question operators ask most often:

> "Session 42 has been open 4 hours — what statement is
> it running?"

The only path today is to tail the audit log and look for
the most recent entry for that session. A race against
log rotation, buffering, or even just the gap between
writes and reads. The information is already in the
handler's hot path — we just weren't publishing it to the
registry.

## Decision

Extend `SessionState` with an interior-mutable fingerprint
cell:

```rust
pub(crate) struct SessionState {
    pub(crate) cancel:        CancelHandle,
    pub(crate) principal_id:  String,
    pub(crate) opened_at_ms:  i64,
    pub(crate) last_statement_fp: parking_lot::Mutex<Option<String>>,
}
```

`Mutex<Option<String>>` gives us the interior mutability
ADR 0368 explicitly deferred. A `RwLock` would be faster
for the pure read side but the handler is the only writer
and holds the lock for microseconds; a plain Mutex is
simpler and plenty.

On every `Execute` arrival the handler writes the
fingerprint it just computed for audit purposes:

```rust
let fp = Some(sql_fingerprint(&sql));
*state.last_statement_fp.lock() = fp.clone();
```

The Mutex is taken + released synchronously; no await
point involved.

`SessionInfo` grows one field:

```rust
pub struct SessionInfo {
    …
    pub last_statement_fp: Option<String>,
}
```

Both `session_info(id)` and `all_session_info()` read the
cell under its lock and clone the `Option<String>` out
before returning, so callers never hold the state lock
across arbitrary work.

## Scope

**In scope:**
- `last_statement_fp: Mutex<Option<String>>` field on
  `SessionState`.
- Handler writes the fingerprint on every Execute
  arrival (right after it's computed for audit).
- `last_statement_fp: Option<String>` field on
  `SessionInfo`.
- `session_info` / `all_session_info` populate it.
- 1 new test (96 wire tests total):
  `session_info_tracks_last_statement_fingerprint`
  — fresh session → None; after Execute → 64-char
  lowercase BLAKE3 hex; different SQL → different
  fingerprint; re-running the first SQL → back to
  the original fingerprint (proves ADR 0345's
  whitespace+case normalisation).

**Out of scope** (dedicated follow-ups):
- **Running / idle flag.** Would flip an
  `AtomicBool::in_execute` on Execute enter/exit so
  admin tooling can tell "session is parked on a slow
  query" from "session is idle in read loop". Same
  interior-mutability pattern; separate slice.
- **Last-statement SQL, not just the fingerprint.**
  Publishing the full SQL to the registry has memory
  implications (a client could ship a 10 MB literal)
  and privacy implications (SQL often contains data).
  The fingerprint gives operators the correlation key
  without either risk.
- **Timestamp of the last fingerprint.** Useful for
  "how long has this session been on THIS statement".
  Sibling to the running flag.

## Consequences

- Admin tooling can run `all_session_info()` once and
  see every registered session's current statement
  fingerprint — no log scan, no race.
- The write cost on the Execute hot path is one
  parking_lot mutex lock (uncontended) and one
  `Option<String>` move — immeasurable against the
  cost of running the actual SQL.
- 96 wire tests pass; workspace green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`.
