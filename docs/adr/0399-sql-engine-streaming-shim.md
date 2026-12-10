# ADR 0399 — `SqlEngine::execute_streaming` — callback shim over materialized executor

## Status

Accepted. First step toward the engine-level
incremental scan follow-up carved out of ADR 0395
§Scope. **Shim semantics are explicit**: this slice
does NOT reduce peak server-side memory. True lazy
iteration at every pass boundary is still open and
deliberately deferred to a separate ADR.

## Context

ADR 0395 shipped HTTP NDJSON streaming on
`POST /api/wire/v1/stream` and documented honestly:

> **Incremental scan.** The `SqlEngine` still
> materializes before serialization. True row-by-
> row iteration needs an engine-level change
> (iterator trait, backpressure semantics, row-
> buffer sizing). Separate slice.

A true engine-level lazy iteration is a multi-ADR
refactor: `execute_impl` runs through CTE,
IN-subquery, EXISTS-subquery, set-op split, UNION
arms, and finally `execute_impl_single`. Each pass
currently materializes its arm's `SqlResultSet`
before combining. Making any one pass lazy requires
threading a callback (or mpsc, or custom iterator)
through every downstream call site — plus updating
the ~50+ construction sites of `SqlResultSet::Rows`.

That refactor is weeks of work and blocks progress
on the smaller follow-ups the engine-level API
would enable. This ADR unblocks the follow-ups by
introducing the callback API at the engine's public
surface **today** as a shim, so callers can start
adopting it. A future ADR replaces the shim
internals with real lazy iteration without
changing a single caller.

## Decision

Add one method to `SqlEngine`:

```rust
pub fn execute_streaming<H, R>(
    &self,
    sql: &str,
    control: &ScanControl,
    on_header: H,  // FnMut(&[String], &[DataType])
    on_row:    R,  // FnMut(Vec<Value>) -> SqlResult<()>
) -> SqlResult<StreamSummary>
```

With:

```rust
pub enum StreamSummary {
    Command { affected: u64 },
    Rows    { rows_returned: u64 },
}
```

### Semantics

- SELECT path: `on_header` fires once with the
  columns + types, then `on_row` fires per row in
  the engine's natural order, then the function
  returns `StreamSummary::Rows { rows_returned }`.
- Non-SELECT path (INSERT / UPDATE / DELETE / DDL):
  neither callback fires; returns
  `StreamSummary::Command { affected }`.
- A `SqlError` returned by `on_row` aborts the
  stream — subsequent rows are not delivered and
  the error surfaces from `execute_streaming`.
- A parse / plan / execute error fires neither
  callback; the error surfaces directly.

### Shim implementation

The current body is literally:

```rust
match self.execute_with_control(sql, control)? {
    SqlResultSet::Rows { columns, rows, column_types } => {
        on_header(&columns, &column_types);
        let n = rows.len() as u64;
        for row in rows { on_row(row)?; }
        Ok(StreamSummary::Rows { rows_returned: n })
    }
    SqlResultSet::Command { affected } => {
        Ok(StreamSummary::Command { affected })
    }
}
```

This is honest shim semantics: all rows materialize
into `Vec<Vec<Value>>` BEFORE the first `on_row`
fires. Peak engine memory is unchanged.

### What the shim DOES buy

1. **Stable API shape for future lazy work.** The
   callback signature is the one a lazy engine
   will provide; adopting it now lets callers
   benefit the day the shim is replaced with real
   row-by-row execution.
2. **Caller-controlled backpressure hook.** A
   caller that returns an error from `on_row`
   aborts the stream immediately. Even as a shim
   this is useful for "stop collecting after N
   rows without computing the next page" patterns.
3. **Error paths are observable per-row.** The
   result-type of `on_row` means a serializer
   (e.g. an HTTP body writer) can fail-fast on
   write errors without leaking memory.

### What the shim does NOT buy

- **Peak server memory is NOT reduced.** The
  underlying `execute_with_control` still
  materializes.
- **Time-to-first-row is NOT improved.** All rows
  are produced before the first callback.
- **HTTP response-level streaming at
  `/wire/v1/stream` already uses `Vec<u8>` →
  `Body::from`.** Rewriting that handler to use
  `axum::body::Body::from_stream` + `mpsc` would
  cut the HTTP response buffer to one frame while
  still buffering engine output. That's a
  worthwhile follow-up BUT only matters once the
  engine itself streams — otherwise the memory
  savings are one layer out of two. Deferred to
  the same ADR that makes the engine lazy.

## Four integration tests

New file `crates/bradian-relational/tests/execute_streaming.rs`:

- `execute_streaming_select_delivers_rows_and_summary`
  — SELECT fires `on_header` once (columns match),
  `on_row` per row (values match), returns
  `Rows { rows_returned: 2 }`.
- `execute_streaming_insert_returns_command_summary_without_header_or_rows`
  — INSERT returns `Command { affected: 1 }` with
  no callback invocations.
- `execute_streaming_row_callback_error_aborts_the_stream`
  — an `Err(SqlError::Unsupported)` from `on_row`
  stops the stream; the second row does NOT fire.
- `execute_streaming_parse_error_surfaces_before_any_callback`
  — unknown-column SELECT returns `Err` directly;
  neither `on_header` nor `on_row` fires.

## Scope

**In scope:**
- One new `pub` method on `SqlEngine`.
- One new `pub enum StreamSummary`.
- Four integration tests.
- This ADR documenting the shim semantics.

**Out of scope — still-open follow-ups:**
- **True engine-level lazy iteration.** Threading
  `on_row` through `execute_impl`, UNION arms,
  set-op merge, subquery resolve, aggregate /
  group-by / ORDER BY (which fundamentally needs
  materialization), scalar function projection.
  Multi-ADR effort.
- **HTTP `/wire/v1/stream` rewrite to
  `Body::from_stream` + `mpsc`.** Would reduce the
  HTTP response buffer to one frame even without
  engine lazy iteration. Intentionally deferred to
  the engine-lazy ADR — the HTTP-only improvement
  is a cosmetic win when the engine still
  materializes above it.
- **TCP wire path streaming.** The TCP wire
  handler (`handle_connection`) also materializes
  before writing a RowSet frame. Same follow-up as
  the engine-lazy work.
- **Aggregates that cannot stream.** `SUM`,
  `COUNT(*)`, `GROUP BY`, `ORDER BY`, `DISTINCT`,
  set operators — none of these can be lazy
  without a spill-to-disk design. The future lazy
  ADR will scope them to "stream iff the plan is
  pipelineable; fall back to materialization
  otherwise."

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-relational --test
  execute_streaming --locked` runs 4 tests, all
  passing.
- `cargo test --workspace --locked` remains
  green; clippy clean.
- No existing caller touched. `execute_streaming`
  is an addition, not a change — zero regression
  risk.
- The engine now has a stable public API for
  callers who want to opt into incremental
  consumption whenever the shim is replaced with
  real lazy iteration.
