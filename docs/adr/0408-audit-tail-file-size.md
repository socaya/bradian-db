# ADR 0408 — Truncation-detection `file_size` on `/audit/tail`

## Status

Accepted. Closes the "Truncation detection" follow-
up from ADR 0405 §Scope.

## Context

ADR 0405 shipped `generation` (inode-based
rotation detection). §Scope flagged:

> **Truncation detection.** A file truncated to
> zero without rename keeps its inode but the
> cursor's byte offset now refers past EOF; the
> handler returns an empty entries list. The
> `generation` field doesn't change — this is a
> separate failure mode. Documented; not fixed.

In-place truncation is a legitimate operator
pattern (e.g. `truncate -s 0 audit.log` from
cron, or `> audit.log` from a shell). The inode
survives, so ADR 0405's generation signal stays
constant — but the cursor's byte-offset now
refers to a location past EOF, and the client
silently gets an empty window with no hint that
anything changed.

## Decision

Add one sibling envelope field:

```rust
pub struct AuditTailResponse {
    …
    pub generation: Option<u64>,   // ADR 0405
    pub file_size:  Option<u64>,   // ADR 0408, NEW
}
```

Populated from `std::fs::File::metadata().len()`
alongside the generation read. `None` when the
metadata read failed (same fallibility as
`generation`).

### Pagination contract

A client holding `before_cursor = C1` with
`(generation = G1, file_size = S1)` from a
previous response should, on the next call:

1. Pass `before = C1`.
2. Read the response's `(G2, S2)`.
3. If `G1 != G2`: rename-based rotation (ADR
   0405).
4. If `G1 == G2 && S2 < S1`: in-place truncation
   (ADR 0408).
5. In either case: restart pagination.

Server does not auto-recover — same contract as
ADR 0405. Callers detect; the two signals
together cover both common rotation styles
(rename-and-recreate; truncate-in-place).

### TypeScript client

`AuditTailResponse.file_size?: number` added to
`apps/bradian-ui/src/api/types.ts`. Studio
Security page is not updated to act on
truncation in this slice; the field is exposed
for callers that want it (same pattern as ADR
0405's `generation`).

## Three integration tests

Added to `crates/bradian-serving/tests/audit_tail_endpoint.rs`:

- `audit_tail_response_carries_file_size`
  — non-empty window → `file_size` is `Some(n)`
  with `n > 0`.
- `audit_tail_file_size_shrinks_after_in_place_truncation`
  — write five entries, read (size = S1),
  `OpenOptions::write(true).truncate(true)`, read
  again (size = 0). Assert `0 < S1` and (on
  Unix) `generation` is UNCHANGED — this is the
  correctness witness for why `file_size` is
  needed as a sibling signal.
- `audit_tail_file_size_stable_across_pure_reads`
  — two consecutive reads with no mutation →
  identical `file_size`. No spurious truncation
  detections.

29 total `audit_tail_endpoint` tests pass (was
26).

## Scope

**In scope:**
- One optional envelope field.
- One `metadata().len()` call in `tail_audit`.
- Two patched empty-response return sites.
- Three integration tests.
- TS type update.

**Out of scope — still-open follow-ups:**
- **Compound rotation marker.** `(generation,
  file_size)` could be hashed into a single
  opaque "epoch" token; clients compare one
  field instead of two. Deferred — current
  surface is simpler.
- **Partial truncation from the FRONT.**
  `logrotate -c copytruncate` (copy the file
  then truncate the original) is the common
  case; this ADR handles it. Partial truncation
  from a specific offset (operator writes
  `fallocate --collapse-range`) is rarer and not
  explicitly tested.
- **Studio Security page acting on truncation.**
  Same as ADR 0405: the field is exposed; a
  future UI slice can add an explicit "file
  rotated/truncated, reloading" banner.
- **File-growth signal for forward paging.** The
  symmetric case — did the file GROW enough
  that the client's `after` cursor should
  advance? Currently answered implicitly by
  re-fetching; a dedicated signal would support
  long-poll clients. Deferred.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 29 tests
  (was 26), all passing.
- `cargo test --workspace --locked` remains green
  modulo the pre-existing jwks timing flake;
  clippy clean.
- UI typecheck + 11 vitest smoke tests pass;
  bundle unchanged (type-only addition).
- Operators and Studio clients can now detect
  both rename-based rotation (ADR 0405) and
  in-place truncation (ADR 0408) without the
  server guessing at recovery.
