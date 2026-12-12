# ADR 0414 — Richer `principal_evicted` detail

## Status

Accepted. Closes the "Richer eviction detail"
follow-up from ADR 0410 §Scope.

## Context

ADR 0410 shipped `principal_evicted` audit
entries whose `detail` contained only
`executes_ok`, `executes_err`, and
`last_access_ms`. §Scope noted:

> **Richer eviction detail.** `bytes_emitted_total`,
> `rows_returned_total`, `duration_us_total`
> could also go in `detail`. Added fields to
> `EvictedPrincipal` will fan out cleanly; the
> three ADR 0410 fields are the minimum useful
> set.

Operators post-hoc investigating an evicted
principal (SIEM alert on a token that vanished
from the live registry) want to see full
operational footprint — not just "how many
Executes?" but "how long were they? how large?
how many rows?". Dashboards aggregating evicted
principals also want these totals.

## Decision

Extend `EvictedPrincipal` with three new fields
snapshotted at eviction time:

```rust
pub struct EvictedPrincipal {
    pub name:                String,
    pub cause:               &'static str,
    pub executes_ok:         u64,
    pub executes_err:        u64,
    pub duration_us_total:   u64,  // NEW
    pub bytes_emitted_total: u64,  // NEW
    pub rows_returned_total: u64,  // NEW
    pub last_access_ms:      i64,
}
```

New helper `snapshot_evicted(name, cause, &entry)`
reads all five counters under the registry mutex
right before the entry is removed, then builds
the struct. Both LRU and TTL eviction paths use
it, cutting duplicate `atomic.load(SeqCst)` lines.

### Audit detail format

```
executes_ok=N executes_err=M \
 duration_us_total=D bytes_emitted_total=B \
 rows_returned_total=R last_access_ms=T
```

Space-separated key=value pairs; backward-
compatible with the ADR 0410 shape (ADR 0410
dashboards parsing `executes_ok=` continue to
work; new fields append).

### Format stability

The format is a human-readable flat
space-separated kv list — not JSON. ADR 0410
established this; ADR 0414 extends it. A future
ADR could promote detail to structured JSON if
operators ask; today the flat format pairs cleanly
with `grep` / `awk` pipelines.

## One test update

`multi_principal_registry::lru_eviction_writes_principal_evicted_audit_entry`
(ADR 0410 test) gains three `contains` assertions
for the new keys. Existing counter + cause +
executes_ok assertions untouched.

4 multi_principal_registry integration tests pass;
146 lib tests pass; clippy clean.

## Scope

**In scope:**
- Three new fields on `EvictedPrincipal`.
- `snapshot_evicted` helper (deduplicates the
  LRU + TTL construction sites).
- Updated audit detail format.
- Test assertion update.

**Out of scope — explicit follow-ups:**
- **Structured JSON detail.** Current format is
  flat kv. Not promoted to JSON until operators
  report needing richer tooling parseability.
- **Per-type byte / cell breakdown.** ADR 0373 /
  0384 shipped per-WireType breakdowns on
  execute entries; the registry doesn't track
  these per-principal. Would require per-principal
  `BytesByType` / `CellsByType` counters —
  much bigger lift. Deferred.
- **Last-N execute fingerprints.** A SIEM
  investigating an evicted token might want the
  last few SQL fingerprints. Deferred; not
  usually needed when execute-path entries are
  already in audit under the same
  `principal_id`.
- **Avg-duration derived field.** Operators can
  compute `duration_us_total / executes_ok` from
  the raw numbers. Pre-computing in the detail
  would add noise. Deferred.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --lib --locked`
  runs 146 tests, all passing.
- `cargo test -p bradian-serving --features
  "test-helpers cancellation-test-hooks" --test
  multi_principal_registry --locked` runs 4
  tests, all passing.
- Clippy clean.
- `principal_evicted` audit entries now preserve
  the full operational footprint of evicted
  principals; post-hoc SIEM reconstruction gets
  the full picture.
- Pre-0414 parsers keyed on `executes_ok=` /
  `executes_err=` / `last_access_ms=` continue
  to work; the format is append-safe.
