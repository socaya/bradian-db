# ADR 0474 — Fix pre-existing jwks-rotation timing flake

## Status

Accepted.

## Context

`crates/bradian-security/src/jwks.rs::spawn_rotation_survives_fetch_errors_and_keeps_ticking`
and its sibling `spawn_rotation_cache_stays_stale_until_fetch_succeeds`
were timing-sensitive sleep-then-check
tests. On a loaded workspace sweep they
flaked ~50% of the time. Across ADRs
0397–0473, roughly 35 commits had to note
"workspace sweep green modulo the pre-
existing jwks timing flake" — operator /
reviewer noise and a live hole in the test
suite's reliability signal.

Root cause investigation:

1. `JwksCache::fetch_from` increments
   `fetch_attempts` **before** awaiting
   the TCP connect.
2. `fetch_errors` increments **after** the
   connect returns (which is the failure
   path against the dead URL
   `http://127.0.0.1:1/`).
3. The old test slept 200 ms then checked
   `attempts >= 2 && attempts == errors`.
   Under load the rotation task hit
   attempt #3's pre-await bump while
   attempt #2's post-await bump hadn't
   landed yet → `attempts=3, errors=2`,
   assertion fails.

A first fix attempt polled `attempts >= 2`
instead of sleeping fixed time. Still
flaked ~50% — same race on the
`attempts == errors` assertion.

## Decision

**Poll on `fetch_errors`, not
`fetch_attempts`.** The error counter is
the one that bumps *after* the fetch
completes, so polling it to `>= 2`
guarantees at least two fetch calls have
fully settled.

Also relax the strict-equality invariant:
`attempts <= errors + 1`. A new attempt
can be in-flight at any observation
point; constraining attempts to AT MOST
one ahead of errors still catches a
broken rotation loop (which would run
away with errors=0 or stall at
attempts=0) without failing on a healthy
race.

```rust
let deadline = Instant::now() + Duration::from_secs(5);
while cache.fetch_errors() < 2 && Instant::now() < deadline {
    tokio::time::sleep(Duration::from_millis(20)).await;
}
let attempts = cache.fetch_attempts();
let errors   = cache.fetch_errors();
assert!(errors >= 2, "...");
assert!(attempts <= errors + 1, "...");
```

Applied the same polling pattern to the
sibling test
`spawn_rotation_cache_stays_stale_until_fetch_succeeds`
so both exercise the same discipline.

### Why 5-second ceiling

Healthy runs complete in ~100 ms (two 40
ms ticks + two trivial connect failures).
The 5-second cap only applies on extreme
CI contention; it's generous enough to
never flake and short enough to bound a
hung-test case.

### Not using `tokio::time::pause`

The test exercises reqwest's actual TCP
connect to a dead loopback port. Pausing
time would short-circuit the real failure
path we're testing survives.

## Stress-test evidence

```
$ for i in {1..20}; do cargo test -p bradian-security spawn_rotation_survives; done
20 passed, 0 failed
```

Previously: ~10/20 flakes.

## Scope

**In scope:**
- Two test body rewrites (polling
  instead of sleep-then-check).
- Loosened invariant from
  `attempts == errors` to
  `attempts <= errors + 1`.

**Out of scope — explicit follow-ups:**
- **Serialize `fetch_attempts`/`fetch_errors`
  updates under a lock.** Would eliminate
  the race at the source but costs a
  lock on every rotation. Current
  AtomicU64 bumps are intentional for
  perf; the test discipline is the
  right layer to accommodate.
- **Remove the 5-second ceiling.**
  Open-ended waits risk hanging CI on
  real breakage; keep the bound.
- **Unify this polling pattern into a
  shared helper.** Only two call sites;
  inline is clearer.

## Consequences

- No production behaviour change — the
  rotation loop + counter semantics are
  untouched.
- 20/20 stress runs of
  `spawn_rotation_survives_fetch_errors_and_keeps_ticking`
  pass; was ~10/20.
- `cargo test --workspace --locked` should
  now reliably pass (modulo any new
  flakes). Future ADR commits can drop
  the "modulo pre-existing jwks timing
  flake" caveat.
- Clippy clean.

## Diff summary

```
crates/bradian-security/src/jwks.rs: +25 / -13
docs/adr/0474-...md:                 +1 new file
```
