# ADR 0450 — `uri_any_prefix_not_in` cross-SAN prefix negation

## Status

Accepted. Closes half of the "cross-SAN
negation pair" follow-up from ADR 0449
§Scope.

## Context

ADR 0448 shipped `uri_any_prefix_in` for
cross-SAN positive prefix matching. The
symmetric negation lets operators build
"drop any activity touching the evil
trust zone via ANY SAN" dashboards — the
primary-only `uri_prefix_not_in` keeps a
cert whose SECONDARY SAN is in the
disallowed zone.

## Decision

Add one cross-SAN prefix negation filter:

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &uri_any_prefix_not_in=spiffe://evil.example/,spiffe://other-evil/
```

- EXCLUDES entries where ANY SAN in
  `principal_sans` starts with ANY
  configured prefix.
- Entries with no SANs are NOT excluded
  (absence-is-pass, matching ADR 0432 /
  0437 / 0439 / 0444 negations).
- CSV trim + empty-set collapse mirror
  the rest of the filter family.
- Composes with other filters as AND.

### Cross-SAN filter family status

| Scope       | Positive         | Negative |
| ---         | ---              | --- |
| primary     | `uri_prefix`/`uri_prefix_in`/`uri_eq`/`uri_eq_in` | `uri_prefix_not_in`/`uri_not_eq`/`uri_not_eq_in` |
| any SAN     | `uri_any_prefix_in`/`uri_any_eq_in` (0448/0449)   | `uri_any_prefix_not_in` (0450), **`uri_any_eq_not_in`** (next ADR) |

### TypeScript client

`api.auditTail(limit, { ..., uri_any_prefix_not_in })`.

## Three integration tests

- `audit_tail_uri_any_prefix_not_in_excludes_any_san_matching`
  — three-cert seed (alice=DNS+evil-SPIFFE,
  bob=cluster.local, carol=DNS-only);
  `uri_any_prefix_not_in=spiffe://evil.example/`
  drops alice; returns [bob, carol].
- `audit_tail_uri_any_prefix_not_in_preserves_no_san_entries`
  — no-SAN entry passes the cross-SAN
  negation (absence-is-pass witness).
- `audit_tail_uri_any_prefix_not_in_vs_uri_prefix_not_in_shows_scope`
  — comparative: `uri_prefix_not_in` keeps
  the cert whose primary is DNS (benign)
  but secondary is evil-SPIFFE; cross-SAN
  negation drops it.

76 audit_tail_endpoint tests pass (was 73).

## Scope

**In scope:**
- One new `AuditTailParams.uri_any_prefix_not_in`.
- One new `AuditTailFilters.uri_any_prefix_not_in`.
- CSV parse + filter.
- One matcher branch.
- TS client filter addition.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **`uri_any_eq_not_in` cross-SAN exact
  negation.** Next ADR; last piece of the
  cross-SAN symmetry matrix.
- **`uri_any_prefix_not`/single-value
  negation.** Covered by one-element
  `uri_any_prefix_not_in`.
- **Trust-domain gate matching any SAN.**
  Policy-layer concern.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 76
  tests (was 73), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Dashboards can now drop activity from
  any SAN matching a trust zone they want
  to exclude, without missing certs that
  hide the identity in a secondary SAN.
