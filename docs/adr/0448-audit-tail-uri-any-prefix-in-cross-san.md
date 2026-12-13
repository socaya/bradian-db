# ADR 0448 — `uri_any_prefix_in` cross-SAN prefix audit tail filter

## Status

Accepted. Opens the "cross-SAN audit tail
filters" follow-up from ADR 0447 §Scope.

## Context

ADR 0447 exposed `principal_sans` so audit
JSONL can carry every SAN from a multi-SAN
cert. But every existing URI filter
(`uri_prefix`, `uri_prefix_in`, `uri_eq`,
`uri_eq_in`, `uri_not_eq`, `uri_not_eq_in`,
`uri_prefix_not_in`) continued to match only
`principal_uri` — the first SAN.

Dashboards for "activity touching the
cluster.local SPIFFE zone" missed every cert
whose primary SAN was DNS, even when the
secondary SAN was a cluster.local SPIFFE ID
(common with proxies that forward DNS first
for backward-compat).

ADR 0447 §Scope flagged cross-SAN filters as
the natural follow-up — mirror of ADR
0443/0444's cross-OU pattern.

## Decision

Add one cross-SAN union prefix filter:

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &uri_any_prefix_in=spiffe://cluster.local/,https://
```

- Entry passes iff ANY value in
  `principal_sans` starts with ANY value in
  the configured set.
- Absent-SAN entries FAIL (positive filter
  requires a hit), matching `uri_prefix_in`
  / `uri_eq_in` semantics.
- CSV whitespace trim + empty-set collapse
  mirror the rest of the filter family.
- Composes with other filters as AND.

### Why a new name, not an `uri_prefix_in` flag

Same reasoning as ADR 0443 `ou_in` vs
`ou_any_in`: `uri_prefix_in=spiffe://x` means
"primary SAN starts with…"; `uri_any_prefix_in`
means "some SAN starts with…". Repurposing
the existing filter would silently change
every current dashboard.

### Only prefix in this slice

The symmetric follow-ups — `uri_any_eq_in`
(cross-SAN exact), `uri_any_prefix_not_in`
(cross-SAN prefix negation) — are deferred
per the same pattern ADR 0443 used
(positive first, negation and exact next).

### TypeScript client

`api.auditTail(limit, { ..., uri_any_prefix_in })`.

## Three integration tests

- `audit_tail_uri_any_prefix_in_matches_any_san_with_prefix`
  — alice(DNS primary, SPIFFE secondary),
  bob(DNS only), carol(SPIFFE only);
  `uri_any_prefix_in=spiffe://cluster.local/`
  returns alice + carol.
- `audit_tail_uri_any_prefix_in_vs_uri_prefix_in_shows_scope_difference`
  — comparative: same seed where
  `uri_prefix_in=spiffe://...` returns only
  the cert with SPIFFE-primary, while
  `uri_any_prefix_in=spiffe://...` returns
  both (explicit scope witness).
- `audit_tail_uri_any_prefix_in_excludes_no_san_entries`
  — bearer-only / no-SAN entry can't satisfy
  the positive cross-SAN filter.

70 audit_tail_endpoint tests pass (was 67).

## Scope

**In scope:**
- One new `AuditTailParams.uri_any_prefix_in`.
- One new `AuditTailFilters.uri_any_prefix_in`.
- CSV parse + filter.
- One matcher branch.
- TS client filter addition.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **`uri_any_prefix_not_in` cross-SAN
  negation.** Symmetric with ADR 0432's
  prefix negation; deferred one ADR.
- **`uri_any_eq_in` cross-SAN exact-match
  union.** Symmetric with ADR 0438's exact
  union; deferred one ADR.
- **`uri_any_eq` single-value cross-SAN.**
  Covered by `uri_any_eq_in=X` with one
  element.
- **Trust-domain gate matching any SAN.**
  Policy-layer concern, deferred per ADR
  0447.
- **Prometheus SAN label.** Cardinality.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 70
  tests (was 67), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Dashboards can now answer "activity
  touching trust zone X via ANY SAN" with
  one filter call, not post-processing the
  JSONL.
