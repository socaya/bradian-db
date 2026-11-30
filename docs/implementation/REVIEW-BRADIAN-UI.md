# Review — Bradian Studio (apps/bradian-ui)

**Author:** engineering review
**Date:** 2026-11-29
**Companion to:** `REVIEW-ADR-0344-0361.md`

## 1. Stack snapshot

- **Framework:** React 18.3.1 + TypeScript 5.6.3.
- **Build:** Vite 5.4.10; `npm run build` = `tsc -b && vite build`.
- **Router:** React Router 6.27.0.
- **Data fetching:** TanStack Query 5.59.16.
- **Dev server:** port 5173, proxies `/api` to `127.0.0.1:8080`.
- **Lockfile:** `package-lock.json` is 61 KB, pinned, current.
- **Test framework:** **none configured.** No `test` /
  `test:unit` script, no `jest.config.js` or `vitest.config.ts`.

## 2. Route inventory

| Route                 | Status   | Backend                                              |
|-----------------------|----------|------------------------------------------------------|
| Overview              | live     | `GET /api/analytics/v1/engine/health` (15 s polling) |
| Query Workbench       | live     | `POST /api/analytics/v1/query` + `/query/explain`    |
| Query History         | live     | `GET /api/analytics/v1/jobs`                         |
| Data Products         | live     | `GET/POST /api/analytics/v1/data-products`           |
| Storage Catalog       | live     | `GET /api/analytics/v1/catalog` + `/freshness`       |
| Benchmarks            | **static** — hard-coded sample data                 |
| DHIS2 Parity          | **static** — hard-coded implementation matrix       |
| Settings              | **UI-only** — checkboxes don't POST; buttons disabled |
| Data Sources          | **stub** — empty page                                 |
| Materialized Views    | **stub** — "live listing pending"                     |
| Backups & Recovery    | **stub** — refers to admin CLI                       |
| Distributed Nodes     | **stub** — empty list                                 |
| Reconciliation        | **stub** — empty list                                 |
| Security & Audit      | **stub** — empty principals/audit                    |

Five of fourteen routes render empty-state placeholders; one
renders static content and one has non-functional controls.

## 3. Wire protocol integration — none

The UI talks to the analytics HTTP endpoints only. **It has
no client for the ADRs 0338–0360 wire protocol** (typed row
sets, memory-pressure refusals, cancellation, deadlines,
audit-rich responses). The analytics endpoints are a separate
surface served over REST/JSON; the wire protocol is a
different socket.

This is a gap, but it isn't necessarily *this slice's* gap.
The current UI is a DHIS2-analytics console, not a generic
SQL workbench. Giving it a wire-protocol client is a
dedicated feature slice, not a bug fix.

## 4. Brand compliance

The 2026-11-15 rename from "DAP" to "Bradian" caught almost
everything. Two residues remain in the UI source tree:

1. `apps/bradian-ui/src/pages/QueryWorkbench.tsx:56` — help
   text reads "DAP DSL" instead of "Bradian DSL".
2. `apps/bradian-ui/src/api/types.ts:1` — top comment
   references "dap-serving / dap-core / dap-planner".

Public titles and the Studio shell already say "Bradian".
These two are the last visible strings.

## 5. Auth state

The Studio is a development UI with no login. The README
notes this explicitly. The server-side `BRADIAN_API_TOKEN` is
loopback-only; it doesn't help in a browser. Per CLAUDE.md
§6, authn through the UI must not claim security until TLS +
per-user authz lands — the current pre-alpha state is the
honest shape.

## 6. Gaps worth closing

Ranked by value-per-effort.

### Low-hanging / this turn

1. **Brand-compliance fix** — the two "DAP" residues. Trivial
   edit; closes a CLAUDE.md §1 item.
2. **Test harness bootstrap** — install `vitest` + `@testing-library/react`
   at pinned versions; add one smoke test per live page
   (render + an assertion that a known DOM node exists). Not
   comprehensive coverage; just the scaffolding so future
   slices can add targeted tests without a per-slice setup
   tax.
3. **Settings page honesty** — its "Validate & apply" button
   is permanently disabled and the state doesn't persist.
   Either wire it to the backend (big), or make the page
   visibly read-only so operators don't think they're
   configuring something that's going to persist (small).
   The honest choice is the small one.

### Medium

4. **Wire into the audit log.** ADRs 0354–0359 added
   `duration_ms`, `rows_returned`, `bytes_emitted`,
   `deadline_ms`, `cancel_cause` to the audit JSONL.
   Operators who open the Studio get `/api/analytics/v1/jobs`
   — that endpoint doesn't carry these fields. Either the
   backend surfaces them, or the Security & Audit page
   streams/paginates the raw JSONL. The JSONL path is the
   simpler slice.
5. **Replace the five static/stubbed pages with explicit
   "not implemented" messaging.** Each page silently
   shows an empty list today; a user can't tell it from a
   loaded-but-empty state. A banner reading "This surface
   is CLI-driven; see `bradian-admin --help`" matches
   CLAUDE.md §2's honest-reporting rule.

### Larger

6. **A wire-protocol TypeScript client** targeting the
   bradian-serving socket. New feature, not a gap in what
   shipped.
7. **A real login flow** — blocked on backend TLS/mTLS and
   per-user authz (CLAUDE.md §6).

## 7. What this review will trigger

- Docs land as this and `REVIEW-ADR-0344-0361.md`.
- Fix the two DAP residues (§4).
- Install `vitest` and ship one smoke test to land the
  harness (§6 item 2).
- Add honest "CLI-driven" messaging on the five stub pages
  (§6 item 5) — or at least on the ones that have a real
  CLI replacement today (Backups, Data Sources).

Everything beyond that is dedicated follow-up slice work.
