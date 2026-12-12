# ADR 0419 — Studio Security page shows OU + URI

## Status

Accepted. Closes the "Studio Security page
columns for OU / URI" follow-up from ADR 0416
§Scope (and ADR 0417 by symmetry — both paths
feed the same two fields).

## Context

ADRs 0416 + 0417 + 0418 shipped `principal_ou`
and `principal_uri` into audit entries from
XFCC + nginx subject-DN headers (with SPIFFE
trust-domain gating). The Studio Security page
still showed only the CN, so operators running
Istio / Linkerd / Envoy / nginx had to shell to
`tail audit.jsonl | jq` to see role + SPIFFE
attribution.

## Decision

Extend the audit log table on the Studio
Security page to show OU + URI when present.

### TypeScript type

`AuditEntry` in `apps/bradian-ui/src/api/types.ts`
gains two optional fields:

```ts
principal_ou?: string;
principal_uri?: string;
```

### Table cell

The existing "Principal" column now renders:

```
alice     OU=analysts
          spiffe://cluster.local/ns/db/sa/alice
```

- OU appears inline next to the CN in a muted
  mono style (role hint; takes little space).
- URI appears on a second line below, muted
  and truncated to 44 chars with full value in
  the `title` attribute for hover.
- Both fields are hidden entirely when absent.

No new column — adding one would push the table
past the viewport. The inline layout preserves
information density for the common case
(pre-ADR 0416 or Raw-format deployments where
only CN is populated).

### One new vitest case

`renders_ou_and_spiffe_uri_alongside_principal_when_present`
mocks `/api/analytics/v1/audit/tail` with an
entry containing both fields and asserts
`OU=analysts` and the full SPIFFE URI render.

12 vitest tests pass (was 11).

## Scope

**In scope:**
- Two TypeScript type fields.
- One inline render block in `Security.tsx`.
- One vitest case.
- One ADR.

**Out of scope — explicit follow-ups:**
- **Filter by OU / URI.** The ADR 0388 audit-
  tail filter config takes `principal`,
  `action`, `since_ms` but not OU. Deferred
  until operators report wanting to dashboard
  by role.
- **Cardinality-safe display for many OUs /
  URIs.** The current rendering is one line per
  row. A future UI slice could add an "unique
  OUs seen" summary at the top for burst audit
  investigation.
- **SPIFFE URI as a link.** Currently rendered
  as muted text. A future slice could link it
  to an operator-configured workload-identity
  console (Istio dashboard, Consul-Connect
  topology).

## Consequences

- Workspace-wide default build unchanged (UI-
  only slice).
- `cd apps/bradian-ui && npm run typecheck`:
  clean.
- `cd apps/bradian-ui && npm test`: 12 tests,
  all passing (was 11).
- `cd apps/bradian-ui && npm run build`: prod
  bundle grows ~1 KB (251 → 252 KB raw,
  76.0 → 76.2 KB gzip).
- The ADR 0416/0417/0418 server-side work is
  now visible end-to-end in the Studio;
  operators running Istio / nginx get per-role
  + per-workload audit visibility without
  shelling.
