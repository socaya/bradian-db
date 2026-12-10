# ADR 0401 — Opaque `(ts, offset)` cursor on `/audit/tail`

## Status

Accepted. Closes the "opaque-string cursor with
`(ts, offset)`" follow-up from ADR 0396 §Scope.

## Context

ADRs 0396 and 0397 shipped millisecond-timestamp
cursors (`before_ms`, `after_ms`). §Scope flagged
a correctness issue:

> **Cursor-as-opaque-string.** Timestamp-based
> cursors can collide when two entries land in the
> same millisecond; a `(timestamp_ms, line_offset)`
> tuple encoded as base64 avoids this. Deferred —
> not observed in practice given the handler's
> per-line serialization latency.

Not observed in practice is not a correctness
guarantee. Under burst load (e.g. a benchmark run
spamming queries from multiple clients) multiple
audit records can share a `timestamp_ms`. Walking
backward with `before_ms = last_oldest_ms` would
then SKIP half of them (the strict less-than
excludes the whole ms) OR LOOP on them
(non-strict would re-serve the boundary ms
forever). Neither is acceptable for a pagination
primitive.

## Decision

Add a second-dimension line-offset tiebreaker.
Internal cursor:

```rust
struct AuditCursor { ts_ms: i64, offset: u64 }
```

Encoded over the wire as base64url("{ts}:{offset}").
Opaque to callers — they only ever pass a response's
`oldest_cursor` or `newest_cursor` back.

### Request — two new optional opaque cursor params

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &principal=...   (ADR 0388)
    &action=...      (ADR 0388)
    &since_ms=...    (ADR 0388, inclusive)
    &before_ms=...   (ADR 0396, strict <, ms-only)
    &after_ms=...    (ADR 0397, strict >, ms-only)
    &before=...      (ADR 0401, strict < on (ts,offset), opaque)
    &after=...       (ADR 0401, strict > on (ts,offset), opaque)
```

Malformed cursor → `400 audit_tail_bad_cursor` so
the caller sees the error instead of silently
getting the wrong page.

### Comparisons

For `before` (backward paging):

```text
keep entry iff (entry.ts <  cur.ts)
            or (entry.ts == cur.ts AND entry.offset < cur.offset)
```

For `after` (forward paging): flip the inequalities.
Both are strict, so passing the previous page's
`oldest_cursor` / `newest_cursor` walks WITHOUT
duplicating the boundary entry.

### Response — two new optional envelope fields

```json
{
  "entries": [...],
  "parse_errors": 0,
  "oldest_ms": 123456,         // ADR 0396
  "newest_ms": 123890,         // ADR 0397
  "oldest_cursor": "MTIzNDU2OjQ1MzI",    // NEW
  "newest_cursor": "MTIzODkwOjg3Ng",     // NEW
  "has_more": true
}
```

`oldest_cursor` / `newest_cursor` are absent on
empty windows (same shape as `oldest_ms` /
`newest_ms`).

### Backward compatibility

`before_ms` and `after_ms` continue to work
untouched. Existing ADR 0396 / 0397 clients
(including the Studio's Security page before
this slice) pass bytes-for-bytes the same way.

### UI

The Studio's Security page switches from
`beforeMs` (number) to `beforeCursor` (opaque
string) and from `oldest_ms` reads to
`oldest_cursor` reads. The ADR 0396 "Load older"
button works the same — millisecond collisions
that would have lost entries no longer do.

## Five new integration tests

Added to `crates/bradian-serving/tests/audit_tail_endpoint.rs`:

- `audit_tail_response_carries_oldest_cursor_and_newest_cursor`
  — non-empty response has both cursors; they
  differ when there's >1 entry.
- `audit_tail_before_cursor_pages_backwards_collision_safe`
  — three entries at `ts=100` + one at 200 + one
  at 300, `limit=2`. Walking back with `before`
  picks exactly 2 ts=100 entries on page 2, then
  the remaining ts=100 on page 3. `before_ms`
  would have skipped or looped; the opaque cursor
  doesn't.
- `audit_tail_after_cursor_pages_forward_collision_safe`
  — symmetric forward walk.
- `audit_tail_malformed_cursor_returns_400`
  — `before=not-base64url!!` → 400
  `audit_tail_bad_cursor`.
- `audit_tail_ms_cursors_still_work_for_backward_compat`
  — ADR 0396 `before_ms` continues to filter
  correctly alongside the new opaque cursors.

Total `audit_tail_endpoint.rs`: 23 passing tests
(was 18).

## Scope

**In scope:**
- Two new query params, two new response fields.
- One `AuditCursor` internal type + base64url
  encode/decode helpers.
- Byte-offset tracking in `tail_audit` (now
  `read_line` instead of `BufReader::lines`).
- `AuditTailFilters.matches` takes the entry's
  offset and compares against the cursors.
- TS client gains `filters.before` /
  `filters.after`.
- Security page switches to opaque cursors.
- Five backend integration tests.

**Out of scope — still-open follow-ups:**
- **Rotation-stable pagination.** Byte offsets
  are stable within a single file but
  `mv audit.log audit.log.1` mid-pagination
  leaves the cursor pointing at a vanished entry.
  Documenting rotation semantics + a
  rotation-aware cursor (e.g. prefix the cursor
  with a file-inode or generation marker) is a
  separate operator-tooling slice.
- **Opaque cursor validation against
  file size.** A cursor whose offset is past the
  current file end silently matches no entries
  today. The handler could reject such cursors
  with a hint; current behaviour is a benign
  "empty page". Deferred.
- **Cursor for the TCP wire path.** The TCP wire
  handler doesn't tail audit; this is
  HTTP-specific.
- **Forward-only continuation endpoint.** The
  `after` cursor pairs with ADR 0397's forward
  paging; the Studio UI still only walks
  backward. A streaming forward-follow widget
  is a future UI slice.

## Consequences

- Workspace-wide default build unchanged.
- `bradian-serving` now depends on the `base64`
  workspace crate (already transitively present).
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 23 tests
  (was 18), all passing.
- `cargo test --workspace --locked` remains
  green; clippy clean.
- UI typecheck + 11 vitest smoke tests pass.
- Burst-load audit-tail pagination is now
  correct. Rotation-stable + file-truncation
  stable remain deferred follow-ups.
