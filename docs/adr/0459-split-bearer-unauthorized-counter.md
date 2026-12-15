# ADR 0459 — Split `bearer_unauthorized_total` into missing-vs-invalid sub-counters

## Status

Accepted. Closes the "Split missing-vs-
invalid counter" follow-up from ADR 0441
§Scope.

## Context

ADR 0441 shipped a single
`bradian_bearer_unauthorized_total` for both
ADR 0440 401 sub-cases (missing header,
wrong token). Both are important but have
different operational meaning:

- **Missing header**: probes, mis-configured
  clients, health-check scanners — expected
  background noise.
- **Invalid token**: potential credential
  scan — want to alert.

Operators aggregating on one metric can't
distinguish. The ADR 0441 §Scope flagged
the split as "same reasoning as ADR 0440;
deferred until needed."

## Decision

Add two sub-counters alongside the existing
aggregate:

| Metric | Bumps when |
| --- | --- |
| `bradian_bearer_unauthorized_total` (unchanged) | either path fires (aggregate) |
| `bradian_bearer_unauthorized_missing_total` (new) | no `Authorization` header |
| `bradian_bearer_unauthorized_invalid_total` (new) | header present, token not registered |

**Invariant**: `missing + invalid = total` at
every point in time (both sub-counters are
bumped under the same scope that bumps the
aggregate).

### Why keep the aggregate

Backward-compat for existing ADR 0441
dashboards + simplicity for operators who
just want one "something is wrong" signal.
The two Prometheus HELP lines cross-
reference the aggregate explicitly.

### No audit entries

Same reasoning as ADR 0440/0441: bearer
401s under probe load are too noisy;
needs the ADR 0428 dedup + rate-limit
design. Counters are the lightweight
observable.

## Three integration tests

- `bearer_unauthorized_missing_sub_counter_only_bumps_on_missing`
  — 3 missing-header 401s → aggregate 3,
  missing 3, invalid 0.
- `bearer_unauthorized_invalid_sub_counter_only_bumps_on_wrong_token`
  — 2 wrong-token 401s → aggregate 2,
  missing 0, invalid 2.
- `bearer_unauthorized_sum_invariant_holds_under_mixed_traffic`
  — 2 missing + 3 invalid → aggregate 5,
  missing 2, invalid 3 (invariant
  witness).

89 wire_execute_endpoint tests pass (was 86).

## Scope

**In scope:**
- Two new `AtomicU64` fields on
  `ServerState`.
- Two counter bumps in
  `auth::require_bootstrap_admin` beside
  the existing aggregate bumps.
- Two HELP+TYPE+value blocks in
  `/metrics`.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **Separate code for missing vs invalid
  in the 401 JSON body.** ADR 0440 §Scope
  deferral; operators branching on the
  body's message distinguish already.
- **Prometheus label-based split instead
  of parallel counters.** Doesn't apply —
  a label `cause=missing/invalid` is also
  valid, but parallel counters match the
  ADR 0424/0425 shape for consistency.
- **Audit on bearer 401.** Still blocked
  on dedup/rate-limit design.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 89
  tests (was 86), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- `/metrics` now exposes a 6-counter
  auth-rejection panel: SPIFFE strict/soft
  + bearer aggregate + bearer missing +
  bearer invalid + role forbidden.
  Operators can alert on
  `rate(bradian_bearer_unauthorized_invalid_total[5m])`
  for credential-scan patterns without
  the probe noise burying it.
