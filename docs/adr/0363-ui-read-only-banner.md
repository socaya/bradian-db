# ADR 0363 — Honest preview banners on six UI surfaces

## Status

Accepted. Closes the REVIEW-BRADIAN-UI §6 items 2 and 5:

> **Settings page honesty** — its "Validate & apply"
> button is permanently disabled and the state doesn't
> persist. … The honest choice is to make the page
> visibly read-only.
>
> **Replace the five static/stubbed pages with explicit
> "not implemented" messaging** — each page silently
> shows an empty list today; a user can't tell it from
> a loaded-but-empty state.

Directly tied to CLAUDE.md §2: *"explain incomplete
functionality accurately in README and UI"*.

## Context

Six Bradian Studio routes rendered UIs that **looked**
functional but silently did nothing or hid their
not-yet-live state behind a generic `EmptyState`:

| Route                 | Prior state                                           |
|-----------------------|-------------------------------------------------------|
| Settings              | Checkboxes + number inputs with disabled buttons; `useState`-backed changes that never persisted |
| Backups & Recovery    | `EmptyState` with CLI hint buried below the fold       |
| Data Sources          | Filter input, "Register source" link, empty table      |
| Distributed Nodes     | `EmptyState` with worker-registration hint             |
| Materialized Views    | "live listing pending" pill in the panel head          |
| Reconciliation        | `EmptyState` with `/sync` endpoint hint                |
| Security & Audit      | Two `EmptyState`s (principals + audit log)             |

An operator opening any of these sees a page that could
plausibly be a working feature with no rows yet. CLAUDE.md
§2 explicitly forbids that shape.

## Decision

New shared primitive in `src/components/States.tsx`:

```tsx
export function ReadOnlyBanner({ cli }: { cli?: string }) {
  return (
    <div className="state-line warn">
      <Pill tone="warn">preview</Pill>
      <div style={{ flex: 1 }}>
        <div>This screen is a preview of a planned feature.
             Inputs are not persisted and buttons are disabled.</div>
        {cli && (
          <div className="mono" style={{ marginTop: 2, fontSize: 'var(--fs-12)' }}>
            Use {cli} in the meantime.
          </div>
        )}
      </div>
    </div>
  );
}
```

Uses the existing `state-line warn` / `Pill tone="warn"`
house style so it visually matches `OfflineBanner`,
`StaleBanner`, and `PartialState`.

Mounted at the top of every stub route; where a working
CLI alternative exists the banner points at it.

Settings page additionally:

- Dropped `useState` — no state to mutate.
- Removed the `dirty` flag + the "Discard" / "Validate &
  apply" buttons entirely (not just disabled).
- Added `disabled readOnly` to every checkbox and number
  input so the keyboard path is also visibly disabled.

## Scope

**In scope:**
- `ReadOnlyBanner` primitive on `States.tsx`.
- Banner mounted on all six stub routes with per-route
  CLI hints.
- Settings page rewrite: inputs disabled, buttons removed,
  state hook dropped.
- 2 new tests (5 UI tests total, 3→5): one proves the
  banner renders and every input is disabled; one proves
  the CLI hint surfaces.

**Out of scope** (dedicated follow-up):
- **Wire-in-live audit log on Security & Audit page.**
  ADRs 0354–0359 added `duration_ms`, `rows_returned`,
  `bytes_emitted`, `deadline_ms`, `cancel_cause` to the
  audit JSONL. Streaming those into the UI is a separate
  observability slice.
- **Benchmarks + DHIS2 Parity pages** — these render
  hardcoded static data. They're not *misleading* in
  the same way (no interactive controls that look live)
  so they didn't make the cut here. Could still benefit
  from an "as of" label.

## Consequences

- An operator opening Settings, Backups, Data Sources,
  Distributed Nodes, Materialized Views, Reconciliation,
  or Security immediately sees a `preview` pill and a
  line of text telling them where to configure.
- Studio compliance with CLAUDE.md §2 improves from
  partial to complete across these six surfaces.
- `npm run typecheck`, `npm run build`, `npm test` all
  green (5 UI tests pass, 238→239 KB bundle).
