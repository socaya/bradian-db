# ADR 0387 — Live audit log on the Studio Security page

## Status

Accepted. Closes the biggest remaining item in
`REVIEW-BRADIAN-UI.md` §6:

> **Wire in the audit log.** ADRs 0354–0359 added
> `duration_ms`, `rows_returned`, `bytes_emitted`,
> `deadline_ms`, `cancel_cause` to the audit JSONL.
> Operators who open the Studio get
> `/api/analytics/v1/jobs` — that endpoint doesn't
> carry these fields. Either the backend surfaces
> them, or the Security & Audit page streams /
> paginates the raw JSONL.

Backend path chosen: a new `GET /api/analytics/v1/audit/tail?limit=N`
endpoint reads the last N lines of the configured
audit JSONL and returns them as JSON; the Studio
Security page polls it every 5 seconds and renders
the rich fields (duration_us, rows_returned,
bytes_emitted, deadline_ms, cancel_cause) in a
coloured table.

## Context

Observability-grade audit JSONL has been growing
field by field across ADRs 0345, 0354, 0355, 0356,
0358, 0359, 0372, 0373, 0384. An operator looking
at the Studio before this slice saw a static empty
table — the audit was accumulating useful data on
disk and nobody could see it without `tail -f
audit.log | jq .`.

## Decision

### Backend

New state field:

```rust
pub audit_log_path: RwLock<Option<PathBuf>>,
```

Attached at runtime via
`ServerState::attach_audit_log_path(path)`. Server
doesn't take ownership — the wire handler's
`AuditLog` keeps its own write handle; the HTTP
endpoint re-reads on every scrape so operator-side
log rotation just works.

New route (admin-auth protected):

```
GET /api/analytics/v1/audit/tail?limit=N
```

- `limit` defaults to 100, clamped to `[1, 1000]`.
- Body: `AuditTailResponse { entries: Vec<AuditEntry>,
  parse_errors: usize }`.
- No log attached → empty window, no 404.
- Half-written tail line (common during rotation) is
  counted in `parse_errors`, not a 500.

### Tail algorithm

Streams the file through a `BufReader::lines()` and
keeps the trailing `limit` lines in a bounded
`VecDeque<String>`. A 10 GB log tails in O(file
size) time but O(limit × line size) memory. The
blocking read runs in `spawn_blocking` so it
doesn't hog the tokio reactor.

### UI

- `api/types.ts` gains `AuditEntry` + `AuditTailResponse`
  mirroring the server shape.
- `api/client.ts` gains `api.auditTail(limit=100)`.
- `pages/Security.tsx` polls every 5 s via React
  Query (`refetchInterval: 5000`), renders a table
  with: time (local HH:mm:ss, ISO in `title`),
  principal, action (colour-tagged pill), target,
  duration (prefers µs if present, falls back to
  ms), row count, bytes (human-formatted), notes
  (cancel_cause pill + deadline_ms span).
- Principals section stays stubbed under the
  ReadOnlyBanner — token registration is still
  CLI-only.

### Action-tone mapping

| Action            | Pill tone  |
|-------------------|-----------|
| `execute_rows`, `execute_command` | ok   |
| `authz_deny`, `pressure_deny`     | warn |
| `execute_error`, `session_cancel` | err  |
| `session_open`, `session_close`   | info |
| anything else                      | neutral |

## Scope

**In scope:**
- `ServerState::audit_log_path` + `attach_audit_log_path`.
- `AuditTailParams` / `AuditTailResponse` structs.
- `GET /api/analytics/v1/audit/tail` protected route.
- Streaming `tail_audit(path, limit)` helper.
- UI type + API client extension.
- Rewritten Security page with the live tail.
- 5 backend integration tests (`audit_tail_endpoint.rs`):
  returns last N newest-last; default limit + clamp;
  no-log → empty; auth-required; malformed line
  counted in `parse_errors`.
- 2 UI tests (`Security.test.tsx`): live tail table
  renders colour-tagged actions + formatted
  duration; Principals section stays under the
  banner.

**Out of scope** (dedicated follow-ups):
- **Pagination / `cursor` parameter.** `limit` is a
  tail; truly scrolling back through the log needs
  a cursor-based API. Separate slice when the raw
  tail window stops being enough.
- **Streaming (SSE / WebSocket).** The 5 s poll is
  adequate for the Studio's refresh cadence. A
  real-time stream is a separate adapter.
- **Server-side filters** (by action / principal /
  time range). All filtering is client-side today;
  easy to push server-side later.
- **Audit log rotation hooks.** Operators rotate
  with `logrotate` or similar. The endpoint re-opens
  the file on every scrape so post-rotation reads
  pick up the new content automatically.

## Consequences

- An operator in the Studio sees live audit entries
  with every ADR 0345 → 0384 field laid out.
- `REVIEW-BRADIAN-UI.md` §6 loses its biggest open
  item.
- Workspace green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`. 5 new backend tests, 2 new UI
  tests (11 UI tests total), 122 wire tests still
  pass, UI bundle grows ~2 KB (241 → 241 KB).
