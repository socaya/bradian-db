# ADR 0460 — Prometheus counter for ADR 0453 match-any-SAN rewrites

## Status

Accepted. Closes the "separate counter for
secondary-SAN matches" follow-up from ADR
0452 §Scope.

## Context

ADR 0452 + 0453 shipped the opt-in match-any
fallback: when the primary SAN isn't in the
trust zone but a secondary is, the request
passes and `principal_uri` is rewritten.
Operators enabling this feature needed
visibility: is the fallback firing
occasionally (the rare cross-boundary cert)
or constantly (the proxy is consistently
putting a non-trusted SAN first)?

ADR 0452 §Scope flagged this as "low signal;
deferred" — but with ADR 0454 federation and
ADR 0448-0451 cross-SAN dashboards, knowing
how often the fallback exercises is
operationally meaningful. A high rate
indicates proxy misconfiguration an
operator can fix.

## Decision

Add one Prometheus counter:

```
bradian_spiffe_rewrote_principal_uri_total
```

- Bumps every time the ADR 0453 rewrite
  branch fires (primary did NOT match, a
  secondary SAN did, `principal_uri` gets
  replaced).
- Independent of
  `bradian_spiffe_rejected_total` /
  `_suppressed_total`: those count FAIL
  paths; this counts a specific PASS path.
- Independent of `execute_rows` counters in
  audit: Prometheus metric is a lightweight
  observable without JSONL parsing.

### Operator interpretation

- **Zero**: either ADR 0452 opt-in is off, or
  every cert's primary SAN is trusted (ideal).
- **Low rate**: occasional federated or
  cross-boundary workload — expected.
- **High rate ≈ total admitted requests**:
  the proxy is consistently putting a
  non-trusted SAN first. Fix the proxy
  config to reorder SANs.

### Why not an audit entry

The pass path already writes `execute_rows`
(or the matching action). A duplicate
"rewrote" entry would double audit volume
for every request in this mode. Operators
investigating a specific request can
compare `principal_uri` against
`principal_sans[0]` in the existing audit
entry; the counter is the aggregate signal.

## Three integration tests

- `spiffe_rewrote_counter_bumps_on_match_any_fallback`
  — flag ON + DNS primary + SPIFFE secondary
  × 2 → counter = 2.
- `spiffe_rewrote_counter_does_not_bump_on_primary_match`
  — flag ON + SPIFFE primary → counter = 0
  (primary-match no-op witness).
- `spiffe_rewrote_counter_does_not_bump_when_match_any_off`
  — flag OFF + SPIFFE primary → counter = 0
  (rewrite branch unreachable witness).

92 wire_execute_endpoint tests pass (was 89).

## Scope

**In scope:**
- One new `ServerState.spiffe_rewrote_principal_uri_total:
  AtomicU64`.
- One `fetch_add` in the ADR 0453 rewrite
  branch.
- One HELP+TYPE+value block in `/metrics`.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **Separate counter for each matched
  secondary SAN** (by zone). Cardinality
  risk; operators have the audit entry's
  `principal_uri` for forensics.
- **Histogram of fallback latency.** The
  branch is sub-microsecond; a histogram
  would be noise.
- **Audit entry labeled "rewrite" vs
  "primary".** The audit already carries
  both `principal_uri` and
  `principal_sans`; operators can derive.
- **Alert rule template.** Operator-config
  concern.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 92
  tests (was 89), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- `/metrics` now exposes a 7-counter
  auth-related panel. Federation
  deployments can alert on
  `rate(bradian_spiffe_rewrote_principal_uri_total[5m])`
  to catch proxy-config regressions.
