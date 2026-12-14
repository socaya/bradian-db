# ADR 0454 — Multi-trust-domain federation for the SPIFFE gate

## Status

Accepted. Closes the "Multi-trust-domain
list" / "CSV of trusted prefixes" follow-up
flagged in ADR 0452/0453 §Scope.

## Context

ADR 0418/0422 shipped the SPIFFE trust-domain
gate with a single `trusted_spiffe_trust_domain`
string. Federation deployments running
workloads in multiple trust zones
(`cluster-a.local`, `cluster-b.local`,
third-party partner mesh) had to pick one
and route the rest through a different
Bradian instance. Operators asked for a
first-class way to allow-list several trust
zones under one gate.

Explicit §Scope mention in ADR 0452:
"Multi-trust-domain list — separate feature."

## Decision

Add additional trust domains alongside the
primary:

```rust
pub extra_spiffe_trust_domains: RwLock<Vec<String>>,
```

With an append-only setter:

```rust
state.attach_spiffe_trust_domain("cluster-a.local");       // primary
state.add_extra_spiffe_trust_domain("cluster-b.local");    // ADR 0454
state.add_extra_spiffe_trust_domain("partner-mesh.net");   // ADR 0454
```

Gate semantics:

- Build the effective allow-list as
  `[primary] ++ extras`.
- A URI matches iff it starts with ANY
  prefix.
- Reject / suppress / match-any-SAN paths
  all compose against the FULL set.

### Why keep `trusted_spiffe_trust_domain` single

Backward-compat: existing deployments using
the single-domain config path keep working
byte-for-byte. The primary is still the
first-registered zone — operators who only
need one zone don't touch the extras list.

### Why not a Vec<String> replacement

Changing `trusted_spiffe_trust_domain:
RwLock<Option<String>>` to `RwLock<Vec<String>>`
would require every call site that reads it
(audit `detail` strings, 403 message) to
pick a representative. An extras-vec with a
distinguished primary avoids that churn.

### Composition with ADR 0452/0453

- ADR 0452 match-any flag now scans all SANs
  against the UNION of expected prefixes.
- ADR 0453 rewrite picks the FIRST SAN in
  header order that matches ANY prefix
  (not just the primary).
- Reject/suppress audit `detail` continues
  to name the primary expected prefix. A
  future ADR can enumerate all expected
  prefixes in the detail if an operator
  reports needing it.

## Three integration tests

- `extra_trust_domain_accepts_workload_in_secondary_zone`
  — XFCC with `spiffe://cluster-b.local/...`;
  primary is `cluster-a.local` + extra
  `cluster-b.local` → 200 OK; no
  `spiffe_rejected` audit.
- `extra_trust_domain_does_not_widen_to_untrusted_zone`
  — same allow-list; cert from
  `spiffe://evil.example/...` → 403
  (positive-only widening witness).
- `extra_trust_domain_composes_with_match_any_san`
  — primary=cluster-a, extra=cluster-b,
  match-any flag ON; DNS primary + SPIFFE
  secondary in cluster-b → request passes
  and audit `principal_uri` is the
  cluster-b SAN (ADR 0453 rewrite composes
  with ADR 0454 extras).

80 wire_execute_endpoint tests pass (was 77).

## Scope

**In scope:**
- One new `ServerState.extra_spiffe_trust_domains:
  RwLock<Vec<String>>` field.
- One new `add_extra_spiffe_trust_domain`
  method.
- Gate reads `[primary] ++ extras` instead
  of `primary` alone.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **Enumerate all expected prefixes in the
  403 message / audit `detail`.** Currently
  only the primary is named. Low-value;
  deferred.
- **Per-zone counter** (e.g.
  `bradian_spiffe_rejected_by_zone`).
  Prometheus label cardinality; same
  deferral as ADR 0424/0425.
- **Different reject/soft mode per zone.**
  YAGNI — operators can split into separate
  Bradian instances if they need this.
- **Remove / replace a specific zone at
  runtime.** Append-only for now; restart
  to reconfigure.

## Consequences

- Workspace default build unchanged (empty
  extras list is a no-op).
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 80
  tests (was 77), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Federation deployments can now run one
  Bradian instance in front of multiple
  trust zones; the ADR 0418 gate accepts
  workloads from any registered zone.
