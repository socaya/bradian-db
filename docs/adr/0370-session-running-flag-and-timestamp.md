# ADR 0370 — `in_execute` flag + `last_statement_at_ms` on `SessionInfo`

## Status

Accepted. Closes the second and third explicit ADR 0369
follow-ups:

> **Running / idle flag.** Would flip an
> `AtomicBool::in_execute` on Execute enter/exit so admin
> tooling can tell "session is parked on a slow query"
> from "session is idle in read loop". Same
> interior-mutability pattern; separate slice.
>
> **Timestamp of the last fingerprint.** Useful for "how
> long has this session been on THIS statement". Sibling
> to the running flag.

Together they let admin tooling compute "this session is
currently running statement `<fp>`, started N seconds
ago" from one `session_info(id)` call.

## Context

ADR 0369 shipped the last-statement fingerprint. It
answers "what SQL is this session on" but not:

1. **Is the session still on it?** A snapshot of
   `last_statement_fp` doesn't say whether the handler
   is inside an Execute arm or back in the read loop.
2. **How long has it been?** Operators chasing a slow
   query want "running for 45 seconds" — needs the
   Execute-start wall clock.

Together, those two bits of state are the running/idle
and age signals every ops dashboard shows.

## Decision

Two new fields on `SessionState`, both lock-free:

```rust
pub(crate) in_execute:            AtomicBool,
pub(crate) last_statement_at_ms:  AtomicI64,  // 0 sentinel = never
```

`AtomicBool` + `AtomicI64` instead of `Mutex<T>` because
these are:
- Write once per Execute (hot path).
- Read occasionally by admin tooling (cold path).
- Never published inconsistently — each is a single
  primitive scalar.

Lock-free is the obvious shape.

### Execute lifecycle

On Execute arrival the handler:

```rust
*state.last_statement_fp.lock() = fp.clone();  // ADR 0369
state.in_execute.store(true, SeqCst);
state.last_statement_at_ms.store(now_ms, SeqCst);
let _running_guard = RunningGuard { state: state.clone() };
```

`RunningGuard`'s Drop flips `in_execute` back to false at
every Execute exit route — continue, fallthrough, early
return, panic unwind. Separate from `DeadlineGuard` (ADR
0365) because the concerns are orthogonal: a session can
be in Execute without a deadline, and `DeadlineGuard` is
already touching `completed` + the tokio task handle.

### `SessionInfo` projection

```rust
pub struct SessionInfo {
    …
    pub in_execute: bool,
    pub last_statement_at_ms: Option<i64>,
}
```

`AtomicI64::load == 0` maps to `Option::None` at the
boundary; non-zero maps to `Some(ms)`. Operators compute
"running for N ms" as:

```rust
if info.in_execute {
    now_ms - info.last_statement_at_ms.unwrap()
}
```

## Scope

**In scope:**
- `in_execute: AtomicBool` + `last_statement_at_ms:
  AtomicI64` on `SessionState`.
- `RunningGuard` RAII pattern paired with an explicit
  `in_execute.store(true)` on Execute entry.
- Timestamp stamped once at Execute entry (not on
  every state transition — the question we're
  answering is "when did the current statement
  start").
- `in_execute: bool` + `last_statement_at_ms:
  Option<i64>` on `SessionInfo`.
- 2 new tests (98 wire tests total):
  1. `running_guard_drop_flips_in_execute_off` — unit:
     dropping the guard flips the bit without needing
     a wire round-trip.
  2. `session_info_tracks_in_execute_and_last_statement_at_ms`
     — fresh session → `in_execute=false,
     last_statement_at_ms=None`; after Execute →
     `in_execute=false` (the guard already dropped
     before the client saw the reply), timestamp
     bracketed between before/after wall-clock
     samples; second Execute → monotone timestamp.

**Out of scope** (dedicated follow-ups):
- **Deterministic "observe in_execute=true during the
  scan" test.** The RunningGuard drops as the handler
  returns from the Execute arm, and that return
  happens before the client receives the frame. The
  only way to see `in_execute=true` from outside is to
  observe it while the scan is in flight — which
  needs a synthetic blocking scan (the ADR 0362
  `cancellation-test-hooks` wiring, or a sibling
  "pause here" hook). Separate slice.
- **Statement duration histograms.** Operators asking
  "what's the p95 statement duration" want a sketch
  over time. The audit log's `duration_ms` field can
  feed that; a sketch primitive on `WireServer`
  is a separate observability slice.

## Consequences

- Admin tooling + ops dashboards can answer "which
  sessions are currently running something, for how
  long" with one `all_session_info()` call.
- No observable behaviour change on the data path —
  the two atomic stores + one Drop are immeasurable
  against the SQL execution cost.
- 98 wire tests pass; workspace green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`.
