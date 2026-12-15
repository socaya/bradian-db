# ADR 0458 — `expected_prefix_not_in` audit tail negation

## Status

Accepted. Closes the "`expected_prefix_not_in`
negation" follow-up from ADR 0457 §Scope.

## Context

ADR 0457 shipped the positive membership
filter `expected_prefix_in`. Operators want
the symmetric exclusion ("show everything
EXCEPT rejections where cluster-a was
considered") to triage noise from a
specific federated zone during incident
response.

## Decision

Add one comma-separated membership
negation filter:

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &expected_prefix_not_in=spiffe://cluster-a.local/,spiffe://cluster-b.local/
```

- EXCLUDES entries whose structured
  `expected_prefixes` (ADR 0456) contains
  ANY configured value byte-exactly.
- Entries without `expected_prefixes`
  (every non-SPIFFE path) PASS
  (absence-is-pass, matching the ADR
  0432/0437/0439/0444/0450 pattern).
- CSV trim + empty-set collapse mirror
  the rest of the filter family.
- Composes with other filters as AND.

### Byte-exact comparison

Same reasoning as ADR 0457: the entries
are already self-describing
`"spiffe://<trust>/"` strings; byte-exact
match is unambiguous.

### Absence-is-pass

A SIEM query "show everything except
cluster-a rejections" should keep the
business `execute_rows` traffic. The
absence-is-pass convention makes that
work without an explicit
`action != "spiffe_rejected"` clause.

### TypeScript client

`api.auditTail(limit, { ..., expected_prefix_not_in })`.

## Three integration tests

- `audit_tail_expected_prefix_not_in_excludes_entries_with_listed_zone`
  — three rejections (cluster-a, cluster-b,
  multi-zone-a+b); `not_in=cluster-a`
  excludes entries 1 and 3, keeps 2.
- `audit_tail_expected_prefix_not_in_preserves_non_spiffe_entries`
  — execute_rows entry passes the negation
  (absence-is-pass witness).
- `audit_tail_expected_prefix_not_in_csv_union_excludes_either`
  — CSV union
  `cluster-a,cluster-b` excludes both;
  cluster-c entry remains.

85 audit_tail_endpoint tests pass (was 82).

## Scope

**In scope:**
- One new `AuditTailParams.expected_prefix_not_in`.
- One new `AuditTailFilters.expected_prefix_not_in`.
- CSV parse + filter.
- One matcher branch.
- TS client filter addition.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **Prefix-rather-than-exact match.**
  Same reasoning as ADR 0457: prefixes
  are self-describing full strings.
- **Only-ALL-prefixes match** (entry's
  allow-list exactly equals a set).
  Rarely useful; deferred.
- **Prometheus label by expected prefix.**
  Cardinality.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 85
  tests (was 82), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Incident-response dashboards can exclude
  a noisy allow-list zone with one tail
  call.
