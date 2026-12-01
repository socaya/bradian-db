# ADR 0366 — Typed `ExecuteResult` for `WireClient`

## Status

Accepted. Closes the third §3 observation in
`REVIEW-ADR-0344-0361.md`:

> `WireClient::execute` + `execute_with_deadline` return
> a raw `WireMessage`. Callers always match on `RowSet` /
> `Command` / `ErrorMsg` / etc. A typed `ExecuteResult`
> enum would save the `panic!("expected RowSet")`
> pattern from cropping up in every integration test.

## Context

`WireMessage` has 8 variants (`Hello`, `HelloOk`, `Execute`,
`RowSet`, `Command`, `ErrorMsg`, `Bye`, `Cancel`). Of those,
only three are ever a reply to a client `Execute` — `RowSet`,
`Command`, `ErrorMsg`. Every integration test has to write
either:

```rust
match client.execute(sql).await.unwrap() {
    WireMessage::RowSet { rows, .. } => { /* real assertion */ }
    other => panic!("expected RowSet, got {other:?}"),
}
```

or a flatter `let WireMessage::RowSet { .. } = …; else { panic!() }`.
The 79 match sites in `wire.rs` were dominated by this
boilerplate.

## Decision

Additive API. The existing `execute(...)` /
`execute_with_deadline(...)` return `WireMessage` unchanged
(there's one niche test path that genuinely wants the raw
frame — `cancel_self`'s three-frame drain can observe
`Bye`). Alongside them, two new helpers:

```rust
pub enum ExecuteResult {
    Rows(ExecuteRows),
    Affected(u64),
    Error { code: u32, message: String },
}

pub struct ExecuteRows {
    pub columns:      Vec<String>,
    pub column_types: Vec<WireType>,
    pub rows:         Vec<Vec<WireValue>>,
}

impl ExecuteResult {
    pub fn into_rows(self)     -> WireResult<ExecuteRows>;
    pub fn into_affected(self) -> WireResult<u64>;
}
impl TryFrom<WireMessage> for ExecuteResult { … }

impl WireClient {
    pub async fn execute_typed(&mut self, sql: &str) -> WireResult<ExecuteResult>;
    pub async fn execute_typed_with_deadline(
        &mut self, sql: &str, deadline_ms: u64,
    ) -> WireResult<ExecuteResult>;
}
```

The typed path collapses the SELECT-shape assertion from
a 4-line match to:

```rust
let rows = client.execute_typed(sql).await?.into_rows()?;
assert_eq!(rows.columns, …);
```

A DML:

```rust
let affected = client.execute_typed(sql).await?.into_affected()?;
```

Any non-Execute-shape reply (`Bye`, `Hello`, etc.) surfaces
as `WireError::Unexpected(original_frame)` so the error
message still carries the actual frame the server sent.

## Why additive, not breaking

With 79 match sites to migrate, a breaking rename would
have been in-tree rote work with no new value — the old
tests already read fine for what they do. Shipping the
typed API additively lets new tests + new callers use
the clean path without churning existing coverage. A
later cleanup slice can deprecate `execute(...)` if the
raw-frame use cases evaporate.

## Scope

**In scope:**
- `ExecuteResult` + `ExecuteRows` types.
- `TryFrom<WireMessage>` conversion.
- `into_rows()` / `into_affected()` narrowing helpers.
- `WireClient::execute_typed(sql)` and
  `WireClient::execute_typed_with_deadline(sql, ms)`.
- 4 new tests (90 wire tests total):
  1. `execute_result_try_from_narrows_each_statement_reply`
     — each of the three Execute replies maps cleanly;
     `WireMessage::Bye` surfaces as
     `Unexpected(Bye)` with the original frame
     preserved.
  2. `execute_result_into_rows_narrows_or_surfaces_original_frame`
     — `into_rows()` on a Rows variant succeeds;
     on `Affected(5)` returns `Unexpected(Command(5))`;
     on `Error(1, "boom")` returns
     `Unexpected(ErrorMsg(1, "boom"))`.
  3. `execute_typed_returns_rows_directly` — end-to-end
     SELECT path.
  4. `execute_typed_with_deadline_narrows_affected_on_insert`
     — end-to-end INSERT with a 5s deadline.

**Out of scope:**
- **Migration of existing tests.** 79 sites, mechanical.
  A separate "test-migration" slice can convert them in
  one pass once this API has stabilized.
- **Deprecation of raw `execute(...)`.** Keep both
  methods; `cancel_self` + Bye drain genuinely need the
  raw frame.

## Consequences

- New tests use three-line statement assertions instead
  of 4-line matches.
- Non-statement frames still error cleanly — `Unexpected`
  carries the original `WireMessage` so operator
  diagnostics keep working.
- 90 wire tests pass; workspace green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`.
