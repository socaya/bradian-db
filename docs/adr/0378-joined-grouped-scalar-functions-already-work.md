# ADR 0378 — Joined grouped scalar functions already work (correcting ADR 0376/0377)

## Status

Accepted. Corrects a conservative "follow-up" claim in
ADRs 0376 and 0377 by demonstrating via regression
tests that `SELECT UPPER(a.cat), COUNT(*) FROM t AS a
JOIN u AS b ON … GROUP BY a.cat` works end-to-end with
no code change.

## Context

Both ADR 0376 and ADR 0377 deferred this case:

> ADR 0376: Function projections in joined SELECT. The
> session engines don't support JOIN yet; the main
> engine's join grouped path handles its own Func logic
> via `execute_join_grouped`.
>
> ADR 0377: Function projections in joined grouped
> SELECT. `execute_join_grouped` dispatches into
> `evaluate_grouped` via the synthetic composite table;
> the `alias.col` naming means the func-column-refs
> check would need to compare against `alias.col` form
> group keys. Doable but a dedicated slice.

That last claim was overly cautious. Both sides of the
check use the **same** `alias.col` string form:

- `execute_join_grouped` builds composite rows via
  `build_composite_table`, which names every column
  `format!("{alias}.{}", c.name)`.
- A joined SELECT's parser output stores qualified
  column refs with the same `alias.col` literal.
- The group-key list in a joined grouped SELECT
  stores the same qualified names.

ADR 0377's `func_column_refs` returns the literal
`ColumnRef` strings from the expression tree. In a
joined grouped SELECT those are `alias.col`; the
`group_keys.iter().any(|k| k == &col)` comparison
matches 1-to-1 against the same form. Nothing in the
call chain needed to know about aliases — the string
equality works because the parser and
`build_composite_table` agree on the naming
convention.

## Decision

Document the behaviour with regression tests. No
library change.

Two new tests in
`crates/bradian-relational/tests/joined_grouped_scalar_functions.rs`:

1. **Happy path** — `SELECT UPPER(a.cat), COUNT(*)
   FROM orders AS a INNER JOIN items AS b ON a.id =
   b.order_id GROUP BY a.cat` returns one row per
   bucket with UPPER applied to the group-key value;
   `column_types` reports `[Text, Int64]`.
2. **Rejection path** — `SELECT ABS(b.qty) GROUP BY
   a.cat` fails with the ADR 0377 non-group-column
   message naming `b.qty`. Proves that the ADR 0377
   check fires on qualified refs too.

## Scope

**In scope:**
- Regression tests pinning the joined-grouped-Func
  success and failure paths.
- Written record correcting the ADR 0376/0377
  follow-up claim.

**Out of scope:**
- Any library change (none needed).
- JOIN support in the session engines — still a
  separate ADR; ADR 0376 only lifted the Func
  restriction in the three session-engine SELECT
  shapes, not their (nonexistent) JOIN shape.

## Consequences

- Two tests guard the behaviour so a future refactor
  of `build_composite_table` /
  `execute_join_grouped` / `evaluate_grouped` /
  `func_column_refs` can't silently regress the
  joined grouped Func path.
- ADR 0376 and ADR 0377's follow-up lists each
  lose one item.
- 2 new integration tests + the full existing
  suite pass; workspace green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`.
