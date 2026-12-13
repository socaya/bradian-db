# ADR 0452 — Opt-in SPIFFE trust-domain gate matching any SAN

## Status

Accepted. Closes the "Trust-domain gate
matching any SAN" follow-up flagged in ADR
0447/0448/0449/0450/0451 §Scope as
"policy-layer concern."

## Context

ADR 0418/0422 shipped the SPIFFE trust-
domain gate: a cert's forwarded URI must
start with `spiffe://<trust>/` or the
request is suppressed (soft) or rejected
(strict). The gate reads ONLY the primary
URI (`d.uri`, i.e. the first SAN after ADR
0446 stripping).

With ADR 0447's `principal_sans` exposing
the full SAN list, operators asked for the
gate to look across every SAN: in
deployments where nginx forwards DNS first
for backward-compat with legacy clients, a
cert's primary SAN is often `DNS:alice.internal`
while the actual SPIFFE workload identity
sits as a SECONDARY SAN. Under the
primary-only gate these certs were
silently dropped.

The prior ADRs deferred this as
"policy-layer concern" because changing
the gate's default semantics (primary vs
any-SAN) changes who is admitted. An
opt-in flag preserves the conservative
default and lets operators who understand
their proxy chain enable the broader
check.

## Decision

Add one opt-in state flag:

```rust
pub spiffe_trust_match_any_san: RwLock<bool>,
```

- Default: `false` — gate behaviour
  unchanged (primary URI only).
- When `true`: gate accepts the request if
  ANY SAN in `principal_sans` starts with
  the trusted prefix, not just the primary.
- Attach via
  `state.set_spiffe_trust_match_any_san(true)`.

### No change to audit recording

When the flag passes a request on a
secondary-SAN match, `principal_uri`
continues to record the ORIGINAL first
SAN (e.g. `alice.internal`), not the
matched SPIFFE one. Operators can read
`principal_sans` to see which specific
identity was in the zone. Rewriting
`principal_uri` would be a bigger
semantic shift and risks surprising
downstream filters.

### No change to failure paths

When NO SAN matches:
- Strict mode (ADR 0422): the usual
  typed 403 fires with the ORIGINAL
  primary URI in the message +
  `uri_hash` (ADR 0445).
- Default mode (ADR 0418): URI is
  dropped, suppressed counter bumps,
  audit `spiffe_suppressed` records.

No new counters, no new error shapes.

### Why not gate on `uri_prefix_in`-style

A CSV of trusted prefixes is a separate
backlog item. ADR 0452 scopes to the
single existing `trusted_spiffe_trust_domain`
string + the match-any flag.

## Three integration tests

- `spiffe_trust_match_any_san_accepts_secondary_san_in_zone`
  — flag ON, DNS-primary / SPIFFE-secondary
  cert in cluster.local → 200 OK;
  `execute_rows` audit entry, no
  `spiffe_rejected`.
- `spiffe_trust_match_any_san_default_off_still_rejects_secondary`
  — flag OFF, SAME cert → 403; audit has
  `spiffe_rejected` (backward-compat
  witness).
- `spiffe_trust_match_any_san_rejects_when_no_san_in_zone`
  — flag ON, no SAN in the trusted zone
  → 403 (gate still fires end-to-end).

74 wire_execute_endpoint tests pass (was 71).

## Scope

**In scope:**
- One new `ServerState.spiffe_trust_match_any_san`
  RwLock<bool> field.
- One `set_spiffe_trust_match_any_san`
  method.
- One any-SAN check in the ADR 0418 gate.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **Rewrite principal_uri to the matching
  SPIFFE URI.** Bigger semantic shift;
  deferred until an operator reports needing
  it.
- **CSV of trusted prefixes.** Single trust
  domain is ADR 0418's current shape;
  multi-prefix is a separate feature.
- **Match-any-SAN flag on the fail-soft
  path.** Currently when the flag is on, a
  cert with NO matching SAN still fires
  suppress/reject per the existing gate;
  this is correct — any-SAN only widens the
  pass set, not the fail path.
- **Separate counter for secondary-SAN
  matches.** Low signal; deferred.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 74
  tests (was 71), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Operators running nginx with DNS-first SAN
  forwarding can now opt-in to the broader
  gate without proxy-side rewrites. Default
  behaviour (primary-URI-only) is
  preserved.
