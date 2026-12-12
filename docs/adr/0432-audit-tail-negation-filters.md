# ADR 0432 — `ou_not_in` + `uri_prefix_not_in` negation filters on `/audit/tail`

## Status

Accepted. Closes the "Negation" follow-ups
from ADR 0430 and ADR 0431 §Scope.

## Context

ADRs 0420 / 0429 / 0430 / 0431 shipped positive
filters (exact OU, URI prefix, union OU, union
URI prefix). SIEM investigation workflows
often want the inverse: "show me everyone
EXCEPT admins", or "drop known-benign external
workloads." Both ADRs 0430 and 0431 §Scope
flagged symmetric negation as the natural next
step.

## Decision

Add two new params matching the positive
filters:

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &ou_not_in=admins,ops
    &uri_prefix_not_in=spiffe://evil.example/,spiffe://noisy-zone/
```

Semantics:
- `ou_not_in` EXCLUDES entries whose
  `principal_ou` is any of the listed values.
- `uri_prefix_not_in` EXCLUDES entries whose
  `principal_uri` starts with any of the listed
  prefixes.
- No-OU / no-URI entries are NOT excluded by
  negation filters (absence can't satisfy a
  set-membership predicate). This matches
  intuitive operator expectations — "exclude
  admins" doesn't mean "also exclude anyone
  unidentified."
- Compose with positive filters as AND.

### Composition example

`?ou_in=analysts,ops&ou_not_in=ops` → only
`analysts`. Positive filter narrows to the
union; negation then subtracts. Equivalent to
`?ou=analysts` for this case, but the composite
shape generalizes to richer dashboards.

### Same CSV parsing as the positive filters

Reuses the ADR 0430 / 0431 behaviour: split on
`,`, trim each token, drop empty values. An
empty negation list is treated as no-filter.

### TypeScript client

`api.auditTail(limit, { ..., ou_not_in,
uri_prefix_not_in })`.

## Three integration tests

- `audit_tail_ou_not_in_excludes_listed_roles`
  — 4-entry seed; `ou_not_in=ops,sre` returns
  the analysts entry + the no-OU entry.
- `audit_tail_uri_prefix_not_in_excludes_listed_zones`
  — 4-entry seed; `uri_prefix_not_in=spiffe://evil.example/`
  returns cluster.local + peer + no-URI
  entries.
- `audit_tail_positive_and_negation_compose_as_and`
  — `ou_in=analysts,ops & ou_not_in=ops` →
  only analysts.

45 audit_tail_endpoint tests pass (was 42).

## Scope

**In scope:**
- Two new `AuditTailParams` fields.
- Two new `AuditTailFilters` pre-parsed sets.
- Two matcher branches.
- TS client filter additions.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **Exclude-absent via `?require_ou=true`.**
  Operators who want "entries that HAVE an OU
  that isn't admins" would need a separate
  "exists" filter on principal_ou. Current
  semantics preserve pre-ADR 0416 entries;
  that's the right default.
- **Negation on exact `ou=` / `uri_prefix=`.**
  Deferred — the `not_in` CSV form is
  sufficient for single-value exclusion
  (pass one-element CSV).
- **Negation on `principal_id` / `action`.**
  Same ADR 0388 filters that `ou_not_in`
  mirrors. Could extend; deferred until
  operators report needing it.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 45 tests
  (was 42), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Dashboards can now compose
  (positive ∩ ¬negation) filters without
  client-side post-filtering.
