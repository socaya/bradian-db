# ADR 0362 — Deterministic mid-scan cancellation harness

## Status

Accepted. Closes the shared follow-up flagged by **three**
previous ADRs:

- ADR 0351 (shared cancel Arc between the wire handler and
  `ScanControl`)
- ADR 0357 (client-attached statement deadlines)
- ADR 0359 (cancel-cause attribution)

All three said some variant of:

> A deterministic "statement takes 50 ms, deadline is 10 ms,
> expect ErrorMsg(5) + Bye" test needs either sleep-based SQL
> (not in the G12 profile) or a synthetic blocking scan
> harness.

This ADR *is* the harness.

## Context

The cancellation plumbing is fully tested at the primitive
level (`ScanControl::check` under a shared Arc, the wire
handler's cooperative between-statement check, the deadline
watcher's happy path, `CancelHandle::cause_str`). What
*isn't* tested is the single most important integration
invariant:

> If the shared cancel flag flips while a scan is emitting
> row N of M, the scan must abort at row N (not at row M,
> not between statements).

Writing that test against real SQL requires either:

1. A SELECT that blocks for long enough that a 10 ms wall-
   clock deadline reliably interrupts it — timing-dependent
   and flaky on CI.
2. A SQL function that sleeps mid-statement (`pg_sleep` in
   Postgres). Not in the G12 profile and shouldn't be, for
   the same reasons CLAUDE.md §2 lists under "honest
   implementation status".
3. A test-only hook that fires at each row and lets the
   test flip the cancel flag at a deterministic row index.

Option 3 is this slice. It adds zero overhead to production
builds (the field and the hot-path check are gated by a
non-default feature flag) and gives integration tests an
exact, race-free way to validate the "aborts at row N"
property.

## Decision

New non-default feature on `bradian-relational`:

```toml
[features]
cancellation-test-hooks = []
```

When enabled, `ScanControl` gains:

```rust
// Field (feature-gated), stored next to `cancelled: Arc<AtomicBool>`:
row_hook: Option<Arc<dyn Fn(usize) + Send + Sync>>,

// API:
pub fn install_row_hook<F>(&mut self, hook: F)
where F: Fn(usize) + Send + Sync + 'static;
```

The hook fires at the top of `ScanMeter::row(bytes)` with
the 0-based row index. A hook that stores `true` into the
shared cancel Arc on a chosen index produces a deterministic
mid-scan cancellation — the very next `self.control.check()`
observes the flag and returns `ResourceError::Cancelled`.

### Build matrix

- `cargo build/test` (default) — the field doesn't exist;
  the hook check doesn't exist; `ScanControl::Debug` only
  prints `limits` and `cancelled`. Zero cost.
- `cargo build/test --features cancellation-test-hooks` —
  the field exists, the hot path null-checks `Option<Arc>`
  per row, the Debug impl adds a `row_hook_installed:
  bool` field.

A manual `Debug` impl replaces the derived one because
`dyn Fn(usize)` doesn't implement `Debug`. All four
`ScanControl` constructors (`new`, `with_shared_cancel`,
`legacy_unlimited`, `cap_rows`) include the `#[cfg]`-gated
field initialiser.

### Workspace-level test

`crates/bradian-relational/tests/mid_scan_cancellation.rs`
is gated by `#![cfg(feature = "cancellation-test-hooks")]`
so it only builds when the feature is enabled. Three tests:

1. `full_scan_cancellation_fires_at_exactly_the_hook_row`
   — seed 10 rows, hook flips the flag at row index 3,
   assert the SELECT returns a `Cancelled` error and the
   shared Arc is set.
2. `hook_that_never_flips_lets_the_scan_run_to_completion`
   — regression guard: installing a read-only hook that
   observes but doesn't flip must not cancel.
3. `cancellation_at_row_zero_aborts_before_emitting_any_row`
   — edge case: flipping the flag at row 0 aborts before
   the first row is counted.

Error matching tolerates both propagation shapes:
`SqlError::Resource(Cancelled)` (direct) and
`SqlError::Table(TableError::Resource(Cancelled))` (through
the table scan's `From<ResourceError>` for `TableError`).
Both are legitimate "scan aborted" outcomes depending on
which layer first observed the cancel.

## Scope

**In scope:**
- Feature-gated row hook on `ScanControl` with manual
  `Debug` impl.
- One new integration test file (3 tests).
- Developer workflow: `cargo test -p bradian-relational
  --features cancellation-test-hooks --test mid_scan_cancellation`.

**Out of scope** (dedicated follow-up):
- **End-to-end wire-level deadline test.** This slice
  validates the engine-level abort; wiring through the
  wire handler would also need the handler to accept an
  injected `ScanControl` factory (today it builds its own).
  A separate observability slice.
- **Hook on non-SELECT paths.** INSERT / UPDATE / DELETE
  call `ScanControl::check()` at different places; a
  per-mutation hook would be a sibling feature.

## Consequences

- Operators and CI can now run the mid-scan test
  deterministically — no timing-based flake surface.
- Production builds carry no overhead; the feature is
  explicitly opt-in and documented as test-only.
- Workspace is green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings` and under
  `cargo clippy -p bradian-relational --all-targets
  --locked --features cancellation-test-hooks
  -- -D warnings`.
- Three of ADR 0344–0361's open follow-up items are now
  closed by a single primitive.
