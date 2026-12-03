# ADR 0380 — Bounded per-principal registry

## Status

Accepted. Closes the explicit ADR 0379 follow-up:

> **Bounded LRU cap** on the per-principal map.
> Important before shipping to a rotating-token
> deployment.

The raw HashMap introduced in ADR 0379 grew forever.
This slice puts a configurable cap on it and a FIFO
eviction policy.

## Context

ADR 0379 shipped per-principal stats with an unbounded
`HashMap<String, Arc<ServerCounters>>`. Fine for
small-N deployments where the principal set is a short
closed list (a handful of ops users, service accounts,
mTLS cert CNs). Dangerous in a rotating-token
deployment where every new token issues a new
principal string — the map would accumulate entries
until the process ran out of memory.

The ADR 0379 doc explicitly deferred this:

> Cardinality note: the backing map grows for every
> new principal id the server has ever seen; a
> bounded LRU cap is a dedicated follow-up when a
> real multi-tenant deployment surfaces the risk.

## Decision

Wrap the backing map in a `PrincipalRegistry` with a
configurable `cap` and FIFO eviction:

```rust
pub(crate) struct PrincipalRegistry {
    pub(crate) inner: HashMap<String, Arc<ServerCounters>>,
    order: VecDeque<String>,
    cap: usize,
}

impl PrincipalRegistry {
    pub(crate) fn with_cap(cap: usize) -> Self { ... }
    pub(crate) fn cap(&self) -> usize { self.cap }
    pub(crate) fn get_or_insert(&mut self, who: &str) -> Arc<ServerCounters> {
        if let Some(c) = self.inner.get(who) { return c.clone(); }
        if self.inner.len() >= self.cap {
            if let Some(evict) = self.order.pop_front() {
                self.inner.remove(&evict);
            }
        }
        /* insert into inner + push to order; return Arc */
    }
}
```

Public builders on `WireServer`:

```rust
pub fn with_max_tracked_principals(self, cap: usize) -> Self;
pub fn max_tracked_principals(&self) -> usize;
```

Default cap: **1024**. Operator value trades off:

- **Too low** → recent principals evict each other
  while an admin dashboard is reading — flapping.
- **Too high** → unbounded-ish growth under adversarial
  token rotation.

1024 handles thousands-of-queries-per-second /
hundreds-of-distinct-principals deployments without
either failure mode. A deployment with tens of
thousands of simultaneous active users rotates the
cap up.

### Why FIFO, not true LRU

- **Hot-path cost**: FIFO requires no bookkeeping on
  lookup. True LRU needs to move the accessed entry to
  the head of an access-order list on every Execute,
  which doubles the per-Execute hashmap work.
- **No new dependency**: a `VecDeque<String>` siblings
  to the `HashMap` covers it. A proper LRU crate (`lru`,
  `schnellru`) would be marginal value for this surface.
- **Operator value is similar**: "recently seen"
  vs. "first seen" are both reasonable retention
  policies when the bound is 3-4 orders of magnitude
  above the expected working set.

### Cap zero is clamped

A zero cap would make the hot path thrash — every
Execute inserts + immediately evicts the same entry.
`with_cap(0)` clamps to `cap: 1`. Documented in the
builder.

## Scope

**In scope:**
- `PrincipalRegistry` struct with FIFO eviction.
- `WireServer::with_max_tracked_principals(cap)`
  builder + `max_tracked_principals()` getter.
- Default cap of 1024.
- Hot-path change in `principal_counters(who)`:
  the inline HashMap lookup is replaced by
  `registry.get_or_insert(who)`.
- Snapshot path in `stats_by_principal`: iterates
  `g.inner` directly since the `order` deque is for
  eviction only.
- 3 new tests (112 wire tests total):
  1. `principal_registry_evicts_oldest_insert_when_cap_is_hit`
     — four principals against a cap of 3; the first
     one (alice) is evicted when dave arrives.
  2. `principal_registry_cap_zero_is_clamped_to_one` —
     `with_max_tracked_principals(0)` ⇒
     `max_tracked_principals() == 1`.
  3. `principal_registry_repeat_lookup_doesnt_evict_or_reorder`
     — looking up an existing principal doesn't move
     them in the FIFO order (proves it's INSERT
     order, not ACCESS order).

**Out of scope** (dedicated follow-ups):
- **True LRU.** If operator value of "recently seen"
  outweighs the hot-path cost of per-access bookkeeping,
  swap the VecDeque for a linked-list LRU.
- **Per-principal TTL.** Entries expire after N minutes
  of inactivity. Would need a background task or
  a passive sweep on each snapshot. Separate slice.
- **Prometheus per-principal labels.** Still gated on
  bounded cardinality — this ADR delivers the cap,
  which removes the blocker. Future slice can expose
  the labels without exploding cardinality.
- **Eviction metric.** A counter of how many
  principals have been evicted; useful if an operator
  wants to know they need to raise the cap. Trivial
  to add later.

## Consequences

- Unbounded map → bounded map. A rotating-token
  deployment no longer grows the per-principal map
  forever.
- Hot-path cost: same as ADR 0379 in the common case
  (hashmap lookup under mutex); the `>= cap` branch
  only runs on first-use of each principal.
- The ADR 0379 remaining-work list is one item
  shorter; ADR 0375's "Prometheus per-principal labels"
  is now unblocked.
- 112 wire tests pass; workspace green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`.
