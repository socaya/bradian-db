# ADR 0463 — Fail-closed empty-allow-list opt-in

## Status

Accepted. Closes the "fail-closed when every
allow-list is empty" follow-up from ADR 0462
§Scope.

## Context

ADR 0462 ratified "primary cleared + no
extras → gate dormant" as valid operator
behaviour. Security-sensitive deployments
want the opposite guarantee: once an operator
has turned SPIFFE enforcement on (by
registering a trusted-upstream header), the
gate should REQUIRE an allow-list and
reject SPIFFE-shaped traffic when no zone
is configured.

Making this the default would be a
backward-compat break; making it opt-in
flips the semantics only for operators who
explicitly want fail-closed.

## Decision

Add one flag:

```rust
pub require_spiffe_allow_list: RwLock<bool>,
```

With a setter:

```rust
state.set_require_spiffe_allow_list(true);
```

Gate behaviour:

| Flag | Allow-list | URI forwarded | Outcome |
| --- | --- | --- | --- |
| false (default) | empty | yes | **PASS** (ADR 0462 dormant, unchanged) |
| false | empty | no | pass (bearer-only) |
| false | configured | any | gate runs normally |
| **true** (new) | empty | yes | **403** `spiffe_allow_list_empty` |
| true | empty | no | pass (bearer-only, flag is SPIFFE-scoped) |
| true | configured | any | gate runs normally (flag is no-op) |

### Why ignore no-URI requests

The flag is specifically about "operator
intended SPIFFE enforcement but misconfigured
the allow-list." Requests with no forwarded
URI are bearer-only — the ADR 0440/0441
auth chain already decides those. Rejecting
bearer-only traffic because the operator
hasn't configured SPIFFE would surprise
every existing deployment.

### Error shape

New `code: "spiffe_allow_list_empty"`. The
message is deliberately vague about which
header was received (header key name could
leak proxy chain details); operators debug
via the audit entry which carries the same
principal_ou / principal_sans fields.

### Audit side

Same `spiffe_rejected` action + `cancel_cause:
"spiffe_mismatch"` as the ADR 0422/0423
strict-mode path; `detail` says "empty
allow-list (ADR 0463 fail-closed)".
`bradian_spiffe_rejected_total` bumps so the
existing ADR 0424 alerting catches this
mode too.

## Four tests

- `require_spiffe_allow_list_rejects_when_empty_and_uri_forwarded`
  — flag ON, no allow-list, SPIFFE URI →
  403 + code=spiffe_allow_list_empty +
  spiffe_rejected audit.
- `require_spiffe_allow_list_default_off_leaves_dormant_behaviour`
  — flag OFF (default), no allow-list,
  SPIFFE URI → 200 (ADR 0462 dormant;
  backward-compat witness).
- `require_spiffe_allow_list_ignores_requests_without_forwarded_uri`
  — flag ON, no allow-list, NO forwarded
  URI → 200 (bearer-only path unaffected).
- `require_spiffe_allow_list_no_op_when_allow_list_configured`
  — flag ON + primary set + matching URI →
  200 (flag no-op when allow-list exists).

104 wire_execute_endpoint tests pass (was 100).

## Scope

**In scope:**
- One new `ServerState.require_spiffe_allow_list:
  RwLock<bool>` field.
- One `set_require_spiffe_allow_list`
  method.
- One fail-closed branch before the main
  gate.
- Four tests.

**Out of scope — explicit follow-ups:**
- **Separate counter**
  (`bradian_spiffe_allow_list_empty_total`).
  Current implementation bumps the existing
  `spiffe_rejected_total`; splitting is a
  low-value followup.
- **Flag the dormant case via metric
  gauge.** Already visible as
  `spiffe_rejected_total` deltas; no new
  observable needed.
- **Default to fail-closed in a future
  Gate.** Needs explicit operator
  migration; distinct ADR.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 104
  tests (was 100), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Security-sensitive deployments can
  guarantee "no SPIFFE traffic passes when
  the allow-list is empty." Default
  behaviour (dormant) unchanged.
