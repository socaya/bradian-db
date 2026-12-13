# ADR 0451 — `uri_any_eq_not_in` cross-SAN exact-match negation

## Status

Accepted. Closes the "`uri_any_eq_not_in`
cross-SAN exact negation" follow-up from
ADR 0450 §Scope. Completes the cross-SAN
filter matrix.

## Context

ADR 0450 shipped `uri_any_prefix_not_in`,
leaving `uri_any_eq_not_in` as the symmetric
exact-match deferral. Operators who need to
drop activity for a single bad workload
identity (not a whole trust zone) via ANY
SAN now have a direct filter.

## Decision

Add one cross-SAN exact-match negation
filter:

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &uri_any_eq_not_in=spiffe://evil.example/sa/alice,spiffe://evil.example/sa/bob
```

- EXCLUDES entries where ANY SAN in
  `principal_sans` byte-exactly equals ANY
  configured value.
- Entries with no SANs are NOT excluded
  (absence-is-pass).
- URIs case-sensitive per RFC 3986.
- CSV trim + empty-set collapse mirror the
  rest of the filter family.
- Composes with other filters as AND.

### Cross-SAN matrix now complete

| Scope       | Positive         | Negative |
| ---         | ---              | --- |
| primary     | `uri_prefix`/`uri_prefix_in`/`uri_eq`/`uri_eq_in` | `uri_prefix_not_in`/`uri_not_eq`/`uri_not_eq_in` |
| any SAN     | `uri_any_prefix_in`(0448)/`uri_any_eq_in`(0449)  | `uri_any_prefix_not_in`(0450)/`uri_any_eq_not_in`(0451) |

Every URI-filter form in the primary column
has an any-SAN counterpart in the second
column. Operators can express any boolean
combination of inclusion/exclusion at
primary-SAN or any-SAN scope.

### TypeScript client

`api.auditTail(limit, { ..., uri_any_eq_not_in })`.

## Three integration tests

- `audit_tail_uri_any_eq_not_in_excludes_any_san_matching`
  — three-cert seed (alice=DNS+evil
  secondary, bob=cluster.local, carol=evil
  primary); `uri_any_eq_not_in=evil-alice-URI`
  drops alice (secondary match) AND carol
  (primary match).
- `audit_tail_uri_any_eq_not_in_preserves_no_san_entries`
  — no-SAN entry passes the cross-SAN
  exact negation (absence-is-pass witness).
- `audit_tail_uri_any_eq_not_in_vs_uri_not_eq_in_shows_scope`
  — comparative: primary-only negation
  keeps a cert whose secondary is the
  banned URI; cross-SAN negation drops it.

79 audit_tail_endpoint tests pass (was 76).

## Scope

**In scope:**
- One new `AuditTailParams.uri_any_eq_not_in`.
- One new `AuditTailFilters.uri_any_eq_not_in`.
- CSV parse + filter.
- One matcher branch.
- TS client filter addition.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **`uri_any_eq_not` single-value.** Covered
  by one-element `uri_any_eq_not_in`.
- **Case-insensitive URI match.** Rejected
  per RFC 3986.
- **Trust-domain gate matching any SAN.**
  Policy-layer concern.
- **Cross-OU-and-SAN joint predicates.**
  (e.g. "ou=analysts AND any SAN in
  cluster.local"). Current filter
  composition already covers this via AND
  of primitive filters; no new primitive
  needed.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 79
  tests (was 76), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Dashboards can now express the full
  cross-SAN inclusion/exclusion matrix in
  a single tail call.
