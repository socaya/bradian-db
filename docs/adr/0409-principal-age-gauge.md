# ADR 0409 — Principal-age gauge in Prometheus

## Status

Accepted. Closes the "Principal-age gauge in
Prometheus" follow-up from ADR 0407 §Scope.

## Context

ADR 0407 shipped `prune_stale_principals(max_age_ms)`
as an operator-invoked TTL sweep. Choosing
`max_age_ms` was blind: operators had no way to
see the current distribution of principal idle
ages. §Scope flagged:

> **Principal-age gauge in Prometheus.** A
> `bradian_principal_age_ms` histogram would let
> operators see TTL pressure without having to
> guess the right `max_age_ms`. Deferred.

## Decision

Expose three Prometheus gauges capturing the
current age distribution of the per-principal
registry:

```
bradian_principal_age_ms_max   # oldest idle time
bradian_principal_age_ms_p50   # median idle time
bradian_principal_age_ms_p95   # 95th-percentile idle time
```

Age is `now_wall_clock_ms - entry.last_access_ms`
(from ADR 0407). A full histogram would be more
expressive but drag an extra dep and widen the
scrape; three gauges are the honest minimum that
lets an operator calibrate `max_age_ms`.

### API surface

New public method on `WireServer`:

```rust
pub fn principal_age_stats(&self) -> (u64, u64, u64, u64)
    // returns (count, max_age_ms, p50_age_ms, p95_age_ms)
```

Backing crate-private `PrincipalRegistry::age_stats(now_ms)`
returns a `PrincipalAgeStats` struct. O(n log n)
on the entry count (sort-then-pick); called from
the metrics scrape path, not the hot path.

### Percentile semantics

- `p50` = `ages[len / 2]` (upper-median; stable
  with Vec::sort).
- `p95` = `ages[floor(len * 0.95).min(len - 1)]`.
  A 10-entry registry's p95 is the 10th-oldest
  (index 9); a 20-entry registry's p95 is the
  19th-oldest.
- Empty registry → all four fields are 0.

### Prometheus text

Each gauge gets its own `# HELP` + `# TYPE` line
(exposition format §4.1). No labels — the
registry is a single bounded set, cardinality is
already covered by the existing per-principal
counters.

## Three unit tests

- `principal_age_stats_reports_zero_on_empty_registry`
  — empty case returns (0, 0, 0, 0).
- `principal_age_stats_reflects_backdated_entries`
  — three principals backdated by 1s/2s/3s →
  max near 3000ms (clamped to 3000-3500ms for
  wall-clock drift tolerance).
- `principal_age_stats_surfaces_in_prometheus_scrape`
  — the scrape text contains all three gauge
  names.

134 lib tests pass (was 131).

## Scope

**In scope:**
- One `PrincipalAgeStats` crate-private struct.
- One `PrincipalRegistry::age_stats` method
  (O(n log n), scrape-path only).
- One `WireServer::principal_age_stats` public
  tuple accessor.
- Three Prometheus text blocks in
  `stats_prometheus`.
- Three unit tests.

**Out of scope — explicit follow-ups:**
- **Full HDR histogram.** `bradian_principal_age_ms`
  as a Prometheus histogram with exponential
  buckets would let dashboards see the full
  shape, not just three percentiles. Deferred —
  the HDR-histogram follow-up from ADR 0374 §Scope
  covers the broader "replace fixed buckets with
  HDR" refactor; this ADR narrowly answers "how
  old are my principals?"
- **Age-conditional alerting rules.** A Grafana
  alert fires when `bradian_principal_age_ms_max
  > SLO` — the metric is in place; the alert rule
  is operator policy.
- **p99 / p99.9 percentiles.** Easy to add once
  an operator reports needing them. Not shipped
  speculatively.
- **Per-principal age telemetry (one gauge per
  label).** Cardinality concern — the ADR 0380
  bounded cap already puts an upper limit, but
  emitting age-per-principal multiplies the
  per-principal metric count by 1. Deferred until
  an operator reports the need.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --lib --locked`
  runs 134 tests (was 131), all passing.
- `cargo test --workspace --locked` remains green
  modulo the pre-existing jwks timing flake;
  clippy clean.
- Operators can now scrape three gauges to see
  the age distribution of tracked principals and
  calibrate their `prune_stale_principals`
  schedule accordingly.
