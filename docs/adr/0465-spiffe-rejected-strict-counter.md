# ADR 0465 — `spiffe_rejected_strict_total` to complete the rejection-cause partition

## Status

Accepted. Closes the "spiffe_rejected_strict_total
for complete partition" follow-up from
ADR 0464 §Scope.

## Context

ADR 0464 added `bradian_spiffe_allow_list_empty_total`
as one slice of the aggregate
`spiffe_rejected_total`. Operators could derive
the complementary "strict-mode reject" count
via subtraction, but a dedicated counter
makes the partition explicit:

```
spiffe_rejected_strict_total
+ spiffe_allow_list_empty_total
= spiffe_rejected_total
```

(mirrors the ADR 0459 `missing + invalid =
aggregate` shape for bearer rejections.)

## Decision

Add one sub-counter alongside the existing
aggregate and ADR 0464 empty counter:

```
bradian_spiffe_rejected_strict_total
```

- Bumps every time the ADR 0422 strict-mode
  branch rejects (URI forwarded, allow-list
  configured, no prefix matched).
- ADR 0464's `spiffe_allow_list_empty_total`
  covers the OTHER rejection cause (URI
  forwarded, allow-list empty).
- Together they partition
  `spiffe_rejected_total`:
  `strict + empty = aggregate` as a strict
  invariant.

### Strict partition invariant

Both sub-counters are bumped under the same
scope that bumps the aggregate. No reject
path bypasses the sub-counter bump. The
invariant holds continuously.

### Operator dashboards

Dedicated counters let dashboards alert on
each cause separately:

- Alert on `rate(_strict_total[5m])` →
  untrusted-zone traffic (potential attack
  or misconfigured upstream).
- Alert on `rate(_empty_total[5m])` →
  config drift (operator cleared the
  allow-list).
- Alert on `rate(_rejected_total[5m])` →
  aggregate "something rejected" without
  caring which cause.

## Three integration tests

- `spiffe_rejected_strict_counter_bumps_on_strict_mode_reject`
  — 3 strict rejects → strict=3,
  aggregate=3, empty=0.
- `spiffe_rejected_strict_counter_zero_on_fail_closed_empty`
  — ADR 0463 empty path fires: strict stays
  0, empty=1, aggregate=1.
- `spiffe_rejected_partition_invariant_holds`
  — 2 strict + 1 empty (via runtime
  `clear_spiffe_trust_domain`) → strict=2,
  empty=1, aggregate=3; invariant
  `strict + empty = aggregate` witnessed.

110 wire_execute_endpoint tests pass (was 107).

## Scope

**In scope:**
- One new `AtomicU64` on `ServerState`.
- One `fetch_add` in the ADR 0422 strict
  branch beside the existing aggregate bump.
- One HELP+TYPE+value block in `/metrics`.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **Per-zone rejection counter** (which
  specific extra was in play when the
  strict reject fired). Prometheus
  cardinality concern.
- **Histogram of rejection duration.**
  Sub-microsecond.
- **Separate code for strict vs empty in
  the 403 body.** The ADR 0463 code is
  already distinct (`spiffe_allow_list_empty`
  vs `spiffe_trust_mismatch`). No change
  needed.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 110
  tests (was 107), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- `/metrics` SPIFFE-rejection panel is now
  a strict partition: strict + empty =
  aggregate. Dashboards can alert on the
  right cause without subtraction.
