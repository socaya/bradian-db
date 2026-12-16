# ADR 0468 — `action_in` CSV multi-value action filter

## Status

Accepted.

## Context

ADR 0388 added exact-match `action` to
`/audit/tail`. Dashboards wanting "all
SPIFFE audit entries" or "every
cancellation" had to issue multiple tail
calls and merge client-side, losing the
ordered window and cursor semantics.

## Decision

Add one comma-separated membership filter:

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &action_in=spiffe_rejected,spiffe_suppressed
```

- Entry passes iff its `action` is byte-
  exactly in the configured set.
- CSV trim + empty-set collapse mirror the
  rest of the filter family.
- Composes with other filters as AND
  (including the ADR 0388 exact-match
  `action`).

### Why keep exact-match `action` too

Backward-compat for every existing dashboard
that uses the single-value form. The two
filters compose as AND: setting both just
intersects, which is useful (e.g.
`action=execute_rows` to lock the type +
other filters narrowing) and harmless
(contradictory settings return empty).

### No negation yet

`action_not_in` is a natural symmetric form.
Deferred — operators who need "everything
except session_cancel" can combine other
filters.

### TypeScript client

`api.auditTail(limit, { ..., action_in })`.

## Three integration tests

- `audit_tail_action_in_matches_union_of_actions`
  — four-action seed (execute_rows,
  spiffe_rejected, spiffe_suppressed,
  session_cancel);
  `action_in=spiffe_rejected,spiffe_suppressed`
  returns both SPIFFE entries.
- `audit_tail_action_in_single_value_works`
  — one-element CSV narrows.
- `audit_tail_action_in_composes_with_exact_action`
  — `action=execute_rows &
  action_in=spiffe_rejected` returns empty
  (AND composition witness).

94 audit_tail_endpoint tests pass (was 91).

## Scope

**In scope:**
- One new `AuditTailParams.action_in`.
- One new `AuditTailFilters.action_in`.
- CSV parse + filter.
- One matcher branch.
- TS client filter addition.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **`action_not_in` negation.** Natural
  symmetric form; deferred.
- **`action_prefix_in`.** Values are code-
  level constants; exact match is correct.
- **Case-insensitive match.** Same reason.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 94
  tests (was 91), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Dashboards can now pull related action
  types in one call (e.g. all SPIFFE audit,
  all cancellations) without client-side
  merging.
