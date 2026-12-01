// State primitives: loading, empty, offline, degraded, partial, permission-denied, stale,
// conflicting, failed. Bradian every screen handle these deliberately.

import type { ReactNode } from 'react';
import { Pill } from './Pill';

export function LoadingLine({ label = 'Loading…' }: { label?: string }) {
  return (
    <div className="state-line">
      <span className="spinner" aria-hidden />
      <span>{label}</span>
    </div>
  );
}

export function EmptyState({
  title,
  description,
  action,
}: {
  title: string;
  description?: string;
  action?: ReactNode;
}) {
  return (
    <div className="panel">
      <div className="panel-body" style={{ textAlign: 'center' }}>
        <h3 style={{ marginBottom: 6 }}>{title}</h3>
        {description && (
          <p style={{ color: 'var(--text-secondary)', fontSize: 'var(--fs-13)' }}>
            {description}
          </p>
        )}
        {action && <div style={{ marginTop: 'var(--sp-3)' }}>{action}</div>}
      </div>
    </div>
  );
}

export function FailedState({
  title = 'The engine refused the request.',
  message,
  retry,
}: {
  title?: string;
  message: string;
  retry?: () => void;
}) {
  return (
    <div className="state-line err">
      <div style={{ flex: 1 }}>
        <div style={{ fontWeight: 600 }}>{title}</div>
        <div className="mono" style={{ marginTop: 2 }}>
          {message}
        </div>
      </div>
      {retry && (
        <button className="btn sm" onClick={retry}>
          Retry
        </button>
      )}
    </div>
  );
}

export function PermissionDenied({ what }: { what: string }) {
  return (
    <div className="state-line warn">
      <Pill tone="warn">permission denied</Pill>
      <span>You do not have access to {what}.</span>
    </div>
  );
}

export function PartialState({
  partial,
  missing,
}: {
  partial: string[];
  missing: string[];
}) {
  if (partial.length === 0 && missing.length === 0) return null;
  return (
    <div className="state-line warn">
      <Pill tone="warn">partial coverage</Pill>
      <div className="mono" style={{ fontSize: 'var(--fs-12)' }}>
        {partial.length > 0 && <>partial: {partial.join(', ')} · </>}
        {missing.length > 0 && <>missing: {missing.join(', ')}</>}
      </div>
    </div>
  );
}

export function OfflineBanner() {
  return (
    <div className="state-line warn">
      <Pill tone="warn">offline</Pill>
      <span>
        The engine looks offline. Displaying the last snapshot that reached this browser —
        provenance may be stale.
      </span>
    </div>
  );
}

export function StaleBanner({ ageMs }: { ageMs: number }) {
  const minutes = Math.round(ageMs / 60_000);
  return (
    <div className="state-line warn">
      <Pill tone="warn">stale</Pill>
      <span>Data last refreshed {minutes} minute{minutes === 1 ? '' : 's'} ago.</span>
    </div>
  );
}

// A screen that renders FIXED data captured at a point in
// time (benchmark runs, compatibility matrices, etc.). The
// banner tells the operator the age so they don't mistake
// the numbers for live state. Linked to CLAUDE.md §2 and
// paired with `ReadOnlyBanner` below.
export function StaticSnapshotBanner({
  asOf,
  source,
}: {
  asOf: string;      // ISO date or short human text, e.g. "2026-11-11"
  source?: string;   // optional free text, e.g. "scripts/bench.sh"
}) {
  return (
    <div className="state-line warn">
      <Pill tone="warn">static</Pill>
      <div style={{ flex: 1 }}>
        <div>
          These numbers are a snapshot captured <strong>{asOf}</strong>.
          They are not refreshed live and may lag the current
          engine.
        </div>
        {source && (
          <div className="mono" style={{ marginTop: 2, fontSize: 'var(--fs-12)' }}>
            Source: {source}
          </div>
        )}
      </div>
    </div>
  );
}

// A screen that renders controls which are NOT wired to the
// backend in the current pre-release. The user sees the
// planned shape of the feature but any input is a no-op.
// Linked to CLAUDE.md §2 — "explain incomplete functionality
// accurately in README and UI". A sibling `cli` prop points
// operators at the working alternative when one exists.
export function ReadOnlyBanner({ cli }: { cli?: string }) {
  return (
    <div className="state-line warn">
      <Pill tone="warn">preview</Pill>
      <div style={{ flex: 1 }}>
        <div>
          This screen is a preview of a planned feature. Inputs
          are not persisted and buttons are disabled.
        </div>
        {cli && (
          <div className="mono" style={{ marginTop: 2, fontSize: 'var(--fs-12)' }}>
            Use {cli} in the meantime.
          </div>
        )}
      </div>
    </div>
  );
}
