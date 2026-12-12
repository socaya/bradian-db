# ADR 0444 — `ou_any_not_in` cross-OU audit tail negation

## Status

Accepted. Closes the "`ou_any_not_in`
cross-OU negation" follow-up from ADR 0443
§Scope.

## Context

ADR 0443 shipped `ou_any_in` for cross-OU
positive matching. The symmetric negation
(exclude any cert touching a given OU) was
deferred because primary-OU `ou_not_in` plus
positive `ou_any_in` covered most patterns.
An operator building a "non-finance activity"
dashboard found the gap:

- `ou_not_in=finance` keeps certs like
  `OU=analysts,OU=finance` because primary is
  analysts.
- Chaining filters doesn't help — AND only.

## Decision

Add one cross-OU negation filter:

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &ou_any_not_in=finance,ops
    [&ou_case_insensitive=true]
```

- EXCLUDES entries where ANY value in
  `principal_ou_all` matches ANY configured
  value.
- Entries with no OUs are NOT excluded
  (absence-is-pass, matching ADR 0432/0437/
  0439 negations).
- Honours `ou_case_insensitive` (ADR 0433).
- Composes with other filters as AND.
- CSV whitespace trimming + empty-set
  collapse mirror ADR 0443.

### Semantics parity

Completes the cross-OU filter pair:

|          | positive   | negative          |
| ---      | ---        | ---               |
| primary  | `ou`/`ou_in` | `ou_not_in`     |
| any      | `ou_any_in` | `ou_any_not_in`  |

### No `ou_all_in` / `ou_all_not_in` yet

Still deferred per ADR 0443 §Scope: "every
cert OU in the set" semantics are tricky with
absent OUs and rarely requested.

### TypeScript client

`api.auditTail(limit, { ..., ou_any_not_in })`.

## Three integration tests

- `audit_tail_ou_any_not_in_excludes_any_cert_touching_set`
  — three-cert seed (alice=analysts,finance /
  bob=ops / carol=remote,finance);
  `ou_any_not_in=finance` returns only `[bob]`.
- `audit_tail_ou_any_not_in_preserves_absent_ou_entries`
  — bearer-only / no-OU entry passes the
  negation (absence-is-pass witness).
- `audit_tail_ou_any_not_in_honours_case_insensitive_flag`
  — `OU=Finance` on cert + filter `FINANCE` +
  `ou_case_insensitive=true` → drops alice.

67 audit_tail_endpoint tests pass (was 64).

## Scope

**In scope:**
- One new `AuditTailParams.ou_any_not_in`.
- One new `AuditTailFilters.ou_any_not_in`.
- CSV parse + filter.
- One matcher branch (reuses `ou_eq` for
  case-sensitivity parity).
- TS client filter addition.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **`ou_all_in` intersection** — same as
  ADR 0443 §Scope deferral.
- **`ou_all_not_in` universal negation.**
  "Every OU on the cert is in the set" is
  the same tricky absence case as
  `ou_all_in`; deferred.
- **Prometheus OU label** — cardinality.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 67 tests
  (was 64), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Cross-OU filter family is now fully
  symmetric (any/any-not × in/not-in × OU
  positive/negative); operators can express
  any multi-OU inclusion/exclusion rule in
  one tail call.
