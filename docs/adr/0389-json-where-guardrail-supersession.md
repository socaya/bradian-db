# ADR 0389 — JSON-path WHERE guardrail tests superseded by the full-tree parser

## Status

Accepted. Closes two dangling guardrail tests whose
rejections had been overtaken by the newer WHERE
grammar, leaving them silently failing on `main`
until this sweep.

## Context

Two early JSON-path WHERE ADRs used deliberately
narrow grammars and shipped guardrail tests to pin
the restrictions:

- **ADR 0205** added `OR` to the JSON-path WHERE as
  Disjunctive Normal Form (`Vec<Vec<…>>`). The
  grammar had no place for a bare-column PK atom on
  an OR branch, so the parser refused
  `col path = lit OR pk_col = lit`. The guardrail:
  `or_followed_by_pk_rejected`.
- **ADR 0244** added bare-column `IS NULL` / `IS
  DISTINCT FROM` through the scalar dispatcher.
  LIKE / IN / BETWEEN on a bare column were out of
  scope and rejected. The guardrail:
  `bare_column_other_matchers_still_rejected`.

Two later ADRs broadened the grammar in-tree
without updating the guardrails:

- **ADR 0240** replaced the DNF `Vec<Vec<…>>` with a
  full boolean tree (`WhereTree::Predicate | And |
  Or | Not`) and four-tier precedence descent.
- **ADR 0245** dispatched a bare column followed by
  `=` on a non-PK column through the tree parser.
- **ADR 0246** extended that dispatch to bare-column
  `IN`, `NOT`, `LIKE`, `ILIKE`, `BETWEEN`.

Together, 0240 + 0245 + 0246 made every form the
earlier guardrails forbade a legitimate expression
primary. The engine evaluates them correctly (per
the sibling disjunction / like / between tests in
each file). The guardrail tests, however, still
asserted `SqlError::Unsupported` and had been
failing on `main`.

## Decision

Refresh the two guardrails to assert the now-correct
behaviour and point future readers from ADR 0205 /
0244 to ADRs 0240 / 0245 / 0246. No engine change —
the engine behaviour is already correct.

- `tests/json_path_where_or.rs::or_followed_by_pk_rejected`
  → `or_followed_by_pk_matches_disjoint_union`.
  Asserts `[1, 2, 4]` for `WHERE body->>'status'='open'
  OR id=1` on the file's standard seed.
- Companion test
  `or_followed_by_pk_dedups_overlapping_matches`
  asserts the non-overlapping case
  (`id = 3` ∪ `status=open`) for stable ordering.
- `tests/scalar_is_null.rs::bare_column_other_matchers_still_rejected`
  → `bare_column_like_matches_text_prefix`.
  Asserts `[1]` for `WHERE note LIKE 'a%'` (row 1
  `'alpha'` matches; NULL rows don't; `'beta'`
  doesn't).
- File-level ADR pointer comments in both test
  files so a future reader understands why the
  earlier restrictions aren't enforced.

## Scope

**In scope:**
- Two rewritten guardrail tests (+1 companion in
  `json_path_where_or.rs`).
- File-level ADR pointer comments.

**Out of scope:**
- Any engine or parser change. The engine has
  handled both forms correctly since ADRs 0240 /
  0245 / 0246 landed.
- Retroactively editing ADRs 0205 / 0244 or deleting
  their guardrail text. Historical ADRs are
  preserved; the new ADR supersedes.
- Audit of ADR 0205's other out-of-scope items
  (parens, NOT) — ADR 0240 covers them and existing
  passing tests already pin them.

## Consequences

- `cargo test -p bradian-relational --test
  json_path_where_or --locked` passes 13/13 (was
  12/13).
- `cargo test -p bradian-relational --test
  scalar_is_null --locked` passes 9/9 (was 8/9).
- Paired with the ADR 0347/0348 literal refresh in
  the same release train, `cargo test --workspace
  --locked` now completes fully green — closing the
  top-10 gap register items #1 and #1b.
