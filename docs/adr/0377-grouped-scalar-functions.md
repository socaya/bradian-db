# ADR 0377 — Scalar functions in grouped SELECT

## Status

Accepted. Closes the explicit ADR 0376 follow-up:

> **Function projections in the GROUP BY path.** The
> grouped evaluator's rules for scalar functions in
> presence of aggregates are a separate ADR (parity
> with the main engine's `evaluate_grouped` which
> currently also doesn't accept Func inside a grouped
> SELECT).

Grouped SELECT now accepts `SelectItem::Func` under the
standard-SQL rule: functions may reference only columns
that appear in the GROUP BY key.

## Context

Before this slice, `evaluate_grouped` rejected every
`SelectItem::Func` with:

```rust
SelectItem::Func(_) => return Err(SqlError::Unsupported(
    "scalar functions in grouped SELECT are a future extension".into())),
```

That was a defensible freeze (grouped scalar semantics
have a genuine correctness decision baked in) but it
blocked common queries like:

```sql
SELECT UPPER(cat), COUNT(*) FROM items GROUP BY cat
SELECT bucket + 1, COUNT(*) FROM items GROUP BY bucket
```

Postgres and the SQL-92 spec both allow these as long
as the function's column references are themselves in
the GROUP BY key — otherwise the result is
non-deterministic across the bucket and Postgres
rejects.

## Decision

Two coordinated changes to `evaluate_grouped` in
`sql.rs`:

**1. New `func_column_refs(&FuncExpr) -> Vec<String>`**

Recursive walker over the `FuncExpr` tree that collects
every `FuncArg::ColumnRef(name)` found anywhere in the
expression (including nested `FuncArg::Nested(fe)`
subtrees, `CaseArm` predicates and results, `BinOp`
operands, `Substr`/`Replace`/`TimestampAdd` arguments).
Pure function; operates on borrowed data; allocates
one `Vec<String>` per call.

**2. Evaluation rule**

For each `SelectItem::Func(fe)` in the grouped output:

```rust
for col in func_column_refs(fe) {
    if !group_keys.iter().any(|k| k == &col) {
        return Err(SqlError::Unsupported(format!(
            "scalar function in grouped SELECT references \
             non-group column {col}; add it to the GROUP BY \
             or wrap in an aggregate")));
    }
}
let evaluation_row = bucket_rows.first()
    .expect("non-empty bucket by construction");
out.push(evaluate_func(fe, evaluation_row, table)?);
```

The pre-check ensures determinism: if every column
reference is a group key, every row in the bucket has
the same value for that column, so evaluating against
`bucket_rows[0]` is safe. Non-group refs are rejected
with a message that names the offending column.

**3. `column_types` sourcing**

`evaluate_grouped`'s existing ADR 0347+0348 column_types
loop grows one more arm:

```rust
SelectItem::Func(fe) => match func_result_type(fe, table) {
    Some(t) => types.push(t),
    None    => { complete = false; break; }
},
```

So a grouped `UPPER(cat)` reports `DataType::Text`,
`LENGTH(cat)` reports `Int64`, `bucket + 1` reports
`Int64` — same semantics as the bare-SELECT path.

## Scope

**In scope:**
- `func_column_refs` helper walking every `FuncExpr`
  variant.
- `SelectItem::Func` handled in `evaluate_grouped`'s
  output-row build + the ADR 0347 column_types loop.
- Clear rejection message when a function references
  a non-group column.
- 4 new integration tests
  (`tests/grouped_scalar_functions.rs`):
  1. `grouped_upper_over_group_key_returns_one_value_per_bucket`
     — `UPPER(cat), COUNT(*) GROUP BY cat` returns
     `[UPPERCASE, count]` with correct types.
  2. `grouped_length_over_group_key_also_works` —
     different `FuncExpr` variant, different output
     type path (`LENGTH` → `Int64`).
  3. `grouped_func_over_non_group_column_is_rejected`
     — `ABS(qty) GROUP BY cat` fails with a message
     naming `qty`.
  4. `grouped_binop_over_group_key_literal_works` —
     `bucket + 1, COUNT(*) GROUP BY bucket` evaluates
     the arithmetic per-bucket; column_types matches
     `[Int64, Int64]`.

**Out of scope** (dedicated follow-ups):
- **Session-engine grouped SELECT with Func.** The
  three session engines call into `evaluate_grouped`
  for the grouped path, so they inherit this change
  automatically for free. No separate wiring.
- **Function projections in joined grouped SELECT.**
  `execute_join_grouped` dispatches into
  `evaluate_grouped` via the synthetic composite
  table; the `alias.col` naming means the
  func-column-refs check would need to compare
  against `alias.col` form group keys. Doable but a
  dedicated slice.
- **Function references that span multiple group
  keys.** The pre-check already handles this
  (every referenced column must be in the key list),
  so e.g. `cat || "-" || group2` on `GROUP BY cat,
  group2` works. Just not explicitly tested here.

## Consequences

- Common operator queries like `SELECT UPPER(cat),
  COUNT(*) FROM t GROUP BY cat` now work without
  rewriting.
- Non-group-column refs get a message that tells
  the user exactly what to add to GROUP BY or wrap
  in an aggregate.
- The three session engines (ADR 0376) inherit the
  grouped-Func support via shared
  `crate::sql::evaluate_grouped`.
- Workspace green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`. 4 new integration tests pass.
