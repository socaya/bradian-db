# ADR 0376 — Scalar function projections in session engines

## Status

Accepted. Closes the explicit ADR 0350 follow-up:

> **Session-engine scalar function support.** The three
> session engines (`history_sql`, `domain_sql`,
> `mvcc_sql`) iterate `plain_projections:
> Vec<Projection>` and don't accept `SelectItem::Func`
> in their SELECT shape today. Adding function support
> there is independent of column typing; it would also
> need to thread `func_result_type` into those paths.

The three session engines now accept scalar function
projections (`UPPER`, `LOWER`, `LENGTH`, `CAST`,
`CONCAT`, `SUBSTR`, `TRIM`, `REPLACE`, `CASE`, `ABS`,
`COALESCE`, `NULLIF`, `BinOp`, `TIMESTAMP_ADD`,
`TIMESTAMP_DIFF`, `NOW`) in SELECT — parity with the
main `SqlEngine`.

## Context

ADR 0232 added scalar function SELECT support in the
main engine. The three session engines were deliberately
skipped at the time because they ran DDL-less SELECT
shapes against a `plain_projections: Vec<Projection>`
that filtered `SelectItem` down to the `Column` variant:

```rust
let plain_projections: Vec<Projection> = select_items.iter()
    .filter_map(|item| if let SelectItem::Column(pj) = item {
        Some(pj.clone())
    } else { None })
    .collect();
```

If a client sent `SELECT UPPER(name) FROM t.public.items`
through `DomainSqlSession`, the `Func` item got silently
dropped before the projection loop ran — leaving an
empty projection list. Surfaced as "no columns" rather
than "unsupported SQL"; worse than a clean error.

ADR 0350 extended `func_result_type` (type-level) across
the main engine. The runtime story for session engines
had to wait for its own ADR because `plain_projections`
is entangled with:

- Catalog scans (`project_rows_with_control` in
  `history_sql`),
- JSON-path projections (`apply_projection`),
- Dedup + sort output,
- ADR 0347 column-types sourcing.

## Decision

Extend each of the three SELECT shapes to branch on
`any_func = select_items.iter().any(SelectItem::is_func)`:

- **No functions** (unchanged): the fast path keeps using
  `plain_projections` + `positions`.
- **Any function**: walk `select_items` against the full
  row. Each item dispatches:
  - `Column(pj)` → `locate(&table, pj.source_column())`
    + `apply_projection(pj, row[pos])`.
  - `Func(fe)` → `evaluate_func(fe, &row, &table)`.
  - `Agg(_)` → `unreachable!` (scalar aggregates are
    handled above the projection loop).

`columns` similarly picks `select_items.iter().map(label)`
in the any-func branch vs `plain_projections.iter().map(label)`
in the fast path.

`column_types` sourcing (ADR 0347) grows a parallel
any-func arm that calls `func_result_type` for each
`Func` and `locate` for each bare `Column`. Any item
that can't be statically typed drops the whole vec to
empty, same as the main engine.

### The three sites

- **`domain_sql.rs`** — straightforward: the row pipeline
  already builds complete rows before the projection
  loop.
- **`history_sql.rs`** — the pre-0376 path used
  `project_rows_with_control(rows, &positions, control)`
  which cuts rows down to just the projected column
  positions. The any-func branch bypasses that cut and
  works against the full row; the no-func branch keeps
  the cut path intact (narrower rows save memory on
  wide tables).
- **`mvcc_sql.rs`** — identical to `domain_sql.rs`.

## Scope

**In scope:**
- `SELECT <func>(...) FROM ...` now accepted by all
  three session engines.
- `column_types` populated via `func_result_type` for
  function projections.
- 2 new integration tests
  (`tests/session_engine_scalar_functions.rs`):
  1. `domain_sql_runs_upper_and_cast_with_engine_sourced_types`
     — exercises `UPPER`, `CAST`, and a mixed
     `id, UPPER(name)` projection; asserts both
     values and column_types.
  2. `mvcc_sql_runs_length_with_engine_sourced_int64`
     — `LENGTH(name)` on the MVCC engine returns
     Int64 cell + `column_types: [Int64]`.

**Out of scope:**
- **Function projections in the GROUP BY path.** The
  grouped evaluator's rules for scalar functions
  in presence of aggregates are a separate ADR
  (parity with the main engine's `evaluate_grouped`
  which currently also doesn't accept Func inside a
  grouped SELECT).
- **Function projections in joined SELECT.** The
  session engines don't support JOIN yet; the main
  engine's join grouped path handles its own Func
  logic via `execute_join_grouped`.
- **Analogous `history_sql` qualified-column path.**
  The `project_rows_with_control` cut is bypassed
  for any-func, which means the any-func path is
  slower on history reads (full-row clone instead
  of a position-projected narrower row). Fine; the
  few-column workload is the common case for
  historical queries.

## Consequences

- Session-engine clients no longer silently drop
  function projections; they see values and
  engine-sourced types matching the main engine.
- The ADR 0350 remaining-work list is one item
  shorter.
- Workspace green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`. 2 new integration tests + the full
  existing suite pass.
