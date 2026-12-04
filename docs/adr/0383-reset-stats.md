# ADR 0383 — `WireServer::reset_stats()`

## Status

Accepted. Closes the explicit ADR 0374 follow-up:

> **Reset primitive.** Current counters are monotonic.
> Operators running integration tests may want
> `stats_reset()`. Easy addition; deferred to when
> there's a concrete consumer.

Integration tests can now start each run from a known
zero state without tearing down the whole handler.

## Context

ADRs 0374, 0379, and 0382 built up a server-side
counter surface: the global `ServerCounters` tuple,
the per-principal `PrincipalRegistry`, and the
registry's eviction counter. Every value is monotone
by design — that's what Prometheus' `rate()`
derivation needs. But monotone-by-design is painful
for an integration test that wants:

1. Build a `WireServer`.
2. Exercise test A — assert specific counter values.
3. Exercise test B — need to re-assert from a known
   zero baseline, but the counters carry over from A.

The naive fix is to tear down and rebuild the whole
server between tests, which is heavy and slow. A
targeted reset primitive is the small thing to ship.

## Decision

Public method on `WireServer`:

```rust
pub fn reset_stats(&self);
```

Semantics:

1. Every counter in `self.counters` stored to 0 under
   `SeqCst`.
2. The per-principal registry is replaced with a fresh
   one whose `cap` is preserved — this clears the
   principal map, the FIFO order deque, AND the
   eviction counter in one atomic swap.
3. Session registry (ADR 0346/0368) is untouched.
   Open sessions keep running; only the cumulative
   stats are reset.

### Why preserve the cap

The cap is a configuration value, not a counter. If
`reset_stats()` also reset the cap to the default,
tests that call `.with_max_tracked_principals(3)` then
`reset_stats()` would silently get cap=1024 — a
footgun.

### Why not for production

Documented: "Not for production use — resetting monotone
counters breaks Prometheus' `rate(…)` derivation for
the sampling window that straddles the reset." The
method is a test convenience, not an operational
feature.

## Scope

**In scope:**
- `WireServer::reset_stats(&self)`.
- Replaces the backing `PrincipalRegistry` via
  `PrincipalRegistry::with_cap(current_cap)` under
  the existing mutex — one swap; no per-entry
  cleanup.
- 2 new tests (118 wire tests total):
  1. `reset_stats_zeroes_everything_and_preserves_the_cap`
     — after real activity (SELECT + INSERT + four
     forced evictions), reset_stats() produces a
     server that reads as fresh except for the
     preserved cap.
  2. `reset_stats_on_a_fresh_server_is_a_no_op` —
     idempotent on an already-zero server.

**Out of scope:**
- **Session registry reset.** Open sessions keep
  running; they have real client connections. A
  future admin "close all sessions" primitive is
  separate.
- **Audit log truncation.** The audit log is a
  separate append-only sink (ADRs 0339/0354…0373);
  truncating it is a separate operation.
- **Per-principal selective reset.** A hypothetical
  `reset_stats_for_principal(who)` could zero one
  entry. No consumer today; skip.

## Consequences

- Integration tests get a one-line reset instead of a
  server teardown.
- Prometheus semantics are slightly cleaner because
  a test that calls `reset_stats()` can't accidentally
  publish nonsense rates — tests don't scrape
  Prometheus. Production code that does would never
  call `reset_stats()`.
- The ADR 0374 remaining-work list is one item
  shorter.
- 118 wire tests pass; workspace green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`.
