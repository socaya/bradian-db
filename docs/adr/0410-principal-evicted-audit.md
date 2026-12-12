# ADR 0410 — Terminal `principal_evicted` audit entry

## Status

Accepted. Closes the "Terminal `principal_evicted`
audit entry" follow-up from ADR 0406 and ADR 0407
§Scope.

## Context

ADR 0406 (LRU cap-overflow) and ADR 0407 (TTL
sweep) both DROP per-principal counters silently.
A short-lived rotating-token principal that
accumulated 3400 `execute_ok` entries over its
life just... disappears from the audit trail
once the registry pushes it out. Operators
reconstructing after-the-fact activity (e.g.
investigating an SIEM alert) have no record of
that principal's final activity totals.

ADR 0406 and ADR 0407 both flagged:

> **Terminal `principal_evicted` audit entry.**
> When a principal is evicted, their final stats
> are lost. A terminal "principal_evicted" audit
> entry with the summary would preserve the
> record. Deferred.

## Decision

On every eviction (LRU cap-overflow OR TTL
prune), write exactly one audit entry whose
`principal_id` is the EVICTED principal's name:

```jsonl
{"timestamp_ms":...,"principal_id":"alice",
 "action":"principal_evicted",
 "target":"cause=lru",
 "detail":"executes_ok=3400 executes_err=12 last_access_ms=172..."}
```

`cause=lru` or `cause=ttl` lets operators
distinguish the two paths without introducing a
separate counter (see ADR 0407 §Scope "Separate
TTL-vs-LRU eviction counter" — still deferred;
the audit carries the cause).

### Mutex discipline

Writing audit under the registry mutex would make
the hot-path lookup (`principal_counters`) block
on fsync. Instead:

1. `PrincipalRegistry::get_or_insert` returns
   `(Arc<ServerCounters>, Option<EvictedPrincipal>)`
   — the `EvictedPrincipal` snapshot is captured
   before the mutex drop.
2. `PrincipalRegistry::prune_older_than` returns
   `Vec<EvictedPrincipal>`.
3. `WireServer` drops the mutex, then iterates
   the evicted snapshots and calls
   `audit_record` for each.

Snapshot contents:

```rust
pub struct EvictedPrincipal {
    pub name:           String,
    pub cause:          &'static str,   // "lru" | "ttl"
    pub executes_ok:    u64,
    pub executes_err:   u64,
    pub last_access_ms: i64,
}
```

### Audit entry shape

- `principal_id` = the evicted name. This lets an
  SIEM query `principal_id = "alice"` recover
  alice's last-known-state regardless of whether
  the registry still tracks her.
- `action = "principal_evicted"` (new action
  name).
- `target = "cause=lru"` or `"cause=ttl"`.
- `detail = "executes_ok=N executes_err=M last_access_ms=T"`.

The record uses the ADR 0339 `AuditEntry` shape;
no schema change.

## Three new tests

Lib-level tests (ADR 0409 witnesses +
`prune_stale_principals` tests) continue to pass
with the signature change
(`get_or_insert` → tuple; `prune_older_than` →
`Vec`).

Integration test in
`crates/bradian-serving/tests/multi_principal_registry.rs`:

- `lru_eviction_writes_principal_evicted_audit_entry`
  — cap=2, drive alice/bob/carol through live
  Execute traffic (one execute each → 1
  executes_ok per principal). Alice gets evicted;
  the audit log contains a `principal_evicted`
  entry whose `principal_id="alice"`,
  `target="cause=lru"`, and `detail` contains
  `executes_ok=1`.

134 lib tests pass; 4 multi_principal_registry
tests pass (was 3).

## Scope

**In scope:**
- One new `EvictedPrincipal` crate-private
  struct.
- `get_or_insert` returns tuple with optional
  evicted snapshot.
- `prune_older_than` returns `Vec<EvictedPrincipal>`.
- `WireServer::principal_counters` writes the
  audit outside the mutex.
- `WireServer::prune_stale_principals` iterates
  the evicted list and writes audits.
- `WireServer::record_principal_evicted` helper.
- One integration test.

**Out of scope — still-open follow-ups:**
- **Separate Prometheus counter per cause.** ADR
  0407 §Scope still has this open. Today a Grafana
  query joins on the audit stream or sums the
  single `bradian_principal_evictions_total`.
- **Richer eviction detail.** `bytes_emitted_total`,
  `rows_returned_total`, `duration_us_total` could
  also go in `detail`. Added fields to
  `EvictedPrincipal` will fan out cleanly; the
  three ADR 0410 fields are the minimum useful
  set.
- **Reinstatement on eviction.** A caller that
  immediately re-touches the evicted name gets a
  fresh (zero-counter) entry — the previous
  counters are irrecoverable. A future ADR could
  key the audit entry's `detail` with an "evicted
  at token=N" marker so dashboards can stitch
  pre- and post-reinstatement runs if the
  operator cares.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --lib --locked`
  runs 134 tests, all passing.
- `cargo test -p bradian-serving --features
  "test-helpers cancellation-test-hooks" --test
  multi_principal_registry --locked` runs 4 tests
  (was 3), all passing.
- Clippy clean under default + both feature
  combinations.
- Audit log now preserves a terminal record for
  every evicted principal, closing the data-loss
  gap in ADR 0406 + 0407.
