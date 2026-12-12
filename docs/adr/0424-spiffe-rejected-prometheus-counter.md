# ADR 0424 — `bradian_spiffe_rejected_total` Prometheus counter

## Status

Accepted. Closes the "Prometheus
`bradian_spiffe_rejected_total` counter" follow-
up from ADR 0423 §Scope.

## Context

ADR 0423 shipped per-request `spiffe_rejected`
audit entries. Dashboards aggregating these
require either parsing audit JSONL or a count
query on an SIEM, both too slow for real-time
alerting. Operators want a `rate()`-able metric
they can wire to Prometheus alert rules.

## Decision

Add one monotonic counter + Prometheus
exposition:

```rust
// ServerState
pub spiffe_rejected_total: AtomicU64,
```

The middleware bumps it with
`SeqCst fetch_add(1)` right before writing the
ADR 0423 audit entry and returning 403. The
counter sits on `ServerState` (not the
`WireServer`) because it's HTTP-middleware
scoped — the TCP wire path doesn't surface
SPIFFE URIs today.

The `/metrics` handler appends the counter
after the `MetricsRegistry` body and the
optional `wire_server.stats_prometheus()` body:

```text
# HELP bradian_spiffe_rejected_total requests rejected by the ADR 0422 SPIFFE strict-mode gate
# TYPE bradian_spiffe_rejected_total counter
bradian_spiffe_rejected_total 2
```

Independent from the wire-server exposition so
scrapers get the counter even when no
`WireServer` is attached.

### Why not reuse the wire-server registry

The wire-server's `stats_prometheus` surface is
tightly bound to the TCP wire path (session
counts, execute totals, per-principal bits).
Mixing an HTTP-middleware rejection counter into
it would blur the module boundary. The
HTTP-specific counter lives next to the HTTP-
specific `ServerState`.

### Operator usage

```yaml
# Prometheus alert
- alert: SpiffeRejectionSpike
  expr: rate(bradian_spiffe_rejected_total[5m]) > 0.1
  for: 10m
```

Combined with the ADR 0423 audit records,
operators see the rate + the per-event detail.

## Two integration tests

- `spiffe_rejected_prometheus_counter_bumps_on_strict_rejection`
  — two mismatched requests → `/metrics`
  carries `bradian_spiffe_rejected_total 2`.
- `spiffe_rejected_counter_stays_zero_when_no_rejections`
  — matching URI + no-URI requests → counter
  stays at 0. Fail-closed witness.

43 wire_execute_endpoint tests pass (was 41).

## Scope

**In scope:**
- One `AtomicU64` field on `ServerState`.
- One `fetch_add` in the auth middleware.
- One Prometheus exposition block appended to
  `/metrics`.
- Two integration tests.

**Out of scope — explicit follow-ups:**
- **Labels for cause breakdown.** Today the
  counter is a single scalar. If ADR 0422 later
  gains more rejection causes (e.g. a separate
  "untrusted header source"), a label
  `{cause="trust_domain"|"malformed"|...}`
  split would help dashboards distinguish.
  Deferred.
- **Per-attempted-trust-domain breakdown.** An
  operator debugging federation might want to
  see WHICH foreign trust-domain is being
  attempted. A label keyed on the `expected`
  prefix or the attempted URI's host would
  work; cardinality concerns if the attacker-
  controlled URI varies. Deferred.
- **Counter for the fail-soft suppress path
  (ADR 0418).** Currently only strict-mode
  rejections bump this counter — the ADR 0418
  silent suppress leaves no metric. A sibling
  `bradian_spiffe_suppressed_total` is a
  trivial addition if operators want visibility
  on the softer path too.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 43 tests
  (was 41), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- Operators running SPIFFE strict mode get a
  single-scalar rate signal for alerting; the
  per-request audit from ADR 0423 remains the
  investigation surface.
