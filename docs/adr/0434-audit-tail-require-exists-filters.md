# ADR 0434 — `require_ou` + `require_uri` existence filters on `/audit/tail`

## Status

Accepted. Closes the "Exclude-absent via
`?require_ou=true`" follow-up from ADR 0432
§Scope.

## Context

ADR 0432's negation filters (`ou_not_in`,
`uri_prefix_not_in`) intentionally don't
exclude entries with absent OU / URI — the
rationale: "exclude admins" doesn't mean "also
exclude anyone unidentified." But operators
sometimes need the opposite: "entries that
HAVE an OU and it isn't admins."

ADR 0432 §Scope:

> **Exclude-absent via `?require_ou=true`.**
> Operators who want "entries that HAVE an OU
> that isn't admins" would need a separate
> "exists" filter on principal_ou.

## Decision

Add two opt-in booleans:

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &require_ou=true
    &require_uri=true
```

- `require_ou=true` excludes entries whose
  `principal_ou` is absent.
- `require_uri=true` excludes entries whose
  `principal_uri` is absent.
- `false` (default or explicit) preserves the
  current no-filter behaviour.
- Composes with positive + negation filters
  as AND.

### Motivating composition

```
?require_ou=true&ou_not_in=admins
```

→ "entries that HAVE an OU AND it isn't
admins." Previously operators had to
post-filter client-side; now the server
narrows.

### TypeScript client

`api.auditTail(limit, { ..., require_ou: true,
require_uri: true })`.

## Four integration tests

- `audit_tail_require_ou_excludes_absent_ou_entries`
  — 3-entry seed; `require_ou=true` drops the
  no-OU entry.
- `audit_tail_require_uri_excludes_bearer_only_entries`
  — same for URI.
- `audit_tail_require_ou_composes_with_negation`
  — the ADR 0432 motivating case; drops
  no-OU + admins OU, keeps analysts.
- `audit_tail_require_false_preserves_default_behaviour`
  — explicit false matches omission.

52 audit_tail_endpoint tests pass (was 48).

## Scope

**In scope:**
- Two optional `AuditTailParams` bools.
- Two matcher branches.
- TS client filter additions.
- Four integration tests.

**Out of scope — explicit follow-ups:**
- **`require_cancel_cause` / exists on other
  fields.** Symmetric pattern for other
  optional AuditEntry fields; deferred until
  operators report needing them.
- **Rich existence predicates (`ou_eq=null`).**
  Current `require_ou=true` is positive-only;
  the negative "entries WITHOUT an OU" would
  need an explicit `absent` flag or value.
  Deferred.
- **`require_principal_id`.** `principal_id`
  is never absent (bearer-admin fallback
  always populates it), so no filter needed.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 52 tests
  (was 48), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Dashboards can now compose
  (positive ∩ negation ∩ exists) filters
  without post-fetch filtering. The ADR 0432
  motivating case is now a single query.
