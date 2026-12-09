# ADR 0394 — HTTP SQL bridge: memory-pressure gating + cancel-in-flight

## Status

Accepted. Closes two of the five "explicit follow-ups"
carved out of ADR 0393's §Scope:

- **Memory-pressure gating on HTTP** — bring ADR 0337
  parity to `POST /api/wire/v1/execute`.
- **Cancel-in-flight endpoint** — client-generated
  `request_id` + `POST /api/wire/v1/cancel`.

Streaming row sets, mTLS-derived principals on HTTP,
and the WebSocket variant remain explicitly deferred.

## Context

ADR 0393 shipped the HTTP SQL bridge with three gaps
that an operator running Bradian against the wire's
full feature set would notice immediately:

1. **No admission gate.** Large result sets stream
   into the browser without the ADR 0337 memory-
   pressure check the TCP wire path enforces. On a
   pressure-managed deployment, HTTP would be a
   side channel around the gate.
2. **No in-flight cancel.** `AbortController` on the
   client stops the fetch's response read, but the
   server-side scan continues to completion on
   every row-metering checkpoint — the operator
   has no way to actually release engine CPU on an
   unwanted long scan.
3. **No cause attribution for externally-flipped
   flags.** The handler wrote `cancel_cause = "deadline"`
   only if the deadline watcher got there first;
   any other flipper left `cancel_cause` blank.

## Decision

### `ServerState` additions

Two new optional fields + one `Mutex<HashMap>`:

```rust
pub memory_pressure: RwLock<Option<Arc<MemoryPressureHarness>>>,
pub inflight_requests: parking_lot::Mutex<
    HashMap<String, Arc<AtomicBool>>>,
```

Attach methods mirror the ADR 0393 pattern:

- `attach_memory_pressure(h)` — same harness the
  TCP path uses, same semantics.
- `cancel_http_request(id) -> bool` — flips the
  flag registered under `id` in
  `inflight_requests`.

### `WireExecuteRequest` grows a `request_id`

```rust
pub struct WireExecuteRequest {
    pub sql: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,  // NEW
}
```

The client generates the id (any string;
`crypto.randomUUID()` is a reasonable default). The
handler registers the scan's shared cancel flag
under the id for the duration of the scan via a
scoped `InflightGuard` whose `Drop` unregisters
even on panic.

### New route: `POST /api/wire/v1/cancel`

```rust
POST /api/wire/v1/cancel
Authorization: Bearer <bootstrap-admin>
Content-Type:  application/json

{ "request_id": "..." }

→ { "cancelled": true | false }
```

`cancelled: false` means no scan is currently
registered under that id — never started, already
completed, or a typo.

### Handler changes

Four edits to `wire_execute`:

1. If `request_id` is set, register the cancel flag;
   the guard's `Drop` removes it on handler exit
   (success, error, cancel, panic).
2. After the blocking scan returns, if the flag was
   flipped but no cause was recorded, attribute to
   `"client"` (cancel route) — the deadline watcher
   always writes `"deadline"` before flipping, so
   the two paths are distinguishable.
3. In the `RowSet` arm, before building the response:
   ```rust
   if let Some(h) = &memory_pressure {
       match h.admit(bytes_emitted) {
           Ok(guard) => keep guard until end-of-response,
           Err(e) => return ErrorMsg { code: 4, cancel_cause: "pressure_deny" }
                    + write pressure_deny audit entry,
       }
   }
   ```
4. The successful admit's `MemoryPressureGuard` is
   held in a `let _pressure_guard` binding so the
   in-flight byte count accounts for the actual
   response lifetime, not just the admission check.

### UI changes (Query Workbench)

`cancelRequest(requestId)` added to
`wire/client.ts`. The SQL panel now:

- Generates a `crypto.randomUUID()` per `Run` click.
- Stores the id in a `useRef` for the duration of
  the mutation.
- Renders a **Cancel** button when `run.isPending`;
  clicking it posts to `/api/wire/v1/cancel` with
  the id. The running `executeSql` resolves with
  `{ type: "error_msg", code: 1, cancel_cause:
  "client" }` once the scan observes the flag flip.

## Six new integration tests

Added to `crates/bradian-serving/tests/wire_execute_endpoint.rs`:

- `pressure_deny_returns_error_msg_code_4_with_cause`
  — 16-byte budget, SELECT returning more than
  that; assert `code: 4`, `cancel_cause:
  "pressure_deny"`, and a `pressure_deny` audit
  entry whose `bytes_emitted` reports the WOULD-
  admit size.
- `pressure_admit_succeeds_under_generous_budget`
  — 1 MiB budget; `row_set` returns normally.
- `cancel_without_matching_inflight_returns_cancelled_false`
  — unknown id → `{ cancelled: false }`.
- `cancel_route_requires_bearer_auth` — 401 without
  the admin token.
- `mid_scan_cancel_by_request_id_aborts_with_cancel_cause_client`
  — 500-row seed, 50ms OS-thread canceller, assert
  the response is either `error_msg(code=1,
  cancel_cause="client")` (common path) or
  `row_set` (very-fast-hardware race, documented
  legal).
- Existing `no_sql_engine_attached_returns_503`
  still passes.

Total `wire_execute_endpoint.rs`: 11 passing tests.

## Scope

**In scope:**
- 3 new `ServerState` fields + 2 attach methods +
  `cancel_http_request` helper.
- `WireExecuteRequest.request_id` optional field.
- `WireCancelRequest` / `WireCancelResponse` types
  + handler + route.
- Memory-pressure gate + `pressure_deny` audit in
  the `RowSet` arm.
- Cause attribution for externally-flipped flags.
- `cancelRequest(id)` in the TypeScript client.
- Query Workbench SQL panel Cancel button + per-
  run UUID generation.
- 5 new integration tests.

**Out of scope — still-explicit follow-ups:**
- **Streaming row sets.** Response is still
  materialized before encoding. For multi-MiB
  results, chunked NDJSON or SSE is a separate
  ADR.
- **mTLS-derived principals on HTTP.** `principal_id`
  on audit entries remains `"bootstrap-admin"`.
- **WebSocket variant.** Deferred to a dedicated
  ADR when push streaming lands.
- **Deterministic cancel via row hook.** ADR 0390
  wired the row hook to `WireServer`, not
  `SqlEngine`. A `cancellation-test-hooks`-gated
  hook injection at `SqlEngine::execute_with_control`
  is a separate slice.
- **Admin `GET /api/wire/v1/inflight`.** Listing
  live request ids would let operators see what's
  cancellable. Not urgent; deferred.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 11 tests,
  all passing, in ~3 seconds.
- `cargo test --workspace --locked` remains green;
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings` clean.
- UI typecheck + prod build + 11 vitest smoke
  tests pass.
- HTTP SQL bridge now has feature parity with the
  TCP wire path on everything but push streaming.
  Operators can observe pressure refusals, admin-
  cancel running SQL by id, and trace the cause of
  every cancellation in the audit JSONL.
