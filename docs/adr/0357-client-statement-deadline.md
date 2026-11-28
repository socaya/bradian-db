# ADR 0357 — Client-side statement deadline

## Status

Accepted. Closes the explicit ADR 0351 follow-up:

> **Client-side deadline wiring.** A client can't yet
> pass a per-statement deadline into the wire
> protocol. When added, the server would OR that
> deadline into the same shared Arc via `cancel_flag()`.

A client can now attach `deadline_ms: Option<u64>` to
an Execute. If the statement doesn't complete within
the deadline, the handler flips the session's shared
cancel flag — the same one ADR 0351 shares with
`ScanControl`, so mid-scan deadlines fire the moment
the next row metering check runs.

## Context

A multi-tenant deployment wants statement-level
timeouts. The existing options were:

- `cancel_session(id)` — admin-side, requires out-of-
  band coordination.
- `Cancel { session }` wire message — client-side,
  but requires the client to track its own timer and
  issue a separate frame.

Neither is ergonomic for "this query must complete in
30s or I give up." Postgres' `statement_timeout` is
the obvious precedent: attach the deadline to the
statement, and the server enforces it.

## Decision

Add `deadline_ms: Option<u64>` as a serde-optional
field on `WireMessage::Execute`:

```rust
Execute  {
    sql: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    deadline_ms: Option<u64>,
},
```

`#[serde(default)]` keeps the wire format backward-
compatible — a pre-0357 frame without the field
deserialises to `None`, no deadline. `skip_serializing_if`
keeps the field out of outgoing frames when absent so
pre-0357 servers reading new clients' frames (none exist
today, but future-proofing is cheap) see an unchanged
shape.

### Handler lifecycle

Per Execute arm:

1. Build a per-statement `completed: Arc<AtomicBool>`
   (stack-local; the deadline task clones it).
2. If `deadline_ms` is `Some(ms)`, spawn a tokio task:
   `sleep(ms).await; if !completed.load() { cancel_flag.store(true); }`
3. Run the statement.
4. On any Execute exit path (RowSet continue,
   pressure_deny continue, Command, ErrorMsg),
   `completed.store(true)` and `deadline_task.abort()`.

The `completed` flag guards against a late-firing
timer terminating the session after a fast statement
— the task reads the flag and bails out if the
statement already finished. The `abort()` is
best-effort cleanup; the atomic check is the
correctness primitive.

### Client helper

```rust
pub async fn execute_with_deadline(
    &mut self, sql: &str, deadline_ms: u64,
) -> WireResult<WireMessage>;
```

Fire-and-read helper matching the existing `execute`
API shape.

### Cancellation semantics

When the deadline fires, the shared flag flips. The
scan path observes it at its next `ScanControl::check()`
(mid-row) and returns `ResourceError::Cancelled`. The
handler writes `ErrorMsg(code=1)` for the aborted
statement, loops, sees the cancel flag true, writes
`ErrorMsg(code=5)` + `Bye`, and closes the session —
identical to any other ADR 0346 cancellation.

This means a deadline-triggered timeout **terminates
the session**, same as Postgres' `statement_timeout`
when combined with the connection aborting. Scoping
the deadline to a single statement without ending
the session requires a separate per-statement cancel
Arc and is explicit follow-up work.

## Scope

**In scope:**
- `deadline_ms: Option<u64>` field on
  `WireMessage::Execute` with serde optional +
  skip-if-none.
- Tokio deadline watcher spawned per Execute with
  the `completed` atomic guard.
- `WireClient::execute_with_deadline(sql, ms)`
  convenience helper.
- 2 new tests (79 wire tests total):
  1. `execute_frame_without_deadline_round_trips_against_legacy_shape`
     — a legacy JSON frame without the field
     deserialises to `None`; a `None` field encodes
     to a frame with no `deadline_ms` key.
  2. `execute_with_deadline_happy_path_returns_rows_without_cancel`
     — a comfortable deadline on a fast SELECT
     returns rows; a *second* statement on the same
     session also returns rows, proving no
     late-firing timer flipped the cancel flag.

**Out of scope** (dedicated follow-ups):
- **Statement-scoped cancellation.** The current
  design terminates the whole session on deadline
  (matching Postgres' conservative default). A
  per-statement cancel Arc separate from the
  session-level one would let the deadline abort
  just the statement; that requires a second
  `ScanControl` cancel source or a composed OR-arc.
- **Deterministic timeout-fires test.** Writing a
  stable test that "statement takes 50 ms, deadline
  is 10 ms, expect ErrorMsg(5) and Bye" requires
  either sleep-based SQL (not available) or a
  synthetic blocking scan harness. The happy-path
  test pins the plumbing; the timeout-fires test
  needs the same harness as the ADR 0351 end-to-end
  mid-scan cancellation test.
- **Deadline reporting in audit.** The audit entry
  for a deadline-triggered cancel currently shows
  up as `session_cancel` with no record of the
  deadline that triggered it. Carrying the deadline
  through to the audit detail is a small follow-up.

## Consequences

- A single-line client change —
  `client.execute_with_deadline(sql, 30_000)` —
  gives operators per-statement timeouts.
- Wire format stays backward- and forward-
  compatible.
- Workspace is green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`. 79 wire tests pass.
- Pre-existing `base_expression_bundle::cast_bad_target_rejected`
  failure remains unrelated.
