# ADR 0396 — Cursor pagination on `/audit/tail`

## Status

Accepted. Closes the explicit ADR 0387 §Scope
follow-up "Pagination / `cursor` parameter."

## Context

ADR 0387 shipped `GET /api/analytics/v1/audit/tail`
as a tail-the-last-N endpoint. §Scope flagged
pagination as deferred:

> **Pagination / `cursor` parameter.** `limit` is a
> tail; truly scrolling back through the log needs
> a cursor-based API. Separate slice when the raw
> tail window stops being enough.

The Studio's Security page polls the tail every 5s;
operators can't look at anything older than the
most recent 100 entries. On a busy server that's
less than a minute of history.

## Decision

Two additive changes to `/api/analytics/v1/audit/tail`:

### Request — new optional param `before_ms`

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &principal=...   (ADR 0388)
    &action=...      (ADR 0388)
    &since_ms=...    (ADR 0388)
    &before_ms=...   (ADR 0396, NEW)
```

`before_ms` is a backward cursor: only entries with
`timestamp_ms < before_ms` are returned. Combines
with the other filters as an AND. Passing the
previous response's `oldest_ms` as `before_ms` on
the next call pages backwards one `limit` at a time
without duplicating the boundary row (strict less-
than semantics).

### Response — two new envelope fields

```json
{
  "entries": [...],
  "parse_errors": 0,
  "oldest_ms": 123456,   // smallest timestamp_ms in `entries`, or omitted when empty
  "has_more": true       // true if the bounded window evicted older entries
}
```

- `oldest_ms` is omitted (not null) when `entries`
  is empty, letting callers distinguish "end of
  history under this filter" from "page available
  but we have more".
- `has_more` is `true` the first time the bounded
  `VecDeque` evicts an entry at the head (i.e. the
  `limit` was hit and older matches exist). On the
  last page it's `false`.

### Semantics

A client pages like this:

```
let cursor = undefined;
loop {
  page = GET /audit/tail?limit=100&before_ms=cursor;
  render(page.entries);
  if (!page.has_more || !page.oldest_ms) break;
  cursor = page.oldest_ms;
}
```

The first call (no `before_ms`) returns the newest
window. Each subsequent call steps backwards. The
pagination is **stable under append**: new entries
landing at the tail don't shift the backward pages
(they'd only land in the live tail window).
Rotation / truncation is NOT stable; that's a
separate operator concern.

### UI — "Load older"

The Security page now:

- Polls live every 5s as before (ADR 0387).
- Shows a **Load older** button when
  `has_more: true` OR the user is already paging.
- Clicking **Load older** fetches with
  `before_ms = oldest_ms` and prepends to the
  rendered list.
- Live polling PAUSES once the user starts paging
  (otherwise the next refetch would scroll the
  accumulated history back to the tail). A **Back
  to live** button resumes live and clears the
  accumulated older pages.
- A "paged (live paused)" pill signals the state.

## Four new integration tests

Added to `crates/bradian-serving/tests/audit_tail_endpoint.rs`:

- `audit_tail_response_carries_oldest_ms_and_has_more`
  — basic envelope shape (10 entries, limit=3 →
  trailing three with `oldest_ms=8`, `has_more=true`).
- `audit_tail_before_ms_pages_backwards_without_duplicates`
  — walk the full pagination chain (4 pages, no
  boundary duplicates, final page `has_more=false`).
- `audit_tail_empty_result_reports_no_oldest_ms_or_has_more`
  — before_ms past the start of history → empty
  entries, no `oldest_ms`, `has_more: false`.
- `audit_tail_before_ms_combines_with_principal_filter`
  — backward cursor AND'd with ADR 0388 principal
  filter (pre-100 alice entries only).

## Scope

**In scope:**
- One new query param, two new response fields.
- One filter branch in `AuditTailFilters::matches`.
- `has_more` tracking in `tail_audit`.
- TS client gains `filters.before_ms`.
- Security page UI gains Load older / Back to live
  buttons and the live-polling pause.
- Four backend integration tests.

**Out of scope — explicit follow-ups:**
- **Rotation-stable pagination.** `logrotate` /
  `mv audit.log audit.log.1` mid-pagination can
  leave the cursor pointing at a vanished entry.
  Documenting + sealing the semantics across
  rotation is a separate operator-tooling slice.
- **Forward-only cursor (`after_ms`).** The
  symmetric "page forward" is trivial once UI
  needs it. Not shipped since the current UX only
  walks backward.
- **Cursor-as-opaque-string.** Timestamp-based
  cursors can collide when two entries land in the
  same millisecond; a `(timestamp_ms,
  line_offset)` tuple encoded as base64 avoids
  this. Deferred — not observed in practice given
  the handler's per-line serialization latency.
- **SSE / WebSocket push.** ADR 0387's §Scope also
  flagged real-time streaming; still deferred.
- **Server-side bytes/duration pagination.** No
  equivalent cursor on bytes or duration filters
  today.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 14 tests
  (was 10), all passing.
- `cargo test --workspace --locked` remains green;
  clippy clean.
- UI typecheck + prod build + 11 vitest smoke
  tests pass. Bundle grows ~1 KB (251 → 251.5 KB
  raw, 76.0 → 76.0 KB gzip).
- Operators can scroll arbitrarily far back
  through the audit log from the Studio without
  shelling to `tail -N audit.log | jq`.
