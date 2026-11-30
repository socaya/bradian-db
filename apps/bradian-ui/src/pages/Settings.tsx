// Settings — quotas, profiles, feature flags, retention.
//
// Honest state: this surface is a PREVIEW. None of the
// inputs below persist; the backend doesn't yet expose
// a /api/settings endpoint and the daemon's quotas /
// flags are read from startup config, not the UI. The
// controls render in their final shape so an operator
// can see what's coming, with a prominent read-only
// banner at the top (CLAUDE.md §2 — "explain incomplete
// functionality accurately in README and UI").

import { Pill } from '@/components/Pill';
import { ReadOnlyBanner } from '@/components/States';

interface FeatureFlag {
  key: string;
  label: string;
  description: string;
  enabled: boolean;
}

const DEFAULTS: FeatureFlag[] = [
  {
    key: 'zone_map_pruning',
    label: 'Zone-map segment pruning',
    description: 'Skip segments whose per-column min/max cannot satisfy the predicate.',
    enabled: true,
  },
  {
    key: 'parallel_aggregate',
    label: 'Parallel filter + aggregate',
    description: 'Shard batches across the rayon worker pool before merging partials.',
    enabled: true,
  },
  {
    key: 'spill_to_disk',
    label: 'Hash-aggregate disk spill',
    description: 'Flush the hash table to a temp file when memory exceeds the budget.',
    enabled: true,
  },
  {
    key: 'residency_policy_enforcement',
    label: 'Residency policy enforcement',
    description: 'Refuse federated fragments that exceed a worker\'s declared egress class.',
    enabled: true,
  },
];

interface Quota {
  key: string;
  label: string;
  value: number;
  unit: string;
}

const QUOTAS: Quota[] = [
  { key: 'memory_mb',    label: 'Per-query memory',             value: 1024, unit: 'MB' },
  { key: 'scan_rows',    label: 'Per-query scanned rows',        value: 10_000_000, unit: 'rows' },
  { key: 'export_rows',  label: 'Max export rows (bounded)',     value: 500_000,    unit: 'rows' },
  { key: 'job_ttl_min',  label: 'Async job retention',           value: 60, unit: 'minutes' },
];

export function SettingsPage() {
  const flags = DEFAULTS;
  const quotas = QUOTAS;
  return (
    <div className="stack">
      <div>
        <h1>Settings</h1>
        <p className="page-sub">
          Query quotas, workload profiles, feature flags and retention windows. Changes
          will be versioned and validated before being applied once this surface is live.
        </p>
      </div>

      <ReadOnlyBanner cli="the server's startup config and `bradian-admin`" />

      <section className="panel">
        <div className="panel-head">
          <h2>Feature flags</h2>
          <Pill tone="info">{flags.filter((f) => f.enabled).length} enabled</Pill>
        </div>
        <table className="table">
          <thead>
            <tr>
              <th>Flag</th>
              <th>Description</th>
              <th />
            </tr>
          </thead>
          <tbody>
            {flags.map((flag) => (
              <tr key={flag.key}>
                <td className="mono">{flag.key}</td>
                <td style={{ color: 'var(--text-secondary)' }}>{flag.description}</td>
                <td style={{ textAlign: 'right' }}>
                  <label
                    style={{
                      display: 'inline-flex',
                      gap: 'var(--sp-2)',
                      alignItems: 'center',
                      fontSize: 'var(--fs-12)',
                    }}
                  >
                    <input
                      type="checkbox"
                      checked={flag.enabled}
                      disabled
                      readOnly
                    />
                    {flag.enabled ? 'enabled' : 'disabled'}
                  </label>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </section>

      <section className="panel">
        <div className="panel-head">
          <h2>Quotas</h2>
        </div>
        <table className="table">
          <thead>
            <tr>
              <th>Key</th>
              <th>Description</th>
              <th className="num">Value</th>
              <th>Unit</th>
            </tr>
          </thead>
          <tbody>
            {quotas.map((q) => (
              <tr key={q.key}>
                <td className="mono">{q.key}</td>
                <td>{q.label}</td>
                <td className="num">
                  <input
                    className="input mono"
                    style={{ width: 120, textAlign: 'right' }}
                    type="number"
                    value={q.value}
                    disabled
                    readOnly
                  />
                </td>
                <td className="mono">{q.unit}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </section>
    </div>
  );
}
