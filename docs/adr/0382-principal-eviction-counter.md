# ADR 0382 — Principal eviction counter + cap metric

## Status

Accepted. Closes the explicit ADR 0380 follow-up:

> **Eviction metric.** A counter of how many principals
> have been evicted; useful if an operator wants to
> know they need to raise the cap. Trivial to add later.

Operators now have a signal that the `PrincipalRegistry`
cap has kicked in, and a visible gauge of the configured
cap value.

## Context

ADR 0380 bounded the per-principal registry at a
configurable `max_tracked_principals` (default 1024)
with FIFO eviction. Silently dropping entries is the
right correctness choice; silent drops without
observability is the wrong operator experience — when
`stats_by_principal()` returns a map smaller than the
set the operator expects, there's no way to tell
whether the cap kicked in or the missing principals
simply never made a request.

## Decision

### Counter inside `PrincipalRegistry`

Add a monotone `evictions: u64` field. The
`get_or_insert` method bumps it (with
`saturating_add(1)`) *after* the actual
`inner.remove` succeeds, so a reader sees
`evictions >= N` only when at least N principals
were truly dropped.

```rust
pub(crate) fn evictions(&self) -> u64 { self.evictions }
```

### Public API

```rust
impl WireServer {
    pub fn principal_evictions(&self) -> u64;
}
```

Snapshot read under the registry mutex; no new locking.

### Prometheus exposition

Two additional lines in `stats_prometheus()`:

```
# HELP bradian_principal_evictions_total principals evicted by the ADR 0380 FIFO cap
# TYPE bradian_principal_evictions_total counter
bradian_principal_evictions_total 42

# HELP bradian_principal_cap configured maximum number of tracked principals
# TYPE bradian_principal_cap gauge
bradian_principal_cap 1024
```

Having both lets an operator write an alert like
"warn when `bradian_principal_evictions_total >
bradian_principal_cap`" — i.e. the registry has turned
over at least once, suggesting the cap is tight.

### Why counter, not rate

A rate (evictions per minute) would need wall-clock
state the server doesn't carry. Prometheus turns a
monotone counter into a rate at query time via
`rate(bradian_principal_evictions_total[5m])`. The
server's job is to expose the monotone number;
derivation lives in the scraper.

## Scope

**In scope:**
- `evictions: u64` field on `PrincipalRegistry` +
  `evictions()` accessor.
- `WireServer::principal_evictions()` public method.
- Two new Prometheus metrics
  (`bradian_principal_evictions_total` counter and
  `bradian_principal_cap` gauge).
- 1 new test (116 wire tests total):
  `principal_evictions_counter_bumps_when_cap_fires`
  — zero on fresh server; stays zero while below
  cap; bumps by one per eviction; cache-hit lookup
  doesn't bump; Prometheus emits with correct
  HELP/TYPE and the expected count.

**Out of scope** (dedicated follow-ups):
- **Eviction timestamp.** A histogram of "how long a
  principal survived before being evicted". Needs
  per-entry wall-clock bookkeeping. Separate slice.
- **Per-principal eviction attribution.** "Alice was
  evicted at T" — valuable for debugging, costly to
  track. Separate slice.
- **Grafana alert templates.** Out of scope for the
  server; in scope for ops documentation.

## Consequences

- An operator seeing non-zero
  `bradian_principal_evictions_total` knows the cap
  has kicked in; comparing to
  `bradian_principal_cap` tells them how aggressive
  the turnover is.
- Zero overhead on the hit path (the counter only
  bumps when an eviction actually happens).
- The ADR 0380 remaining-work list is one item
  shorter.
- 116 wire tests pass; workspace green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`.
