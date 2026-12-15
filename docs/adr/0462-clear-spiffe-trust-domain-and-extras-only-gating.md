# ADR 0462 — Clear primary SPIFFE trust domain at runtime + extras-only gating

## Status

Accepted. Closes the "remove the primary at
runtime" follow-up from ADR 0461 §Scope.

## Context

ADR 0461 shipped runtime remove/replace of
ADR 0454 EXTRAS. The primary
(`trusted_spiffe_trust_domain`) stayed
append-only — operators decommissioning the
original trust zone had to restart Bradian.

Making the primary removable surfaces a
latent surprise in the gate logic: the gate
was conditioned on
`if let Some(trust) = primary`. Clearing the
primary would silently disable the gate
even when ADR 0454 extras were still
configured. That's not what operators
expect from "remove zone A, keep zone B."

## Decision

**Two changes.**

### 1. Gate activation logic

Compute `expected_prefixes` as
`[primary (if any)] ++ extras` UP FRONT,
then gate on `!expected_prefixes.is_empty()`
instead of `primary.is_some()`:

```rust
let primary_trust = state.trusted_spiffe_trust_domain.read().clone();
let mut expected_prefixes: Vec<String> = Vec::new();
if let Some(trust) = &primary_trust {
    expected_prefixes.push(format!("spiffe://{trust}/"));
}
for extra in state.extra_spiffe_trust_domains.read().iter() {
    expected_prefixes.push(format!("spiffe://{extra}/"));
}
if !expected_prefixes.is_empty() {
    // ... gate logic ...
}
```

Semantics:
- Primary set + any extras → gate on union
  (unchanged from ADR 0454).
- Primary set + no extras → gate on just
  primary (unchanged from ADR 0418).
- Primary cleared + extras present → gate
  on just extras (NEW).
- Primary cleared + no extras → gate
  dormant (every SPIFFE URI passes).

### 2. `ServerState::clear_spiffe_trust_domain`

```rust
state.clear_spiffe_trust_domain() -> bool
```

- Returns `true` if a primary was set and
  is now gone.
- Returns `false` if already cleared
  (idempotent).
- Extras untouched.

### Fail-closed vs dormant

The "primary cleared + no extras → gate
dormant" case is documented as a valid
operator action, NOT fail-closed. Rationale:
clearing the only allow-list is the
symmetric reverse of never configuring one.
Operators who want fail-closed must leave
at least one zone registered.

### Which path the detail string uses

The ADR 0455 enumeration helper already
handles 0 / 1 / 2+ prefix counts, so the
"primary cleared, extras remain" case
renders cleanly as `expected_prefixes=[...]`
with only the extras.

## Three tests

- `clear_spiffe_trust_domain_leaves_extras_still_gating`
  — primary=cluster-a + extra=cluster-b;
  clear primary; cluster-b cert passes,
  cluster-a cert now rejects.
- `clear_spiffe_trust_domain_with_no_extras_makes_gate_dormant`
  — primary=cluster-a, no extras; clear
  primary; evil.example cert now passes
  (dormant witness).
- `clear_spiffe_trust_domain_returns_false_when_already_empty`
  — idempotency witness.

100 wire_execute_endpoint tests pass (was 97).

## Scope

**In scope:**
- One restructured conditional in
  `auth.rs` gate.
- One new `clear_spiffe_trust_domain`
  state method.
- Three tests.

**Out of scope — explicit follow-ups:**
- **Fail-closed when every allow-list is
  empty.** Would invert the current
  "gate dormant when no config" semantics
  for existing deployments; needs operator
  opt-in flag. Deferred.
- **Replace-primary atomic op.**
  `attach_spiffe_trust_domain` already
  overwrites; no atomic pair with extras
  needed yet.
- **HTTP admin endpoint.** Same deferral
  as ADR 0461.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs
  100 tests (was 97), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Federation deployments can now swap
  entire trust-zone configurations at
  runtime — decommission the original
  primary, rotate to extras, swap back —
  without Bradian restart.
