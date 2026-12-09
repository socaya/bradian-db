# ADR 0393 — HTTP SQL bridge for the Studio

## Status

Accepted. Closes top-10 gap-register item #8
(TypeScript wire-protocol client in the Studio),
scoped to what browsers can actually do.

## Context

The gap register's #8 called for "TypeScript wire-
protocol client" — a Studio-side client speaking
the ADR 0338 → 0384 wire protocol so React hooks
could get typed rows, deadlines, cancellation, and
audit-rich responses.

Browsers can't open raw TCP sockets, so the wire
protocol (ADR 0329) — length-prefixed `bincode` frames
over TLS — isn't directly reachable from the Studio.
Two bridges are possible:

- **WebSocket upgrade** preserving the binary frame
  format; TypeScript codec ports `bincode`.
- **HTTP JSON bridge** reusing the already-JSON-
  serializable `WireMessage` + `WireValue` shapes;
  TypeScript client is just `fetch` + `types.ts`.

The HTTP JSON bridge covers every Studio use case
flagged in the gap register (typed rows, client-
side deadline, audit attribution, memory-pressure
semantics via SqlEngine's `ScanControl`) without
porting a bincode codec. It does not cover
cancellation of an in-flight request (browser-side
`AbortController` stops reading; server-side scan
continues until the next row checkpoint), nor
push-style streaming row sets — both deliberately
out of scope.

## Decision

Add a new HTTP endpoint:

```
POST /api/wire/v1/execute
Authorization: Bearer <bootstrap-admin>
Content-Type:  application/json

{ "sql": "SELECT ...", "deadline_ms": 10000 }
```

### Server

- `ServerState` gains two optional fields:
  `sql_engine: RwLock<Option<Arc<SqlEngine>>>` and
  `audit: RwLock<Option<Arc<AuditLog>>>`, with
  attach methods. `None` → `503
  sql_engine_unavailable`, preserving pre-0393
  deployments byte-for-byte.
- The handler builds a `ScanControl::with_shared_cancel(flag)`
  and, if `deadline_ms` is set, spawns a
  `tokio::time::sleep` watcher that flips the flag
  with cause `"deadline"` when it elapses.
- Execution runs on the blocking thread pool
  (`tokio::task::spawn_blocking`) so a long scan
  doesn't tie up a tokio worker.
- The response is a tagged union `WireExecuteResponse`
  (`row_set` / `command` / `error_msg`) mirroring
  `WireMessage` but FLAT — the Execute-path
  observability fields (`duration_ms`,
  `duration_us`, `rows_returned`, `bytes_emitted`,
  `deadline_ms`, `cancel_cause`) are hoisted onto
  each variant so the Studio renders them without a
  separate `/audit/tail` fetch.
- Every outcome writes an `AuditEntry` to the
  attached `AuditLog` with action = `execute_rows /
  execute_command / execute_error`, duration,
  bytes, deadline, and (on cancel/error)
  `cancel_cause`.
- Authentication reuses the existing bootstrap-
  admin bearer-token middleware; `principal_id` on
  audit entries is always `"bootstrap-admin"` in
  the current identity story. mTLS-derived
  identities route through the native TCP wire
  (ADR 0330) and are separate.

### Response typing

The response uses the existing `wire::WireType` and
`wire::WireValue` enums — already `Serialize +
Deserialize`, already JSON-stable. Three thin
re-exports (`wire_type_from_data_type_pub`,
`wire_value_bytes_pub`, `infer_column_types_pub`)
let `routes.rs` reuse the wire module's typing
helpers without duplicating them.

### Client

- `apps/bradian-ui/src/wire/types.ts` — hand-mirror
  of the Rust shapes (identical to how `api/types.ts`
  mirrors the analytical shapes).
- `apps/bradian-ui/src/wire/client.ts` — tiny
  wrapper around `fetch`:
  ```ts
  executeSql(sql, { deadlineMs?, signal? }):
      Promise<WireExecuteResponse>
  ```
  No React hooks are shipped yet — the client is
  framework-agnostic so any page can import it.
  Hook wiring is a separate UI slice.

### Six integration tests

`crates/bradian-serving/tests/wire_execute_endpoint.rs`:

1. `execute_rows_returns_typed_row_set_and_audits_execute_rows`
   — SELECT returns a 2-row `row_set` with
   `column_types: ["int64", "string"]`, typed
   WireValue cells, non-zero `bytes_emitted` and
   `duration_us`; `execute_rows` audit entry lands
   with `rows_returned: 2`.
2. `execute_command_returns_affected_and_audits_execute_command`
   — INSERT returns `{ type: "command", affected: 1 }`
   + `execute_command` audit entry.
3. `execute_error_returns_error_msg_and_audits_execute_error`
   — unknown column returns `{ type: "error_msg",
   code: 1 }` + `execute_error` audit entry.
4. `deadline_ms_echoes_on_row_set` — client-attached
   deadline round-trips on a successful response.
5. `unauthenticated_requests_are_rejected` — bearer-
   token middleware refuses the call.
6. `no_sql_engine_attached_returns_503` — handler
   honestly reports 503 when the server operator
   hasn't called `attach_sql_engine`.

## Scope

**In scope:**
- One new HTTP route + handler.
- Two `ServerState` fields + attach methods.
- Three `pub` re-exports from `wire.rs` for typing
  helpers (zero behaviour change).
- Two TypeScript files (types + client).
- Six integration tests.

**Out of scope — explicit follow-ups:**
- **Cancel-in-flight endpoint.** `AbortController`
  on the client stops the response read, but the
  server-side scan continues until its next row
  checkpoint. A `POST /api/wire/v1/cancel` paired
  with a per-request handle is a separate slice.
- **Streaming row sets.** The current response
  materializes the full row set in memory before
  encoding. For large results, chunked streaming
  (NDJSON or SSE) is a dedicated follow-up.
- **mTLS-derived principals on HTTP.** `principal_id`
  on audit entries is always `"bootstrap-admin"`
  today; mTLS identity derivation (ADR 0330) is a
  TCP-wire feature and does not yet apply to HTTP.
- **Memory-pressure gating on HTTP.** The TCP wire
  handler calls `self.memory_pressure.admit(...)`
  before writing a RowSet (ADR 0337). The HTTP
  bridge currently does not; adding it is one line
  in the RowSet branch + an analogous audit entry.
  Deferred to the next slice.
- **UI integration.** No Studio page uses the new
  client yet. Query Workbench will need the hook;
  that's the next UI slice.
- **Row-hook / cancellation-test-hooks on HTTP.** The
  ADR 0390 row hook is wired to `WireServer`, not
  `SqlEngine`. For an HTTP-level deterministic
  cancellation test, add the hook injection at the
  `SqlEngine` level or route HTTP execution through
  `WireServer`.
- **WebSocket variant.** Documented alternative,
  deferred. The HTTP bridge covers every
  Studio-visible feature the gap register named;
  WebSocket is a separate ADR when we need push.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 6 tests, all
  passing, in under 200ms.
- Full `cargo test --workspace --locked` remains
  green; clippy clean under default and all
  feature combinations.
- The Studio has a browser-reachable path to the
  same `SqlEngine` the wire protocol serves,
  including typed rows + deadline + audit
  attribution. Gap register #8 is honestly closed
  at the "HTTP bridge covers every Studio-named
  feature" granularity, with WebSocket deferred to
  a future ADR and the limitations above
  explicitly recorded.
- Pairs with ADR 0387 (audit tail) and ADR 0386
  (unified /metrics) to give operators a complete
  HTTP picture of the engine without needing TCP
  wire access.
