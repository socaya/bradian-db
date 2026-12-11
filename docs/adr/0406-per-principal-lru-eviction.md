# ADR 0406 — Per-principal registry: LRU eviction

## Status

Accepted. Closes the "True LRU / per-principal
TTL" follow-up from ADR 0380 §Scope.

## Context

ADR 0380 bounded the per-principal counters
registry at 1024 entries (configurable via
`with_max_tracked_principals`). Eviction was
FIFO-on-insertion-order:

> **FIFO (not true LRU) because:**
> - Hot-path cost is bounded to lookup + maybe-insert;
>   no per-access bookkeeping.
> - Operator value of "recently seen" vs "first
>   seen" is roughly equivalent for admin dashboards
>   that query `stats_by_principal()` on a short
>   cadence.
> - Zero new dependencies — a `VecDeque<String>`
>   siblings to the `HashMap` covers it.

In practice operators running Bradian behind a
rotating-token or principal-churn workload see the
"seen first" semantic as a liability: a background
batch job that logged in once at startup keeps its
counters forever, while an ad-hoc analyst who
pokes the server all day gets evicted the moment
the 1025th distinct principal shows up. LRU
inverts that.

## Decision

Replace the `VecDeque<String> order` tracking with
a monotone `next_token: u64` + per-entry
`access_token: u64`. Every `get_or_insert`:

1. Increments `next_token`.
2. If the key exists, bumps the entry's
   `access_token` to the new value and returns the
   counters.
3. If the key is new and the map is at cap, scans
   for the entry with the smallest `access_token`
   and removes it.
4. Inserts the new entry with the current token.

Hot-path cost is O(1) hit, O(1) miss into
non-full, O(n) miss into full (cap-overflow is a
cold path by construction). Single-mutex contract
preserved.

### Backward compatibility

- `WireServer::principal_evictions()` keeps the
  same name and semantics.
- Prometheus counter name
  `bradian_principal_evictions_total` keeps its
  wire format.
- The `with_max_tracked_principals` builder is
  unchanged.
- Audit entries are unchanged.

The only observable difference is WHICH principal
gets evicted on cap overflow. The eviction COUNT,
the visible name of the counter, and the API
surface are identical.

## Test witness

The ADR 0380 test
`principal_registry_repeat_lookup_doesnt_evict_or_reorder`
was the strict-FIFO witness. It was renamed to
`principal_registry_repeat_lookup_promotes_entry_under_lru`
and FLIPPED: alice is re-touched between bob's
insert and carol's insert; under FIFO alice evicts
first (insertion order), under LRU bob evicts
first (least-recently-used). The new test asserts
the LRU outcome — proof that the semantics
changed.

Other tests are LRU-equivalent in their scenarios:

- `principal_registry_evicts_oldest_insert_when_cap_is_hit`
  — no re-touches; oldest-insert == least-recent.
- `principal_lru_eviction_fires_once_cap_is_exceeded_under_live_traffic`
  (renamed from `principal_fifo_...`) — same as
  above, under a live wire-protocol traffic flow.
- `principal_registry_cap_zero_is_clamped_to_one`
  — single-slot edge case.

128 lib tests pass; 3 integration tests
(multi_principal_registry) pass.

## Scope

**In scope:**
- One struct rename (`PrincipalRegistry.inner` →
  `.entries`) + new `PrincipalEntry` type.
- `get_or_insert` body rewrite: ~15 lines.
- `stats_by_principal` iter projection: one line.
- Three comment-only honesty updates (module
  doc, test comments, Prometheus HELP string).
- One semantic-witness test rewrite + one
  integration-test rename.

**Out of scope — still-open follow-ups:**
- **Per-principal TTL.** The ADR 0380 §Scope item
  bundled "True LRU / per-principal TTL"; the TTL
  half is deferred. A stale principal that stops
  seeing traffic lingers until either the cap
  forces eviction or the server restarts. Adding
  a TTL (e.g. drop entries whose
  `access_token`-age exceeds N) is a separate
  slice.
- **Per-principal counters telemetry.** The
  eviction counter is exposed; the per-principal
  age or hit rate is not. A `bradian_principal_access_token_max`
  gauge would let operators see how churn-prone
  the map is. Deferred.
- **Eviction-reason attribution in audit.** When
  a principal is evicted, their final stats are
  lost. A terminal "principal_evicted" audit
  entry with the summary would preserve the
  record. Deferred.
- **O(log n) eviction via BinaryHeap.** The
  current O(n) scan on cap-overflow is a cold
  path; swapping in a heap adds maintenance cost
  for a rare benefit. Measured, not needed.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --lib --locked`
  runs 128 tests (semantic-witness test
  rewritten), all passing.
- `cargo test -p bradian-serving --features
  "test-helpers cancellation-test-hooks" --test
  multi_principal_registry --locked` runs 3
  tests (one renamed), all passing.
- `cargo test --workspace --locked` remains green
  modulo the pre-existing jwks timing flake;
  clippy clean.
- Operators' admin dashboards now reflect
  CURRENTLY-active principals under cap pressure
  instead of HISTORICALLY-first-seen ones.
- The Prometheus counter name is preserved, so
  existing Grafana dashboards continue to work.
