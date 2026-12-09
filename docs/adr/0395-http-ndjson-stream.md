# ADR 0395 — HTTP SQL bridge: NDJSON streaming endpoint

## Status

Accepted. Closes one of the three remaining
ADR 0393 §Scope follow-ups (streaming row sets).
mTLS-derived principals on HTTP and WebSocket
variant remain explicitly deferred.

## Context

ADR 0394 brought the HTTP SQL bridge to parity with
the TCP wire path on memory-pressure gating and
cancel-in-flight. One gap remained for the Studio:
`POST /api/wire/v1/execute` materializes the entire
`WireExecuteResponse` on the server AND in the
browser before anything renders. A 100k-row SELECT
blocks the browser's first paint by the full
response-serialization and transfer time.

Two honest sub-problems:

1. **Server-side** — `SqlEngine::execute` returns a
   fully materialized `SqlResultSet`. There is no
   row-by-row iterator today. True incremental
   scans require an engine-level change that's out
   of scope for this slice.
2. **Transport** — even with the whole result in
   memory, writing it as a single chunk forces the
   browser to buffer everything before parsing. If
   we write frame-by-frame with chunked
   transfer-encoding, the browser can render the
   header + first rows as each chunk arrives.

This slice addresses (2). (1) is tracked as a
dedicated follow-up.

## Decision

Add a sibling route:

```
POST /api/wire/v1/stream
Authorization: Bearer <bootstrap-admin>
Content-Type:  application/json

{ "sql": "...", "deadline_ms": ..?, "request_id": ..? }

→ 200 OK
Content-Type: application/x-ndjson
```

The request body shape is identical to
`/api/wire/v1/execute` (same `WireExecuteRequest`
type). Memory-pressure gating + cancel-in-flight +
deadline watcher + audit all plumb identically;
only the response transport differs.

### Frame schema

The response body is a sequence of
newline-terminated JSON frames (`application/x-ndjson`),
one `WireStreamFrame` per line:

| Frame     | When                      | Required fields |
|-----------|---------------------------|-----------------|
| `header`  | First, before any rows    | columns, column_types, deadline_ms? |
| `row`     | Per row                   | row (Vec<WireValue>) |
| `end`     | Last on SELECT            | rows_returned, bytes_emitted, duration_ms, duration_us, cancel_cause? |
| `command` | Alone on DML/DDL          | affected, duration_ms, duration_us, deadline_ms? |
| `error`   | Alone when scan fails or pressure refuses | code, message, duration_ms, duration_us, deadline_ms?, cancel_cause? |

`deadline_ms` lives on `header` / `command` /
`error` so a client parses it BEFORE reading any
rows. The `end` frame deliberately omits
`deadline_ms` — by the time `end` lands the
deadline either already fired (and the frame would
be `error` instead) or is stale.

### Server implementation

`wire_stream` reuses every piece of `wire_execute`:
same `ScanControl` + shared cancel flag, same
deadline watcher, same inflight-id registry
(unregistered explicitly here since the handler
returns a streaming `Response` not a
`Response<Json<_>>`), same memory-pressure gate,
same audit writes.

The difference is the response build: instead of
assembling a `WireExecuteResponse` and returning
`Json(_)`, the handler builds a `Vec<u8>` of
NDJSON frames one line at a time and returns an
`axum::response::Response` with
`Content-Type: application/x-ndjson`. Each frame is
serialized with `serde_json::to_vec` and
`\n`-terminated.

### TypeScript client

New `streamSql(sql, opts)` returns an async
generator over `WireStreamFrame`. Uses the browser's
`fetch` `ReadableStream`, decodes UTF-8 with
`TextDecoder({ stream: true })`, splits on `\n` and
buffers partial lines across chunk boundaries.
Callers iterate with `for await (const frame of
streamSql(...))`.

### UI

The Query Workbench SQL panel grows a **stream
(NDJSON)** checkbox. When on, the Run button
switches to `streamSql`; rows arrive incrementally
and the result pane renders a "streaming" pill
until the `end` / `command` / `error` frame
arrives. The Cancel button + deadline input + id
registry continue to work the same way.

## Six integration tests

`crates/bradian-serving/tests/wire_stream_endpoint.rs`:

- `select_streams_header_rows_end_as_ndjson` —
  3-row SELECT yields 5 frames
  (`header` → 3×`row` → `end`); audit lands
  `execute_rows`.
- `insert_streams_single_command_frame` — INSERT
  yields a single `command` frame; audit lands
  `execute_command`.
- `parse_error_streams_single_error_frame` —
  unknown column → single `error` frame (code 1);
  audit lands `execute_error`.
- `pressure_deny_replaces_whole_stream_with_single_error_frame`
  — 16-byte budget → single `error` frame
  (code 4, cancel_cause `"pressure_deny"`); no
  header/row leaks pre-admission; audit lands
  `pressure_deny`.
- `deadline_echoes_on_header_and_end` — client
  deadline echoes on `header`, not on `end`.
- `unauthenticated_stream_requests_are_rejected` —
  401 without the admin bearer.
- `mid_scan_cancel_by_request_id_ends_stream_with_error_frame`
  — 500-row scan with a 50ms OS-thread canceller;
  trailing frame is `error` (`cancel_cause: "client"`)
  OR `end` (fast-hardware race, both documented
  legal).

## Scope

**In scope:**
- One new route, one new handler.
- One new serialization type (`WireStreamFrame`).
- TypeScript `streamSql` async generator.
- Query Workbench stream checkbox + incremental
  result pane.
- Seven integration tests.

**Out of scope — explicit follow-ups:**
- **Incremental scan.** The `SqlEngine` still
  materializes before serialization. True
  row-by-row iteration needs an engine-level
  change (iterator trait, backpressure semantics,
  row-buffer sizing). Separate slice.
- **SSE variant.** Some callers prefer
  `text/event-stream`. Trivial to add alongside
  NDJSON if a caller needs it.
- **mTLS-derived principals on HTTP.** Audit
  entries still stamp `principal_id:
  "bootstrap-admin"`.
- **Chunked transfer-encoding tuning.** Axum
  currently concats the whole body before writing;
  switching to `Body::from_stream` with a
  per-frame mpsc would flush each frame
  independently and reduce peak buffer size
  further. Deferred.
- **Streaming `execute_rows` audit entry on
  partial cancellation.** Today the audit entry
  reflects the FINAL count — if the scan is
  cancelled after emitting 100 of 1000 rows, the
  audit records `rows_returned: 0` (via the error
  branch). A partial audit shape is a separate
  design slice.
- **WebSocket variant.** Deferred; separate ADR
  when push streaming lands.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  wire_stream_endpoint --locked` runs 7 tests, all
  passing, in ~3 seconds.
- `cargo test --workspace --locked` remains green;
  clippy clean under default and feature
  combinations.
- UI typecheck + prod build + 11 vitest smoke
  tests pass. Bundle grows ~4 KB (246 → 251 KB
  raw, 75 → 76 KB gzip).
- Operators now have two shapes for the HTTP SQL
  bridge: `/execute` (single JSON response, best
  for small results) and `/stream` (NDJSON, best
  for large results or interactive rendering).
  Both share memory-pressure + cancel-in-flight +
  deadline + audit end-to-end.
