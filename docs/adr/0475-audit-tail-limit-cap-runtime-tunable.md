# ADR 0475 — Runtime-tunable `/audit/tail?limit=N` ceiling

## Status

Accepted.

## Context

ADR 0387 hardcoded the `/audit/tail?limit=N`
clamp at `[1, 1000]`. Two deployment
patterns outgrow that:

- **SIEM backfill / dashboard seed load**:
  pull the last ~10k entries in one call
  instead of 10 cursor-paged requests.
- **Memory-constrained embedded** (small
  container, aggressive budget): want the
  cap lower than 1000 to prevent a single
  tail from allocating hundreds of KiB.

Both are legitimate operator choices and
neither should require a Bradian rebuild.

## Decision

Replace the hardcoded `clamp(1, 1000)`
with a runtime-tunable ceiling:

```rust
pub struct ServerState {
    ...
    pub audit_tail_limit_max: AtomicUsize,  // default 1000
}

impl ServerState {
    pub fn audit_tail_limit_max(&self) -> usize;
    pub fn set_audit_tail_limit_max(&self, cap: usize);
}
```

`audit_tail` handler:

```rust
let limit_cap = state.audit_tail_limit_max();
let limit = params.limit.unwrap_or(100).clamp(1, limit_cap);
```

Semantics:
- Default 1000 → every pre-0475 deployment
  behaves identically.
- Any `cap >= 1` is accepted; `cap == 0`
  clamps to 1 at the setter (a limit of 0
  would always return empty, nonsensical).
- No upper bound — operators who really
  want 1M entries per call are trusted to
  know what they're doing.

### Why not per-request override

A `?override_cap=N` query param would let
any caller bypass the operator's ceiling.
Keep the ceiling as a server-side policy
knob; callers negotiate within it via
`?limit=N`.

### Why atomic, not RwLock

Single-value integer load/store doesn't
need a lock; `AtomicUsize::Relaxed` is
enough since the cap is advisory (racing
updates between two operator config
pushes would just pick one; no coherence
issue with downstream filters).

### No HTTP endpoint yet

The setter is library-only, same as the
ADR 0461 trust-domain mutators. A
control-plane HTTP endpoint lands when
auth + rate-limit + audit are designed.

## Four tests

- `audit_tail_default_cap_is_1000`
  — 1200 entries seeded, `?limit=5000`
  returns exactly 1000 (backward-compat
  witness).
- `audit_tail_raised_cap_returns_more_entries`
  — cap raised to 2000; `?limit=5000`
  returns 2000.
- `audit_tail_lowered_cap_returns_fewer`
  — cap lowered to 50; `?limit=1000`
  returns 50.
- `audit_tail_limit_cap_clamps_below_1_to_1`
  — `set_audit_tail_limit_max(0)` → cap
  becomes 1 (nonsensical-value guard).

112 audit_tail_endpoint tests pass (was 108).

## Scope

**In scope:**
- One new `ServerState.audit_tail_limit_max:
  AtomicUsize` field.
- `audit_tail_limit_max` + `set_audit_tail_limit_max`
  methods.
- `audit_tail` handler reads the state cap.
- Four tests.

**Out of scope — explicit follow-ups:**
- **HTTP control-plane endpoint to tune
  the cap.** Same deferral as ADR 0461.
- **Default cap flag at startup.** Bradian
  doesn't currently have a config-file
  startup path; add when it does.
- **Prometheus gauge for the current cap.**
  Static policy knob; no operational
  signal.
- **Per-caller rate limit.** The cap
  bounds per-request cost; dedicated rate
  limiting is a separate ADR.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 112
  tests (was 108), all passing.
- `cargo test --workspace --locked`
  remains green; clippy clean; UI
  typecheck + 12 vitest tests pass.
- Operators running at either extreme
  (SIEM-scale backfill or embedded) can
  tune the cap without rebuilding.
