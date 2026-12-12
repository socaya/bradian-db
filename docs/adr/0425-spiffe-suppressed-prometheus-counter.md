# ADR 0425 — `bradian_spiffe_suppressed_total` Prometheus counter

## Status

Accepted. Closes the "sibling
`bradian_spiffe_suppressed_total` for the
fail-soft path" follow-up from ADR 0424 §Scope.

## Context

ADR 0424 shipped `bradian_spiffe_rejected_total`
for the ADR 0422 strict-mode 403 path. The ADR
0418 fail-soft suppress path (default when
strict-mode isn't flipped on) still had no
metric — operators running the default couldn't
see how often the trust-domain gate was silently
dropping URIs.

§Scope flagged:

> **Counter for the fail-soft suppress path
> (ADR 0418).** Currently only strict-mode
> rejections bump this counter — the ADR 0418
> silent suppress leaves no metric. A sibling
> `bradian_spiffe_suppressed_total` is a
> trivial addition if operators want visibility
> on the softer path too.

Shipping the sibling.

## Decision

Add one `AtomicU64` counter + one `/metrics`
block:

```rust
// ServerState
pub spiffe_suppressed_total: AtomicU64,
```

The middleware bumps it on the fail-soft
suppress path (where today's default drops the
URI but serves the request). Strict-mode
rejections continue to bump `spiffe_rejected_total`
only — the two counters are mutually exclusive,
so a Grafana dashboard can tell at a glance
which mode the server is running under:

```
# HELP bradian_spiffe_suppressed_total URIs dropped by the ADR 0418 fail-soft trust-domain gate (request still served)
# TYPE bradian_spiffe_suppressed_total counter
bradian_spiffe_suppressed_total 3
```

### Operator usage

Comparing the two counters tells operators:

- **Would-be-pressure estimate.** If an operator
  currently running fail-soft wants to flip to
  strict mode, `bradian_spiffe_suppressed_total`'s
  rate IS the 403 rate they'd see post-flip.
- **Config regression signal.** A sudden jump in
  the suppress rate under steady traffic
  suggests a proxy config change forwarded
  different URIs than expected.

## Two integration tests

- `spiffe_suppressed_counter_bumps_on_fail_soft_drop`
  — default mode + three mismatched requests →
  all 200, counter at 3, rejection counter at 0.
- `spiffe_suppressed_stays_zero_in_strict_mode`
  — strict mode + mismatched → 403; suppress
  counter stays at 0, rejection counter at 1.
  Mutual-exclusivity witness.

45 wire_execute_endpoint tests pass (was 43).

## Scope

**In scope:**
- One `AtomicU64` field on `ServerState`.
- One `fetch_add` in the auth middleware's
  fail-soft branch.
- One Prometheus exposition block appended to
  `/metrics`.
- Two integration tests.

**Out of scope — explicit follow-ups:**
- **Audit on suppress.** Today the suppress
  path is silent (no audit entry). A sibling
  `spiffe_suppressed` audit action would mirror
  ADR 0423. Deferred until operators report
  needing per-request suppress trace; the
  counter is enough for rate-based alerting.
- **Label breakdown per attempted trust-domain.**
  Same cardinality concerns as ADR 0424's
  follow-up; deferred.
- **nginx SAN URI suppress attribution.** The
  counter doesn't distinguish Envoy XFCC vs
  nginx SAN URI paths — both bump the same
  scalar. A `{source="xfcc"|"san_uri"}` label
  split is trivial if operators care.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 45 tests
  (was 43), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- Operators running the ADR 0418 fail-soft
  default now have a metric for the drop rate.
  Combined with the ADR 0424 rejection counter,
  dashboards tell the full trust-domain-gate
  story at a glance.
