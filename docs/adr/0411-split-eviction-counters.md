# ADR 0411 — Split LRU/TTL eviction counters

## Status

Accepted. Closes the "Separate TTL-vs-LRU
eviction counter" follow-up from ADR 0407 §Scope.

## Context

ADR 0406 (LRU) and ADR 0407 (TTL) both bumped the
same `bradian_principal_evictions_total` counter.
Operators couldn't tell whether their cap was
about to be hit (LRU pressure, raise the cap) or
their TTL was too aggressive (TTL pressure,
raise `max_age_ms`). ADR 0407 §Scope:

> **Separate counter for TTL vs LRU evictions.**
> Both bump `bradian_principal_evictions_total`
> today. Splitting into `_lru` and `_ttl`
> suffixes is a dashboard-breaking change
> deferred until an operator reports needing to
> distinguish them.

Dashboard-breaking is avoidable: keep the
aggregate counter as the sum, add two sibling
metrics for the split.

## Decision

Internal state: `PrincipalRegistry.evictions`
splits into `evictions_lru` + `evictions_ttl`.
The public `evictions()` method returns the sum
for backward compatibility.

New public accessors on `WireServer`:

```rust
pub fn principal_evictions_lru(&self) -> u64
pub fn principal_evictions_ttl(&self) -> u64
```

The pre-0411 `principal_evictions()` is
unchanged — returns the sum.

Prometheus text grows two new counters:

```
bradian_principal_evictions_total        {sum, unchanged}
bradian_principal_evictions_lru_total    {NEW}
bradian_principal_evictions_ttl_total    {NEW}
```

Existing Grafana dashboards keep working on the
aggregate; operators who want to distinguish
causes query the split counters.

## Three unit tests

- `lru_evictions_only_bump_the_lru_counter` —
  cap=1, three inserts in sequence → 2 LRU
  evictions, 0 TTL, 2 aggregate.
- `ttl_evictions_only_bump_the_ttl_counter` —
  insert alice, backdate, `prune_stale_principals(5000)`
  → 0 LRU, 1 TTL, 1 aggregate.
- `split_eviction_counters_surface_in_prometheus_scrape`
  — scrape contains all three counter names;
  aggregate name is matched with a trailing space
  so it doesn't prefix-match the split counters.

137 lib tests pass (was 134).

## Scope

**In scope:**
- One field rename + split in
  `PrincipalRegistry`.
- Two `pub(crate)` accessor methods (`evictions_lru`,
  `evictions_ttl`).
- Two `pub` accessor methods on `WireServer`.
- Two new Prometheus counters alongside the
  aggregate.
- Three unit tests.

**Out of scope — explicit follow-ups:**
- **Separate cause label on the aggregate.** An
  alternative was to replace the aggregate with
  `bradian_principal_evictions_total{cause="lru"|"ttl"}`.
  Rejected because it would break existing
  non-label-aware dashboards.
- **Eviction-rate histograms.** A
  `bradian_principal_evictions_rate_per_hour`
  gauge would let Grafana alert on sudden
  spikes. Deferred — operators can compute from
  the counters via `rate()`.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --lib --locked`
  runs 137 tests (was 134), all passing.
- `cargo test --workspace --locked` remains green
  modulo the pre-existing jwks timing flake;
  clippy clean.
- Operators can now distinguish LRU cap pressure
  from TTL sweep pressure without parsing audit
  logs.
- Backward-compat preserved:
  `bradian_principal_evictions_total` is still
  exposed with its aggregate semantics.
