# ADR 0431 — `uri_prefix_in` CSV union filter on `/audit/tail`

## Status

Accepted. Closes the "Multiple URI prefixes"
follow-up from ADR 0429 §Scope.

## Context

ADR 0429 shipped single-value `uri_prefix`. SPIFFE
federation deployments need to accept multiple
trust zones at once — e.g. a central audit
console dashboard showing both the local
`spiffe://cluster.local/` and a peer
`spiffe://peer.cluster/`.

ADR 0429 §Scope:

> **Multiple URI prefixes (union).** Operators
> running multi-zone federations might want
> `uri_prefix=spiffe://cluster.local/,spiffe://peer.cluster/`.
> Current single-value is enough for most
> deployments.

Symmetric with ADR 0430's `ou_in` — same
pattern, same parsing, same no-URI exclusion.

## Decision

New param `uri_prefix_in` taking CSV:

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &uri_prefix_in=spiffe://zone-a/,spiffe://zone-b/
```

- Entries whose `principal_uri` starts with ANY
  of the listed prefixes match.
- No-URI entries excluded.
- Whitespace trimmed, empty tokens dropped,
  empty final list treated as no-filter.
- Preserves ADR 0429's single-value `uri_prefix`.

Same CSV parsing + list handling as ADR 0430's
`ou_in`, so operators get a consistent config
surface across the two list-value filters.

## Three integration tests

- `audit_tail_uri_prefix_in_matches_multiple_trust_zones`
  — zone-a + zone-b + zone-c + no-URI;
  `uri_prefix_in=zone-a,zone-b` returns just
  the two federation members.
- `audit_tail_uri_prefix_in_excludes_entries_without_uri`
- `audit_tail_uri_prefix_in_trims_whitespace`
  — `" zone-a ,, zone-b "` still works.

42 audit_tail_endpoint tests pass (was 39).

## Scope

**In scope:**
- One new `AuditTailParams.uri_prefix_in`
  field.
- One new `AuditTailFilters.uri_prefix_in`
  (pre-split `Vec<String>`).
- One matcher branch.
- TS client filter addition.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **URI eq filter.** ADR 0429 §Scope still
  deferred — exact match by passing full
  workload ID as prefix with trailing slash
  works for most cases.
- **Negation (`uri_prefix_not_in`).**
  Symmetric with ADR 0430's `ou_not_in`; both
  deferred.
- **Combined OR across `ou_in` and
  `uri_prefix_in`.** Currently both compose as
  AND. OR across categories (e.g.
  `(ou=analysts OR uri=spiffe://ext/)`) would
  need a richer query grammar.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 42 tests
  (was 39), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Federation dashboards can now show multiple
  trust zones in a single tail without
  double-querying.
