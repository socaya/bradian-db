# ADR 0364 — `WireAuditFields` builder for `audit_record`

## Status

Accepted. Closes the §3 observation in
`REVIEW-ADR-0344-0361.md`:

> `AuditEntry` is approaching ten fields. The struct is
> additive but any downstream consumer that destructures
> positionally will keep breaking as fields are added.
> A dedicated builder (or splitting the payload fields
> into a nested struct) is worth considering before
> field #12.

The relevant downstream consumer was the wire handler's
own `audit_record()` method — which had grown to **11
positional arguments** (`&self, principal_id, action,
target, detail, plan_fingerprint, duration_ms,
rows_returned, affected_rows, bytes_emitted, deadline_ms,
cancel_cause`) and `#[allow(clippy::too_many_arguments)]`
had been on it since ADR 0355.

## Context

Over ADRs 0345 → 0359 the `AuditEntry` struct grew from 4
fields to 10. Each time, the handler's `audit_record` call
sites had to pass one more positional `None` (or `Some(x)`
for the one site that cared). A typical call site had
drifted to something like:

```rust
self.audit_record(&who, "execute_rows",
    &audit_target_of(&sql),
    Some(format!("rows={rows_returned}; sql={}", truncate_sql(&sql))),
    fp.clone(), elapsed_ms(),
    Some(rows_returned as u64), None,
    Some(payload_bytes), deadline_ms, None);
```

Unreadable. Also a trip hazard: the ADR 0359 refactor added
a `cancel_cause` positional at the end and the compiler
caught "you're passing 10 args instead of 11" at every
site — but if a future ADR adds an audit field in the
*middle* (unlikely but legal), the compiler stays silent
while semantics shift.

## Decision

Introduce a local-to-wire `WireAuditFields` struct with
named fields and `#[derive(Default)]`. Rewrite
`audit_record(...)` to take a single `WireAuditFields`:

```rust
#[derive(Default)]
struct WireAuditFields {
    action: &'static str,
    target: String,
    plan_fingerprint: Option<String>,
    detail: Option<String>,
    duration_ms: Option<u64>,
    rows_returned: Option<u64>,
    affected_rows: Option<u64>,
    bytes_emitted: Option<u64>,
    deadline_ms: Option<u64>,
    cancel_cause: Option<String>,
}

fn audit_record(&self, principal_id: &str, fields: WireAuditFields) { ... }
```

Call sites now look like:

```rust
self.audit_record(&who, WireAuditFields {
    action: "execute_rows",
    target: audit_target_of(&sql),
    detail: Some(format!("rows={rows_returned}; sql={}", truncate_sql(&sql))),
    plan_fingerprint: fp.clone(),
    duration_ms: elapsed_ms(),
    rows_returned: Some(rows_returned as u64),
    bytes_emitted: Some(payload_bytes),
    deadline_ms,
    ..Default::default()
});
```

### `action: &'static str`

Every action name in the handler is a compile-time string
constant (`"execute_rows"`, `"session_cancel"`, etc.) so
`&'static str` is the natural type. `target: String`
stays dynamic because `audit_target_of(sql)` builds it per
statement.

### `..Default::default()`

Lets every call site mention only the fields it populates.
The ten sites touched here each name 2–8 fields; none have
to think about the ones they don't care about.

### No change to `bradian_security::AuditEntry`

`AuditEntry` was already a struct with named fields and
`#[serde(default, skip_serializing_if = "Option::is_none")]`
on every optional payload field. The pain was purely at
the wire handler's public method signature. `AuditEntry`
itself was fine; nothing in the security crate changed.

## Scope

**In scope:**
- `WireAuditFields` struct local to `wire.rs`.
- `audit_record(...)` rewrite: 2 positional args
  instead of 11.
- Ten call sites rewritten (session_open, session_cancel,
  2 × session_close for eof/err, session_close for bye,
  authz_deny, pressure_deny, execute_rows, execute_command,
  execute_error).
- `#[allow(clippy::too_many_arguments)]` removed from
  `audit_record` (no longer needed).

**Out of scope:**
- **Making `WireAuditFields` public.** Nothing outside
  `wire.rs` emits audit records today; keep it crate-
  private.
- **Builder-pattern API** (e.g. `.detail(x).duration_ms(y)`).
  The struct literal + `..Default::default()` idiom is
  already the Rust-idiomatic builder. A fluent API would
  add zero value.

## Consequences

- Each call site reads as "which fields matter for this
  action" instead of "did I count the `None`s right."
- Adding a future audit field (e.g. ADR 0365's hypothetical
  `pre_scan_bytes`) is one line on the struct + one line
  on the one or two call sites that care. The other eight
  sites compile unchanged.
- 84 wire tests + the full workspace pass; clippy green
  under `cargo clippy --workspace --all-targets --locked
  -- -D warnings`.
