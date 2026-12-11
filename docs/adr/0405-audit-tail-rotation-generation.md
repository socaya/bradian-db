# ADR 0405 — Rotation-detection `generation` on `/audit/tail`

## Status

Accepted. Closes the "Rotation-stable pagination"
follow-up from ADR 0396 / 0401 §Scope — scoped to
a client-detectable signal, not a server-side
auto-recovery.

## Context

ADR 0401 shipped `(timestamp_ms, byte_offset)`
cursors for collision-safe pagination. §Scope
flagged:

> **Rotation-stable pagination.** `logrotate` /
> `mv audit.log audit.log.1` mid-pagination can
> leave the cursor pointing at a vanished entry.
> Documenting + sealing the semantics across
> rotation is a separate operator-tooling slice.

`logrotate`'s standard flow renames the current
audit.log and creates a fresh file at the same
path. Byte offsets from the old file reference
different (or nonexistent) entries in the new
file. A client walking backward via `before`
cursor silently gets wrong results.

## Decision

Two options:
1. **Server-side auto-recovery.** Encode file
   identity into the cursor; on mismatch the
   server remaps or errors.
2. **Client-side signal.** Expose the file's
   identity marker on each response; let callers
   decide what to do on mismatch.

Shipping (2). Simpler server, honest surface, no
cursor-shape breakage, no server-side magic that
could mis-recover. Operators detect rotation and
restart pagination — same recovery pattern
WebSocket clients already use on disconnect.

### `AuditTailResponse.generation: Option<u64>`

- On Unix: the file's inode number (via
  `std::os::unix::fs::MetadataExt::ino`).
- On Windows: `None` (no equivalent single-u64
  marker today; a future ADR can add
  `GetFileInformationByHandle`'s file-index +
  volume-serial as a tuple).

Omitted from the JSON envelope when `None` via
`skip_serializing_if`.

### Pagination contract

A client holding `before_cursor = C1` with
`generation = G1` from a previous response should,
on the next call:
1. Pass `before = C1` + no explicit generation
   check.
2. Read the response's `generation = G2`.
3. If `G1 != G2`: rotation happened; restart
   pagination from the tail (no `before` cursor).

The server does not reject mismatched requests —
it serves what it can read from the current file.
Callers must detect and respond.

### TypeScript client

`AuditTailResponse.generation?: number` added to
`apps/bradian-ui/src/api/types.ts`. Security page
is not updated to act on rotation in this slice
(no observed operator pain yet); the field is
exposed for callers that want it.

## Three integration tests

Added to `crates/bradian-serving/tests/audit_tail_endpoint.rs`:

- `audit_tail_response_carries_generation_on_unix`
  — non-empty window on Unix → `generation` is
  `Some(inode)`, non-zero.
- `audit_tail_generation_stays_stable_across_consecutive_reads`
  — two reads of the same file → same
  `generation`. Clients paginating backwards don't
  see spurious rotation detections.
- `audit_tail_generation_changes_after_rotation_rename`
  — mimic `logrotate`: `mv audit.jsonl
  audit.jsonl.1` + recreate `audit.jsonl` + append
  → different `generation`. The rotation signal
  fires.

26 total audit_tail_endpoint tests pass (was 23).

## Scope

**In scope:**
- One optional envelope field on
  `AuditTailResponse`.
- Two tiny platform-gated helpers
  (`read_generation` under `#[cfg(unix)]` and
  `#[cfg(not(unix))]`).
- Three integration tests.
- TS type update.

**Out of scope — still-open follow-ups:**
- **Windows generation marker.** Needs
  `GetFileInformationByHandle` to pull
  `(volume-serial, file-index-high,
  file-index-low)`. Deferred until a Windows
  operator reports needing it.
- **Server-side auto-recovery.** The server
  could reject requests whose `before` cursor
  refers to a different generation, returning a
  typed `audit_tail_rotated` error. Clients
  would still need recovery logic — equivalent
  UX surface, more complexity. Deferred.
- **Studio Security page acting on rotation.**
  The current "Load older" + "Back to live"
  pattern already recovers naturally; a user
  clicking Load older after rotation sees the
  new file's tail. Operators wanting explicit
  rotation notification in the UI can add it in
  a future UI slice.
- **Truncation detection.** A file truncated to
  zero without rename keeps its inode but the
  cursor's byte offset now refers past EOF; the
  handler returns an empty entries list. The
  `generation` field doesn't change — this is a
  separate failure mode. Documented; not fixed.
- **Rotation across the forward (`after`) cursor
  path.** Symmetric follow-up; same approach
  works. Not exercised in this slice.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 26 tests
  (was 23), all passing.
- `cargo test --workspace --locked` remains green
  modulo the pre-existing jwks timing flake;
  clippy clean.
- UI typecheck + 11 vitest smoke tests pass;
  bundle size unchanged (type-only addition).
- Operators and Studio clients can detect mid-
  pagination rotation on Unix deployments
  without the server guessing at recovery.
  Windows parity remains a documented follow-up.
