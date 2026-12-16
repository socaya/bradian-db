# ADR 0464 — Prometheus counter for ADR 0463 empty-allow-list rejections

## Status

Accepted. Closes the "separate counter"
follow-up from ADR 0463 §Scope.

## Context

ADR 0463 shipped the fail-closed empty-
allow-list opt-in. The 403 bumps the
existing `bradian_spiffe_rejected_total`
but operators triaging a rejection spike
can't tell apart:

- **ADR 0422 strict-mode mismatch** — URI
  was forwarded but not in a configured
  zone. Potential attack.
- **ADR 0463 empty allow-list** — operator
  forgot to configure a zone. Misconfig.

Both are 403s and both share the audit
`action: "spiffe_rejected"`, but their
operational response is completely
different (page vs config fix).

## Decision

Add one sub-counter alongside the existing
aggregate:

```
bradian_spiffe_allow_list_empty_total
```

- Bumps every time the ADR 0463 fail-
  closed branch fires.
- Aggregate `bradian_spiffe_rejected_total`
  continues to bump too — invariant:
  `empty ≤ rejected_total`.
- Independent from the ADR 0452/0453
  match-any rewrite counter (that counts
  passes, this counts failures).

### Invariant note

Unlike ADR 0459 which guarantees
`missing + invalid = aggregate`, this one
is NOT a strict partition: ADR 0422
strict-mode and ADR 0463 empty are
different rejection causes, and
`spiffe_rejected_total` = strict-mode +
empty + any future causes.

A follow-up could split
`spiffe_rejected_strict_total` to complete
the partition. Deferred — the empty case
is the one currently distinct enough to
want.

### Operator interpretation

- **Rising `empty` + flat `rejected_total -
  empty`**: operator cleared the allow-list
  (likely ADR 0462 runtime clear) and
  forgot to reconfigure. Not an attack.
- **Rising `rejected_total - empty` + flat
  `empty`**: SPIFFE URIs from untrusted
  zones. Potential attack or
  misconfigured upstream proxy.

## Three integration tests

- `spiffe_allow_list_empty_counter_bumps_on_fail_closed`
  — flag ON + empty + URI × 2 → empty
  counter = 2, aggregate = 2.
- `spiffe_allow_list_empty_counter_zero_when_allow_list_configured`
  — flag ON + allow-list set + mismatch
  URI → empty counter stays 0, aggregate
  bumps (strict-mode fires, not ADR 0463
  path).
- `spiffe_allow_list_empty_counter_zero_when_flag_off`
  — flag OFF + empty + URI → dormant pass;
  neither counter bumps.

107 wire_execute_endpoint tests pass (was 104).

## Scope

**In scope:**
- One new `AtomicU64` on `ServerState`.
- One `fetch_add` in the ADR 0463 branch.
- One HELP+TYPE+value block in `/metrics`.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **`bradian_spiffe_rejected_strict_total`
  for complete partition.** Operators
  distinguish today via `rejected_total -
  empty_total`; a dedicated counter is a
  small follow-up if an operator reports
  needing it.
- **Histogram of empty-allow-list
  duration.** Fail-closed is sub-
  microsecond; histogram would be noise.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 107
  tests (was 104), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Operators triaging SPIFFE 403 spikes can
  immediately tell "config drift" from
  "untrusted zone traffic" without reading
  audit JSONL.
