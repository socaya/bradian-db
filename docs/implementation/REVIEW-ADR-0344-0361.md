# Review — ADRs 0344–0361

**Author:** engineering review
**Date:** 2026-11-29
**Scope:** The batch of work since ADR 0343. Nothing earlier
is re-audited here; refer to the master roadmap and the
Bradian V1.1 engineering audit for anything before ADR 0344.

This document is a status snapshot, not a design doc. It
inventories **what shipped**, **what's explicitly left as
follow-up work** by each ADR, and **where the correctness or
operator-visibility gaps are** that haven't been written into a
follow-up note yet. It exists so the next slice decisions aren't
driven by whichever ADR I remember best; they're driven by the
written record.

## 1. What shipped

### 1.1 Security + identity (0344)

- **ADR 0344** — JWKS EdDSA dispatch. `JwkVerifyingKey` gained
  an `Eddsa` variant; `kty=OKP, crv=Ed25519, x` parses into an
  `ed25519_dalek::VerifyingKey`; `load()` and `verify()`
  dispatch through it. Four new tests cover the OKP JWK
  round-trip, Ed448 rejection, missing/wrong-length `x`, and
  a mixed RSA+Ed25519 cache lookup.

### 1.2 Engine-sourced column types (0347, 0348, 0349, 0350, 0352, 0353)

An interlocking cluster that moves column-type information from
the wire layer's row-based inference (ADR 0340) into the SQL
engine so empty / all-null result sets still ship typed columns.

- **ADR 0347** — base case. `SqlResultSet::Rows` gains a
  `column_types: Vec<DataType>` field. Seven SELECT paths populate
  it from the catalog when every projection is a bare column;
  the wire layer prefers engine-sourced types over row inference.
- **ADR 0348** — aggregates. `aggregate_result_type(spec, table)
  -> Option<DataType>` mirrors every `AggSpec` output
  (CountStar → Int64, Min/Max → source column, Sum/Avg with
  integer widening, etc.). Wired into five scalar-aggregate
  emission sites across all four SQL engines.
- **ADR 0349** — set operators. UNION / UNION ALL / INTERSECT /
  EXCEPT carry the first arm's `column_types` forward; drop to
  empty if any arm lacks them.
- **ADR 0350** — scalar functions and `*Expr` aggregates.
  `func_result_type(fe, table) -> Option<DataType>` covers
  every `FuncExpr` variant (Upper/Lower/Concat → Text; Length →
  Int64; Cast → explicit target; BinOp → Decimal if either
  side is Decimal else Int64; Now/TimestampAdd → TimestampTz;
  etc.). Also delegates the six `*Expr` aggregate variants.
- **ADR 0352** — per-column agreement across set-op arms.
  Tightens 0349: drop to empty if any column disagrees
  element-wise, not just if an arm is untypable.
- **ADR 0353** — regression test correcting an incorrect
  "follow-up" claim in ADR 0350. Qualified `alias.col` in
  grouped joins already worked end-to-end because
  `build_composite_table` names columns literally `alias.col`.
  No code change; just a test.

### 1.3 Audit log evolution (0345, 0354, 0355, 0356, 0358, 0359)

The `bradian_security::AuditEntry` record grew from three
optional fields (plan_fingerprint, detail, duration_ms) to
seven. Every one of the new fields uses `#[serde(default,
skip_serializing_if = "Option::is_none")]` so the JSONL stays
forward- and backward-compatible.

| ADR  | Field              | Shape        | Scoped to                                    |
|------|--------------------|--------------|----------------------------------------------|
| 0345 | `plan_fingerprint` | `Option<String>` | Every Execute-path action                |
| 0354 | `duration_ms`      | `Option<u64>`    | Every Execute-path action                |
| 0355 | `rows_returned`    | `Option<u64>`    | `execute_rows`                           |
| 0355 | `affected_rows`    | `Option<u64>`    | `execute_command`                        |
| 0356 | `bytes_emitted`    | `Option<u64>`    | `execute_rows` + `pressure_deny`         |
| 0358 | `deadline_ms`      | `Option<u64>`    | Every Execute-path action (when client set it) |
| 0359 | `cancel_cause`     | `Option<String>` | `session_cancel` (`admin` / `client` / `deadline`) |

An operator query like

```sh
jq 'select(.action == "execute_rows"
        and .duration_ms > 1000
        and .bytes_emitted > 1048576)
     | .target, .plan_fingerprint' audit.log
```

finds slow, wire-heavy statements by target without touching
the free-text `detail` field.

### 1.4 Cancellation (0346, 0351, 0357, 0359, 0360, 0361)

The cooperative-cancellation primitive from ADR 0346 grew
preemptive mid-scan semantics (0351 shared the registry Arc
with `ScanControl::check`), a client-attached deadline (0357,
0358), cause attribution (0359), client-side helpers (0360),
and admin-side enumeration (0361).

Three cancel paths tag themselves distinctly:

| Trigger                                      | Audit cause  |
|----------------------------------------------|--------------|
| `WireServer::cancel_session(id)`             | `admin`      |
| `WireMessage::Cancel { session }` on wire    | `client`     |
| ADR 0357 deadline watcher                    | `deadline`   |

The per-session registry entry is now a `CancelHandle` holding
two Arcs (`Arc<AtomicBool>` flag + `Arc<AtomicU8>` cause).
Writers set cause then flip flag under SeqCst; readers observe
flag then load cause.

### 1.5 Wire protocol surface (0346, 0357, 0360)

| Message                               | Added in |
|---------------------------------------|----------|
| `Cancel { session }`                   | 0346     |
| `Execute { sql, deadline_ms? }`        | 0357     |

Legacy frames without `deadline_ms` deserialize to `None`.

Client helpers (`WireClient`):

- `execute(sql)`, `execute_with_deadline(sql, ms)` (0357)
- `cancel(session)`, `cancel_self(self)` (0360)
- `bye(self)` (unchanged)

Server helpers (`WireServer`):

- `cancel_session(id)` (0346), `is_session_cancelled(id)`
- `active_sessions() -> Vec<u64>` (0361)
- `with_memory_pressure(h)` (0337), `with_audit_log(a)` (0339)

### 1.6 Test counts

85 wire tests; 81 security tests; workspace clippy green under
`cargo clippy --workspace --all-targets --locked -- -D warnings`.

One pre-existing test failure persists —
`base_expression_bundle::cast_bad_target_rejected`. Verified
against clean `main` pre-batch, it's independent of ADRs
0344–0361. Separate follow-up.

## 2. Explicit follow-ups still open

Each of these is a line item from an ADR's own "out of scope"
section. They exist because the primary slice chose to be
narrow; they haven't been silently dropped.

### Correctness

- **Session-engine scalar function support (ADR 0350).** The
  three session engines (`history_sql`, `domain_sql`,
  `mvcc_sql`) iterate `plain_projections: Vec<Projection>`
  instead of `select_items: Vec<SelectItem>`, so they can't
  accept `SelectItem::Func` at all. Adding function support
  there is independent of column typing; it would also need
  to thread `func_result_type` into those paths.
- **Bare `Decimal` literal precision/scale (ADR 0350).**
  `func_arg_type(FuncArg::Literal(Value::Decimal(_)))`
  returns `None` because a bare Decimal literal arrives
  without declared precision/scale. A principled inference
  looking at siblings in the expression tree is a
  follow-up — currently CAST / arithmetic over Decimal
  literals surfaces `WireType::Unknown`.
- **Cross-arm set-operator type promotion (ADR 0352).**
  ADR 0352 clears `column_types` when arm types disagree.
  Promotion rules (Int32 ⊕ Int64 → Int64 with cell
  rewriting; Decimal scale widening) require either payload
  rewriting during merge or a wire protocol that carries
  catalog-level precision; both are larger slices.

### Observability

- **Microsecond precision for `duration_ms` (ADR 0354).**
  Milliseconds match `timestamp_ms` precision but hide
  sub-ms execution. Easy to add; the field would have to
  be renamed `duration_us` or carry a sibling.
- **Per-phase duration breakdown (ADR 0354).** Current
  duration wraps the whole Execute arm — parse + plan +
  scan + emit. Operators chasing a planner regression
  need the split.
- **Per-column-type byte breakdown (ADR 0356).**
  `bytes_emitted` is a scalar; per-column cost hides
  whether a slow result set was one giant JSON cell or a
  million small ints.

### Cancellation / timeouts

- **End-to-end mid-scan cancellation test (ADR 0351, 0357,
  0359).** All three ADRs flagged this: a deterministic
  "statement takes 50ms, deadline is 10ms, expect
  ErrorMsg(5) + Bye" test needs either sleep-based SQL
  (not available in the G12 profile) or a synthetic
  blocking scan harness. The unit tests pin the plumbing;
  the integration test is the remaining gap.
- **Statement-scoped cancellation without session
  termination (ADR 0357).** A deadline-triggered timeout
  currently ends the whole session (matching Postgres'
  conservative default). Scoping the cancel to a single
  statement requires a second per-statement cancel Arc so
  the deadline watcher and a hypothetical "statement
  cancel" API target a different flag than session-level
  cancel.
- **Preemptive cancellation for non-SELECT paths (ADR
  0351).** INSERT / UPDATE / DELETE don't currently call
  `ScanControl::check()` at step boundaries. Mid-commit
  cancellation of DML is unsafe anyway; a pre-commit
  check before the WAL batch is the honest scope.
- **Session-engine scan sharing (ADR 0351).** The three
  session engines build their own `ScanControl` per
  session; wiring the wire handler's cancel Arc into
  those isn't done. No wire-level consumer today (the
  handler only wraps `SqlEngine`), so this is latent.
- **Per-session metadata (ADR 0361).** `active_sessions()`
  returns ids only. Admin tooling wanting session age,
  principal, or last-SQL-fingerprint per entry needs
  `session_info(id) -> SessionInfo`.

### Pre-existing / unrelated

- **`base_expression_bundle::cast_bad_target_rejected`
  failure.** Reproduces on clean `main` pre-batch.
  `SELECT CAST(qty AS VARCHAR) FROM t.public.items WHERE
  id = 1` returns an error, but not the `SqlError::Unsupported`
  variant the test expects. The behaviour probably needs a
  check routed through the CAST target validation; filed
  as a standalone follow-up.

## 3. Gaps the ADRs didn't flag explicitly

These are observations from reviewing the batch in one pass.
None of them block the current cadence; they're just visible
rough edges.

- **Audit `AuditEntry` is approaching ten fields.** The
  struct is additive but any downstream consumer that
  destructures positionally will keep breaking as fields
  are added. A dedicated builder (or splitting the
  payload fields into a nested struct) is worth
  considering before field #12.
- **`WireMessage::Execute { sql, deadline_ms }` is the
  only breaking-looking wire message.** A future
  `priority`, `read_consistency`, or `response_format`
  field would want the same `#[serde(default)]` treatment.
  Writing a one-line test for "legacy Execute frame
  deserializes to current shape" every time is tedious.
  A single parametrised test would be cleaner.
- **`WireClient::execute` + `execute_with_deadline`
  returns a raw `WireMessage`.** Callers always match on
  `RowSet` / `Command` / `ErrorMsg` / `Cancel` /
  `Execute` / etc. A typed `ExecuteResult` enum would
  save the `panic!("expected RowSet")` pattern from
  cropping up in every integration test.
- **The deadline watcher's `completed.store(true)` then
  `h.abort()` is repeated at every Execute exit path
  (success, pressure deny, continue).** A guard struct
  that handles both on drop would collapse that pattern
  the way `CancelGuard` already does for the registry.
- **No end-to-end test exercises the full matrix:**
  `(deadline=Some, large scan, memory-pressure installed,
  audit log installed)`. The individual axes are each
  tested; the interaction isn't. Worth one test.

## 4. UI state

See `apps/bradian-ui/` audit in the companion report (filed
as a follow-up document when the audit lands).

## 5. What to ship next

Picking the highest-signal items from §2 and §3:

1. **Fix the pre-existing `cast_bad_target_rejected`
   failure.** Running one test under `-D warnings` and not
   investigating the error variant is the kind of
   accumulated drift that eats a Saturday later.
2. **Deterministic mid-scan cancellation test with a
   synthetic scan harness.** Closes a line item in three
   separate ADRs. One well-scoped primitive change
   (a test-only `ScanControl::install_row_hook`) would
   unblock the cancellation integration test and the
   deadline-fires test both.
3. **Builder for `AuditEntry` payload fields.** Prevents
   the 7-arg → 10-arg → 15-arg drift in
   `audit_record(...)`. Low risk, high readability win.
4. **UI work: TBD pending the audit.**

The order above is not the commit order — it's the "which
gap matters most if we have to stop" ordering.
