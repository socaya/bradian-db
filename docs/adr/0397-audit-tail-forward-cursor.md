# ADR 0397 — Forward cursor (`after_ms`) on `/audit/tail`

## Status

Accepted. Closes the "Forward-only cursor" follow-up
from ADR 0396 §Scope.

## Context

ADR 0396 shipped backward pagination via `before_ms`
and the "Load older" button in the Studio. §Scope
listed the symmetric forward direction as deferred:

> **Forward-only cursor (`after_ms`).** The
> symmetric "page forward" is trivial once UI
> needs it. Not shipped since the current UX only
> walks backward.

A client holding a persistent cursor (e.g. an
external aggregator shipping Bradian audit to SIEM,
or a long-lived browser tab that just rejoined
after 30 minutes of sleep) wants to say "give me
everything newer than T" and walk forward until
caught up. The current implementation can only
answer "give me the last N", which may miss
entries between tail refetches on a busy server.

## Decision

### Request — new optional param `after_ms`

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &principal=...   (ADR 0388)
    &action=...      (ADR 0388)
    &since_ms=...    (ADR 0388, inclusive)
    &before_ms=...   (ADR 0396, strict <)
    &after_ms=...    (ADR 0397, strict >, NEW)
```

`after_ms` is the forward cursor: only entries
whose `timestamp_ms > after_ms` are returned. Strict
greater-than, so passing the previous response's
`newest_ms` as `after_ms` walks forward one `limit`
at a time without duplicating a boundary row.

### Semantics shift: `after_ms` flips the retention end

When `after_ms` is present, the handler keeps the
FIRST `limit` matching entries (oldest matching
first). Without `after_ms`, it keeps the LAST
`limit` (ADR 0387 default tail behaviour). Both
modes return entries in oldest-first order within
the window; only the eviction end differs.

Combined `after_ms` + `before_ms` is a bounded
range query. Forward semantics (first `limit`)
still apply; backward paging inside the range uses
plain `before_ms` without `after_ms`.

### Response — new `newest_ms` field

```json
{
  "entries": [...],
  "parse_errors": 0,
  "oldest_ms": 123456,   // ADR 0396
  "newest_ms": 123890,   // ADR 0397, NEW — largest timestamp_ms in entries
  "has_more": true
}
```

`newest_ms` is omitted (not null) on empty
windows, mirroring `oldest_ms`. `has_more` now
tracks drops at EITHER end of the bounded window —
forward mode drops at the tail, backward at the
head. Either way, `has_more: true` means "there's
at least one more matching entry beyond the
returned window."

### Usage

**Forward resume** (external aggregator /
background sync):

```
let cursor = last_seen_ms;
loop {
  page = GET /audit/tail?limit=1000&after_ms=cursor;
  ship(page.entries);
  cursor = page.newest_ms ?? cursor;
  if (!page.has_more) break;  // caught up, sleep
}
```

**Backward resume** (UI "Load older", unchanged
from ADR 0396):

```
let cursor = undefined;
loop {
  page = GET /audit/tail?limit=100&before_ms=cursor;
  render(page.entries);
  if (!page.has_more || !page.oldest_ms) break;
  cursor = page.oldest_ms;
}
```

### TypeScript client

`api.auditTail(limit, filters)` gains
`filters.after_ms`. Same shape as the other
filters.

### UI

No new UI in this slice — the Studio's current UX
walks backward only. A forward-cursor consumer
(streaming audit shipper, CI job tracker) is a
separate downstream slice; the server contract is
in place when it lands.

## Four new integration tests

Added to `crates/bradian-serving/tests/audit_tail_endpoint.rs`:

- `audit_tail_after_ms_keeps_first_matching_entries_newest_last`
  — 10 entries, `after_ms=3&limit=3` → ts 4,5,6;
  `has_more: true` because 7..10 were dropped at
  the tail; `newest_ms: 6`.
- `audit_tail_after_ms_pages_forward_without_duplicates`
  — Walk the full 4-page forward chain, assert no
  boundary duplicates, final page `has_more: false`.
- `audit_tail_after_and_before_together_form_a_bounded_range`
  — 20 entries, `after_ms=5&before_ms=15` →
  ts 6..=14 (strict both ends); `oldest_ms: 6`,
  `newest_ms: 14`.
- `audit_tail_default_response_carries_newest_ms`
  — No cursor set: `newest_ms` populated from the
  tail window.

## Scope

**In scope:**
- One new query param, one new response field.
- One filter branch in `AuditTailFilters::matches`.
- Forward/backward retention split in `tail_audit`.
- TS client gains `filters.after_ms`.
- Four backend integration tests (18 total).

**Out of scope — explicit follow-ups:**
- **UI consumer for `after_ms`.** No Studio page
  uses it today. A "Follow tail in real time"
  streaming widget is a future slice.
- **`newest_ms` in the default-tail live poll
  loop.** The Studio's Security page could avoid
  re-reading the full file on every 5s refetch by
  switching to `after_ms=last_newest_ms`. Trivial
  optimization; deferred because the current path
  is already fast enough.
- **Opaque `(ts, offset)` cursor** and
  **rotation-stable pagination** are still open
  from ADR 0396 §Scope.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 18 tests
  (was 14), all passing.
- `cargo test --workspace --locked` remains green;
  clippy clean.
- UI typecheck + 11 vitest smoke tests pass.
  Bundle unchanged (no UI-side code added).
- Downstream consumers can now walk the audit log
  forward in O(file-size) time with the same
  bearer-auth protection as the backward path.
