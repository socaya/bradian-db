# ADR 0371 — `StaticSnapshotBanner` on Benchmarks + DHIS2 Parity

## Status

Accepted. Closes the small REVIEW-BRADIAN-UI §6 item:

> **Benchmarks + DHIS2 Parity pages** — these render
> hardcoded static data. They're not *misleading* in
> the same way (no interactive controls that look live)
> so they didn't make the cut here. Could still benefit
> from an "as of" label.

Both pages now carry a dated snapshot banner so operators
can't mistake the numbers for live state.

## Context

ADR 0363 shipped `ReadOnlyBanner` for Studio surfaces that
*look* configurable but silently do nothing. Two routes
were deliberately out-of-scope then:

- **Benchmarks** — renders a hand-authored array of
  criterion runs with dates and deltas. The numbers
  look like a dashboard; they're a snapshot.
- **DHIS2 Parity** — renders a hand-authored matrix of
  implementation status. Looks live; it's a matrix
  file.

Neither is dangerous (no controls), but a user who
opens the page today has no signal that the data isn't
being refreshed. CLAUDE.md §2 wants that signal.

## Decision

New shared primitive in `States.tsx`:

```tsx
export function StaticSnapshotBanner({
  asOf,
  source,
}: {
  asOf: string;      // ISO date or short human text
  source?: string;   // optional free text
}) {
  return (
    <div className="state-line warn">
      <Pill tone="warn">static</Pill>
      <div style={{ flex: 1 }}>
        <div>
          These numbers are a snapshot captured <strong>{asOf}</strong>.
          They are not refreshed live and may lag the current engine.
        </div>
        {source && <div className="mono">Source: {source}</div>}
      </div>
    </div>
  );
}
```

Matches the house style — `state-line warn` +
`Pill tone="warn"` — that `ReadOnlyBanner`, `OfflineBanner`,
`StaleBanner`, and `PartialState` already use.

Mounted on:

| Route     | `asOf`      | `source`                                               |
|-----------|-------------|--------------------------------------------------------|
| Benchmarks | `2026-11-11` | `scripts/bench.sh`                                     |
| DHIS2 Parity | `2026-11-15` | `docs/dhis2-parity-matrix.md + crates/bradian-planner tests` |

The DHIS2 Parity date matches the Bradian rename cutover
in CLAUDE.md §4; the matrix was last authoritatively
refreshed against the engine around then.

## Scope

**In scope:**
- `StaticSnapshotBanner` primitive.
- Mounted on `Benchmarks.tsx` and `Dhis2Parity.tsx`.
- 3 new UI tests (12 total, 9 → 12):
  - `StaticSnapshotBanner` renders the pill, the as-of
    date, and the explanatory copy.
  - `source` prop shows / hides correctly.
  - `ReadOnlyBanner` (incidental coverage added since
    the component was sitting next to the new one):
    pill renders, CLI hint shows / hides.

**Out of scope:**
- **Auto-refresh of the static data.** Benchmarks
  could in principle stream the output of
  `scripts/bench.sh`; DHIS2 Parity could introspect
  the test matrix. Both are dedicated feature slices.

## Consequences

- An operator opening Benchmarks or DHIS2 Parity
  immediately sees a `static` pill + a dated line.
- The two UI primitives (`ReadOnlyBanner`,
  `StaticSnapshotBanner`) now cover both "interactive
  but non-functional" and "non-interactive and
  non-live" — the full matrix of CLAUDE.md §2
  honest-reporting shapes a Studio page can be.
- `npm run typecheck`, `npm run build`,
  `npm test` all green (12 tests pass; bundle 239 →
  239 KB, no measurable size change).
