# ADR 0455 — Enumerate all expected prefixes in SPIFFE 403 body + audit detail

## Status

Accepted. Closes the "enumerate all expected
prefixes in the 403 message / audit detail"
follow-up from ADR 0454 §Scope.

## Context

ADR 0454 shipped multi-trust-domain
federation but kept the rejection message
and audit `detail` naming only the PRIMARY
trust domain:

```
"forwarded URI spiffe://evil.example/ did not match expected prefix spiffe://cluster-a.local/"
```

Operators debugging federation issues (why
did my cluster-b workload get rejected? did
I forget to register it as an extra?) had
to grep the server config for the live
list.

ADR 0454 §Scope said "low-value; deferred"
— on reflection the fix is three lines of
formatting and removes a real support
burden.

## Decision

Introduce two tiny helpers:

```rust
fn format_expected_prefixes(prefixes: &[String]) -> String { ... }
fn format_rejection_detail(uri: &str, prefixes: &[String]) -> String { ... }
fn format_rejection_message(safe_uri: &str, prefixes: &[String]) -> String { ... }
```

Rendering rules:

| Zone count | Audit detail | 403 message |
| --- | --- | --- |
| 0        | `expected_prefixes=[]` | `… did not match any expected prefix` |
| 1        | `expected_prefix=<p>` (**unchanged**) | `… did not match expected prefix <p>` (**unchanged**) |
| ≥ 2      | `expected_prefixes=[a,b,…]` | `… did not match expected prefixes [a,b,…]` |

### Backward-compat by count

Single-prefix deployments see the EXACT
ADR 0423/0428/0426 phrasing byte-for-byte —
the pluralisation only kicks in when
operators opt into ADR 0454 extras. Dashboards
or alerting rules that grep for
`"expected prefix spiffe://"` keep working
unchanged.

### Why not always plural

Would churn existing single-zone operators'
dashboards for no gain. The helper branches
on length once per response; cost is
negligible.

### ADR 0427 length-cap and ADR 0445 uri_hash

Both unchanged. The URI in the message is
still length-capped, and the `uri_hash` field
still carries the BLAKE3 of the raw URI. Only
the expected-prefix portion of the message
grows, and only linearly in the number of
registered zones (expected to be small).

## Three integration tests

- `spiffe_403_body_enumerates_all_expected_prefixes_when_multiple`
  — primary=cluster-a + extra=cluster-b;
  reject body message contains
  `expected prefixes [spiffe://cluster-a.local/,spiffe://cluster-b.local/]`.
- `spiffe_403_body_single_prefix_shape_preserved`
  — single-zone cert reject keeps the exact
  singular "expected prefix spiffe://..."
  phrasing (backward-compat witness).
- `spiffe_audit_detail_enumerates_expected_prefixes_when_multiple`
  — same primary+extra config; audit JSONL
  `detail` carries `expected_prefixes=[...]`
  listing both zones.

83 wire_execute_endpoint tests pass (was 80).

## Scope

**In scope:**
- Three small formatting helpers in
  `auth.rs`.
- Three call-site substitutions.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **Enumerate prefixes in a structured
  `expected_prefixes: Vec<String>` audit
  FIELD.** `detail` is a string; moving to a
  typed vec would be a schema change.
  Deferred.
- **Per-prefix hit counter.** Prometheus
  cardinality; same deferral as ADR 0424.
- **Prefix elision when list is huge.**
  Federation deployments typically trust
  3-5 zones; capping at say 10 with an
  ellipsis can land if operators report
  bloat.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 83
  tests (was 80), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Federation operators now see every
  allow-listed zone in each rejection
  without touching the server config.
