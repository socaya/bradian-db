# ADR 0461 — Runtime remove/replace of ADR 0454 trust-domain extras

## Status

Accepted. Closes the "runtime remove/replace
of extras" follow-up from ADR 0454 §Scope.

## Context

ADR 0454 shipped append-only extras — once
a federated zone was added it stayed until
restart. Operators decommissioning a mesh
or rotating partner integrations had to
restart Bradian to drop a zone.

ADR 0454 §Scope: "append-only for now;
restart to reconfigure." Fixing it is a
20-line change.

## Decision

Three new methods on `ServerState`:

```rust
state.remove_extra_spiffe_trust_domain(zone) -> usize   // removed count
state.clear_extra_spiffe_trust_domains() -> usize       // all extras
state.replace_extra_spiffe_trust_domains(iter)          // atomic swap
```

Semantics:

- `remove`: removes every entry equal to
  `zone` (handles accidental duplicates).
  Returns count removed; 0 if absent;
  no-op on empty string.
- `clear`: removes all extras in one go.
  Returns count removed.
- `replace`: atomically swaps the full
  list. Empty iterator = clear. Dedupes
  nothing; empty-string entries are
  filtered (mirrors
  `add_extra_spiffe_trust_domain`).
- The PRIMARY
  (`trusted_spiffe_trust_domain`) is
  never touched. Removing it would be a
  separate ADR.

### Thread safety

Reads and writes go through the existing
`parking_lot::RwLock`, so the gate's
read-side already sees a consistent
snapshot.

### No HTTP admin endpoint yet

The methods are callable via the library
API (used by bootstrap config, tests,
future admin plane). An HTTP endpoint
exposing them is its own ADR — needs
auth + rate-limit + audit design.

### Not replace-primary

`attach_spiffe_trust_domain` already
overwrites the primary via `*write()`;
ADR 0461 doesn't change that path.

## Five tests

- `extra_trust_domain_removed_at_runtime_stops_accepting_zone`
  — cluster-b cert passes before
  `remove_extra_spiffe_trust_domain("cluster-b.local")`;
  rejects after.
- `remove_extra_trust_domain_leaves_primary_untouched`
  — removing an extra doesn't disable
  the primary zone.
- `replace_extra_trust_domains_atomically_swaps_the_set`
  — `replace([cluster-d])` drops cluster-b
  AND adds cluster-d simultaneously;
  cluster-b rejects, cluster-d passes.
- `clear_extra_trust_domains_removes_all_extras`
  — count returned matches extras length,
  extras list empty afterwards.
- `remove_extra_trust_domain_returns_zero_for_unknown_zone`
  — removing a zone that's not in the
  list is a no-op; return 0.

97 wire_execute_endpoint tests pass (was 92).

## Scope

**In scope:**
- Three new `ServerState` methods.
- Five tests.

**Out of scope — explicit follow-ups:**
- **HTTP admin endpoint.** Needs auth +
  rate-limit + audit design.
- **Remove the primary at runtime.**
  Distinct semantics (gate becomes a
  no-op); deferred.
- **Transactional multi-op on multiple
  state fields.** YAGNI — the three
  methods each hold the lock for one
  write.
- **Audit entry on remove/replace.**
  Operators calling the library directly;
  if an HTTP endpoint lands, audit joins
  it.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 97
  tests (was 92), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Federation deployments can now
  decommission zones at runtime without
  Bradian restart. HTTP control-plane
  endpoint follows in a later ADR once
  auth + audit are designed.
