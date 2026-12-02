# ADR 0379 — Per-principal `stats()` split

## Status

Accepted. Closes the explicit ADR 0374 follow-up:

> **Per-principal stats.** The current counters are
> server-wide; splitting by principal would need
> interior mutability on `SessionState` or a sibling
> map. Separate observability slice.

Admin tooling can now ask "which principal drove most
of the load today?" with one `stats_by_principal()`
call.

## Context

ADR 0374's five cumulative counters answer "how busy is
the server" but not "who's driving the load." In a
multi-tenant deployment the latter is the actionable
signal. Collapsing all users into one `executes_ok`
count means a single runaway caller looks the same as a
hundred reasonable ones.

A per-principal breakdown has one real concern:
cardinality. Every new principal id ever observed adds
a map entry; a long-running server in a deployment with
rotating tokens could accumulate principals forever.
Mitigation is deferred to a follow-up (bounded LRU cap)
because the current plaintext path reports a single
`"anonymous"` principal and the mTLS path emits a small
closed set of cert CNs.

## Decision

### Storage

Sibling map on `WireServer`:

```rust
per_principal: Arc<parking_lot::Mutex<
    HashMap<String, Arc<ServerCounters>>>>,
```

Hot-path cost:
- Execute arm entry: one mutex acquire, one hashmap
  lookup (or one insert + one Arc clone on the
  first-use path per principal).
- Execute arm exit: no lock contention — the
  `Arc<ServerCounters>` is held by the stack frame;
  each counter bump is a `SeqCst` fetch_add against
  the same AtomicU64 the global counters use.

### Three recording helpers on `ServerCounters`

```rust
impl ServerCounters {
    pub(crate) fn record_rows(&self, duration_us: u64, bytes: u64, rows: u64);
    pub(crate) fn record_command(&self, duration_us: u64);
    pub(crate) fn record_error(&self, duration_us: u64);
}
```

Collapses the 2–4 `fetch_add`s per exit into one call.
Also lets the four exit sites write a tight two-line
pattern:

```rust
let dur = start.elapsed().as_micros() as u64;
self.counters.record_rows(dur, payload_bytes, rows_returned as u64);
pc.record_rows(dur, payload_bytes, rows_returned as u64);
```

### Public surface

```rust
pub fn stats_by_principal(&self) -> BTreeMap<String, WireServerStats>;
```

Returns a `BTreeMap` (deterministic iteration) so admin
dashboards and integration tests don't accidentally
depend on hash-map ordering. Snapshot is taken under
the registry mutex and released before returning.

The existing `stats()` method is unchanged — the global
counters keep their pre-0379 contract.

### Prometheus exposition

Deliberately unchanged. ADR 0375 explicitly deferred
per-principal labels on the same cardinality grounds.
`stats_by_principal()` is the Rust API; a future
Prometheus adapter that exposes it will need a
bounded-cardinality design.

## Scope

**In scope:**
- `per_principal: Mutex<HashMap<String, Arc<ServerCounters>>>`
  field on `WireServer`.
- `principal_counters(who)` helper that caches by
  returning the Arc.
- `record_rows` / `record_command` / `record_error`
  methods on `ServerCounters`.
- Four Execute exit sites rewritten to the two-line
  "global + per-principal" pattern.
- `stats_by_principal()` public method.
- 2 new tests (109 wire tests total):
  1. `stats_by_principal_splits_counters_per_principal_and_matches_global_sum`
     — exercises SELECT + INSERT, sees one
     `"anonymous"` entry whose counters equal the
     global ones.
  2. `principal_counters_returns_the_same_arc_on_repeat_lookup`
     — unit test proving repeated lookups share the
     `Arc<ServerCounters>` so the hot path doesn't
     allocate on every Execute.

**Out of scope** (dedicated follow-ups):
- **Bounded LRU cap** on the per-principal map.
  Important before shipping to a rotating-token
  deployment.
- **Prometheus per-principal labels.** Cardinality
  risk; needs a cap primitive first.
- **Per-principal Reset / TTL.** Pair with the
  future `stats_reset()` primitive.
- **mTLS principal name propagation.** The plaintext
  path reports `"anonymous"`; the mTLS path's
  cert-derived principal (ADR 0333) flows through
  `handle_connection_with_authz` as `who` the same
  way, so the split works there — just not covered
  by this test.

## Consequences

- Admin tooling in a multi-tenant deployment can
  rank callers by load.
- Hot-path cost: one mutex acquire + lookup per
  Execute entry (uncontended in the common
  single-handler-per-connection shape); the two
  counter bumps (global + per-principal) remain
  lock-free.
- The ADR 0374 remaining-work list is one item
  shorter.
- 109 wire tests pass; workspace green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`.
