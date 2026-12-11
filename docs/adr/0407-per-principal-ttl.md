# ADR 0407 — Per-principal TTL via `prune_stale_principals`

## Status

Accepted. Closes the "Per-principal TTL" follow-
up from ADR 0406 §Scope.

## Context

ADR 0406 shipped LRU eviction on cap-overflow —
but only on overflow. A deployment that never
reaches the 1024-entry cap keeps every principal's
counters indefinitely. Operators watching a
"currently active" dashboard still see entries
from last week's one-off rotating-token jobs.

ADR 0406 §Scope flagged:

> **Per-principal TTL.** A stale principal that
> stops seeing traffic lingers until either the
> cap forces eviction or the server restarts.
> Adding a TTL (e.g. drop entries whose
> `access_token`-age exceeds N) is a separate
> slice.

## Decision

Add one method on `WireServer`:

```rust
pub fn prune_stale_principals(&self, max_age_ms: u64) -> u64
```

Returns the count of entries dropped. Operators
call it from a background task on a configurable
tick (1-minute cron, systemd timer, sidecar
scheduler) with their chosen `max_age_ms`. The
server itself does not auto-schedule — explicit
operator policy keeps the hot path cheap.

### Mechanism

Each `PrincipalEntry` now carries a second field
alongside `access_token`:

```rust
pub struct PrincipalEntry {
    pub counters:       Arc<ServerCounters>,
    pub access_token:   u64,  // ADR 0406, monotonic counter for LRU
    pub last_access_ms: i64,  // ADR 0407, wall-clock ms for TTL
}
```

`get_or_insert` updates both on every touch.
`prune_older_than(threshold_ms)` scans entries,
removes those whose `last_access_ms <
threshold_ms`, bumps the ADR 0382 eviction counter
once per removal.

### Why two fields

- `access_token` is a monotonic counter with no
  clock semantics. Two accesses in the same
  millisecond are strictly ordered under LRU —
  important for correctness.
- `last_access_ms` is wall-clock milliseconds.
  Two accesses in the same millisecond compare
  equal — fine for TTL (both are "young") but
  wrong for LRU.

Keeping them separate preserves LRU correctness
and enables TTL cleanly.

### Eviction counter

`WireServer::principal_evictions()` and the
Prometheus counter
`bradian_principal_evictions_total` bump on TTL
eviction, same as on LRU cap-overflow eviction.
Dashboards don't distinguish the two paths today;
future work (ADR 0406 §Scope's "age telemetry
gauge") can split them.

## Three new unit tests

- `prune_stale_principals_drops_entries_older_than_threshold`
  — insert alice, backdate her `last_access_ms`
  by 10s, insert bob (fresh), prune with
  `max_age_ms=5_000` → alice dropped, bob stays,
  eviction counter bumps.
- `prune_stale_principals_is_noop_when_nothing_is_stale`
  — nothing older than 1h → returns 0, counter
  unchanged, map intact.
- `prune_stale_principals_drops_multiple_in_one_call`
  — backdate alice/bob/carol by 60s, insert dave
  fresh, prune with 30s → three dropped, dave
  stays, counter bumped by 3.

131 lib tests pass (was 128).

## Scope

**In scope:**
- One `PrincipalEntry` field + per-touch write.
- One `prune_older_than` method on
  `PrincipalRegistry`.
- One `prune_stale_principals` method on
  `WireServer` + `wall_clock_ms` helper.
- Three unit tests.

**Out of scope — explicit follow-ups:**
- **Self-scheduling TTL sweep.** The server does
  NOT auto-call `prune_stale_principals`;
  operators must invoke it. A built-in ticker
  would drag `tokio::spawn` into the registry
  and conflict with non-tokio
  (test / bench / embedded) consumers. Deferred;
  operators plug the method into their chosen
  scheduler.
- **Separate counter for TTL vs LRU evictions.**
  Both bump `bradian_principal_evictions_total`
  today. Splitting into `_lru` and `_ttl`
  suffixes is a dashboard-breaking change
  deferred until an operator reports needing to
  distinguish them.
- **CLI / admin-HTTP trigger.** No
  `POST /api/admin/principals/prune` today.
  Deferred — operators invoke from their chosen
  sidecar for now.
- **Principal-age gauge in Prometheus.** A
  `bradian_principal_age_ms` histogram would let
  operators see TTL pressure without having to
  guess the right `max_age_ms`. Deferred.
- **Terminal `principal_evicted` audit entry.**
  Still open from ADR 0406 §Scope.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --lib --locked`
  runs 131 tests (was 128), all passing.
- `cargo test --workspace --locked` remains green
  modulo the pre-existing jwks timing flake;
  clippy clean under default + both feature
  combinations.
- Operators now have an explicit lever for
  freshness — the per-principal registry no
  longer accumulates untouched entries
  indefinitely.
