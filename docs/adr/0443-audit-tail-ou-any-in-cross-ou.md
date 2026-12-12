# ADR 0443 — `ou_any_in` cross-OU audit tail filter

## Status

Accepted. Opens the "filter predicates against
the full OU set" follow-up from ADR 0442
§Scope.

## Context

ADR 0442 added `AuditEntry.principal_ou_all`
so audit JSONL can carry every OU from a
multi-OU Subject DN (e.g. `CN=alice,OU=analysts,
OU=finance,OU=remote`). The audit tail filter
family (ADR 0420/0430/0432/…) continued to
match only `principal_ou` (the FIRST OU).

Operators dashboarding "all activity touching
the finance role" couldn't use `ou_in=finance`
because a cert with `OU=analysts,OU=finance`
has `principal_ou=analysts` and is skipped.
Grepping JSONL post-hoc works but defeats the
cursor-paginated tail.

## Decision

Add one cross-OU union filter, deliberately
distinct from `ou_in`:

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &ou_any_in=finance,ops
    [&ou_case_insensitive=true]
```

- Entry passes iff ANY value in
  `principal_ou_all` matches ANY value in the
  configured set.
- Honours `ou_case_insensitive` (ADR 0433)
  the same way as every other OU filter.
- Composes with other filters as AND.
- CSV whitespace trimming + empty-set
  collapse mirror ADR 0430 `ou_in`.

### Why a NEW filter name, not an `ou_in` flag

`ou_in=finance` semantically means "primary
OU is finance." `ou_any_in=finance` means
"some OU on the cert is finance." Repurposing
`ou_in` to scan all OUs would:

- Silently change results for every existing
  dashboard that used it.
- Make the "primary OU equals X" query
  impossible to express.

Keeping them distinct lets operators pick the
right scope per query.

### Why not `ou_all_in` for intersection

"Every cert OU must be in the set" is a less
common dashboard need (does alice carry ONLY
finance/ops and nothing else?) and semantically
tricky — absent `principal_ou_all` means pass
or fail? Deferred until an operator reports
needing it.

### No negation form yet

`ou_any_not_in` (exclude certs touching these
OUs) is a natural follow-up. Deferred — the
existing `ou_not_in` on primary-OU plus
`ou_any_in` positive filter cover most
dashboarding patterns.

### TypeScript client

`api.auditTail(limit, { ..., ou_any_in })`.

## Three integration tests

- `audit_tail_ou_any_in_matches_any_cert_ou_in_the_set`
  — alice (`analysts, finance`), bob (`ops`),
  carol (`remote, finance`); `ou_any_in=finance`
  returns alice + carol.
- `audit_tail_ou_any_in_vs_ou_in_shows_the_scope_difference`
  — comparative: seed where alice has
  primary=finance and bob has secondary=finance;
  `ou_in=finance` → only alice;
  `ou_any_in=finance` → both. Explicit scope
  witness.
- `audit_tail_ou_any_in_honours_case_insensitive_flag`
  — `OU=Finance` on cert; filter `FINANCE` +
  `ou_case_insensitive=true` matches.

64 audit_tail_endpoint tests pass (was 61).

## Scope

**In scope:**
- One new `AuditTailParams.ou_any_in`.
- One new `AuditTailFilters.ou_any_in`.
- CSV parse + filter.
- One matcher branch (uses the existing
  `ou_eq` helper for case-sensitivity
  parity).
- TS client filter addition.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **`ou_all_in` intersection** — every cert
  OU in the set. Deferred; semantics tricky.
- **`ou_any_not_in` cross-OU negation.**
  Deferred — primary-OU `ou_not_in` plus
  this positive filter cover most needs.
- **`ou_any` single-value.** Covered by
  `ou_any_in=X` with one element.
- **Prometheus label by OU** — cardinality
  risk, same deferral as ADR 0442.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 64 tests
  (was 61), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Dashboards can now answer "what did any
  finance-tagged cert do today" with one
  filter call instead of post-processing
  JSONL.
