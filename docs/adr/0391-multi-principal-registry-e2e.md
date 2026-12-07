# ADR 0391 — Multi-principal session registry integration test

## Status

Accepted. Closes top-10 gap-register item #3 (the
multi-principal session registry test flagged across
ADRs 0368 / 0379 / 0380 / 0382).

## Context

The wire server grew per-principal observability
across four ADRs:

- **ADR 0368** — `SessionState` carries the
  authenticated principal id; `session_info(sid)`
  surfaces it alongside cancel state.
- **ADR 0379** — `ServerCounters::record_rows/
  record_command/record_error` runs twice per
  Execute: once against the global counter, once
  against the per-principal counter looked up by
  `PrincipalRegistry::get_or_insert(who)`.
- **ADR 0380** — `PrincipalRegistry` is a FIFO-
  bounded map (default cap 1024). When the cap is
  reached, inserting a NEW principal evicts the
  oldest-inserted entry's counters.
- **ADR 0382** — `principal_evictions()` and the
  `bradian_principal_evictions_total` Prometheus
  gauge expose the cumulative eviction count.

All four ADRs have unit tests against the
`PrincipalRegistry` type and the counter atomics.
None of them exercised the full wire path with
multiple concurrent clients each authenticating as a
different principal and asserting:

1. Per-principal stats accumulate independently
   under concurrent sessions.
2. Audit JSONL carries the correct `principal_id`
   for each session's entries, with no cross-
   contamination.
3. FIFO eviction fires on the registry under live
   traffic when a new principal joins past the cap.

## Decision

Ship a new integration test file
`crates/bradian-serving/tests/multi_principal_registry.rs`
with three test cases. Gate the file behind a new
`test-helpers` cargo feature on `bradian-serving`
that exposes one additional public method:

```rust
#[cfg(feature = "test-helpers")]
pub async fn serve_one_as(
    &self, listener: &TcpListener, principal: String,
) -> WireResult<()> {
    let (stream, _addr) = listener.accept().await?;
    self.handle_connection_with_authz(
        stream, Some(principal), |_| true).await
}
```

The method is a thin wrapper over the already-
internal `handle_connection_with_authz` and bypasses
TLS / mTLS identity verification — hence the feature
gate. Standing up a real mTLS fixture for every
multi-principal integration test was the only
alternative and would have added ~100 lines of
`rcgen` boilerplate per test file.

### Three tests

- **`stats_by_principal_accumulates_independently_across_concurrent_sessions`**
  — 4 principals (alice/bob/carol/dave) each run a
  different number of Executes (3/1/2/4). Assert:
  per-principal stats record the exact per-principal
  counts; global stats equal the sum; audit JSONL has
  the correct `principal_id` on each `execute_rows`.
- **`principal_fifo_eviction_fires_once_cap_is_exceeded_under_live_traffic`**
  — `with_max_tracked_principals(3)` → connect 4
  principals sequentially, each running one Execute.
  Assert: eviction counter is 1; the oldest-inserted
  ("alice") is gone from `stats_by_principal`; the
  other three remain; global stats still count all
  4 executes.
- **`audit_principal_id_matches_session_authenticated_identity`**
  — 2 principals running one Execute each. Group
  audit entries by session id (parsed out of the
  `target` field's `session=N`). Assert every entry
  in each session group carries the same
  `principal_id` matching the session's declared
  identity.

### Race-free assertions

The handler writes its per-principal counter bump
AFTER `write_frame` returns to the client, so a
client whose `bye().await` has already completed may
be racing the handler's bookkeeping. Each test uses
a short `wait_until(server, predicate)` poll loop
(max 2 s, 10 ms cadence) before reading
`stats_by_principal()` / `principal_evictions()` /
the audit JSONL. This keeps the tests deterministic
without reading uncommitted intermediate state.

## Scope

**In scope:**
- New `test-helpers` cargo feature on
  `bradian-serving`.
- New `WireServer::serve_one_as(&TcpListener, String)`
  method gated by the feature.
- Three integration tests as described above.

**Out of scope — explicit follow-ups:**
- **mTLS-based multi-principal test.** The same
  three scenarios driven through `serve_one_mtls`
  with real client certs would prove the identity-
  derivation path too. Would need ~100 lines of
  `rcgen` fixture per test file; defer until that
  fixture is extracted into a shared test helper.
- **True LRU / per-principal TTL eviction.** ADR
  0380 §Scope flagged this as deferred; the current
  FIFO policy is deliberate. Not in this slice.
- **Per-principal audit JSONL filter at the
  `/audit/tail` endpoint.** ADR 0388 already shipped
  that — this ADR validates the WRITE side; ADR
  0388 validates the READ side.

## Consequences

- Workspace-wide default build unchanged (feature
  off by default, zero-cost compile-outs).
- `cargo test -p bradian-serving --features
  test-helpers --test multi_principal_registry
  --locked` runs 3 tests, all passing, in ~200ms.
- `cargo test --workspace --locked` (default
  features) still fully green; clippy clean under
  default, `test-helpers`, and
  `cancellation-test-hooks` feature combinations.
- The gap register's #3 is honestly closed. The
  write side of per-principal attribution is now
  proven end-to-end; the FIFO eviction policy is
  validated under live traffic, not just unit-level.
