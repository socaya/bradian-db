# ADR 0358 — Client-attached deadline echoed into audit

## Status

Accepted. Closes one of the two ADR 0357 follow-ups:

> **Deadline reporting in audit.** The audit entry for
> a deadline-triggered cancel currently shows up as
> `session_cancel` with no record of the deadline that
> triggered it. Carrying the deadline through to the
> audit detail is a small follow-up.

The structured `deadline_ms: Option<u64>` field now
rides every Execute-path audit entry so operators can
spot near-miss timeouts by comparing it against
`duration_ms`.

## Context

ADR 0357 added a per-statement client-side deadline
on `WireMessage::Execute`. Without threading it into
audit, operators had two problems:

1. **No near-miss visibility.** A statement that ran
   950ms under a 1000ms deadline is interesting
   signal — the next run might trip it. The audit
   log shipped `duration_ms` (ADR 0354) but not what
   the client thought the budget was.
2. **No post-hoc attribution.** When a deadline fires
   and the session ends with
   `session_cancel + ErrorMsg(5) + Bye`, nothing in
   audit says "this cancel was driven by a 1000ms
   deadline on `SELECT …`".

This slice solves (1) completely and (2) partially:
the deadline appears on the Execute-path entries
(authz_deny, pressure_deny, execute_rows,
execute_command, execute_error). The
`session_cancel` entry still doesn't say *why* — a
proper `cancel_cause` field is a separate follow-up
because it requires a second shared atomic to track
which path flipped the flag.

## Decision

Add a new optional field to `AuditEntry`:

```rust
/// ADR 0358 — client-attached statement deadline
/// (ADR 0357) echoed into audit so operators can
/// spot near-miss timeouts by comparing
/// `duration_ms` against `deadline_ms`.
#[serde(default, skip_serializing_if = "Option::is_none")]
pub deadline_ms: Option<u64>,
```

The wire handler's `audit_record` grows one
parameter. The Execute-path call sites (five of them)
pass through the `deadline_ms` already bound in the
`WireMessage::Execute { sql, deadline_ms }` pattern.
Session-lifecycle call sites
(session_open/close/cancel) pass `None`.

## Scope

**In scope:**
- `deadline_ms: Option<u64>` on `AuditEntry` with
  `skip_serializing_if` + `#[serde(default)]`.
- Wire handler threads the client's deadline through
  every Execute-path audit entry (authz_deny,
  pressure_deny, execute_rows, execute_command,
  execute_error).
- 1 new wire test (80 wire tests total):
  `audit_execute_rows_echoes_client_deadline_and_omits_when_absent`
  — a first statement with a 10,000ms deadline
  records `deadline_ms: 10000`; a second statement
  without a deadline omits the key entirely.

**Out of scope** (dedicated follow-up):
- **`cancel_cause` on `session_cancel`.** Attributing
  the flipped flag to deadline vs admin
  (`cancel_session`) vs client (`Cancel` message)
  requires a second shared atomic so the deadline
  task, admin path, and client-message path can each
  tag their cause before flipping the bit. Separate
  slice because it touches ADR 0346 cancellation
  plumbing.

## Consequences

- An operator running
  `jq 'select(.deadline_ms != null and .duration_ms > .deadline_ms * 0.8) | .target, .duration_ms, .deadline_ms' audit.log`
  gets a list of near-miss timeouts.
- JSONL stays forward- and backward-compatible.
- Workspace is green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`. 80 wire tests pass.
- Pre-existing `base_expression_bundle::cast_bad_target_rejected`
  failure remains unrelated.
