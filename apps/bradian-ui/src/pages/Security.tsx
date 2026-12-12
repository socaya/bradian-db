// Security & Audit — access grants, queries, exports, policy revisions.
//
// ADR 0387: the audit section is LIVE. It polls
// `/api/analytics/v1/audit/tail` every 5s and renders
// the most recent entries from the ADR 0345 → 0384
// JSONL (timestamp, principal, action, duration, rows,
// bytes, deadline, cancel cause). The Principals
// section remains pending — token registration still
// goes through `bradian-admin` — so that half keeps
// the ADR 0363 ReadOnlyBanner.

import { useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { Pill } from '@/components/Pill';
import { EmptyState, ReadOnlyBanner } from '@/components/States';
import { api } from '@/api/client';
import type { AuditEntry } from '@/api/types';

interface Principal {
  id: string;
  role: 'Administrator' | 'Analyst' | 'System';
  scope: string[];
}
const PRINCIPALS: Principal[] = [];

function toneForAction(action: string): 'ok' | 'warn' | 'err' | 'info' | 'neutral' {
  switch (action) {
    case 'execute_rows':
    case 'execute_command':   return 'ok';
    case 'authz_deny':
    case 'pressure_deny':     return 'warn';
    case 'execute_error':
    case 'session_cancel':    return 'err';
    case 'session_open':
    case 'session_close':     return 'info';
    default:                  return 'neutral';
  }
}

function formatTs(ms: number): string {
  // Local-timezone HH:mm:ss for the table; full date
  // lives in a tooltip via the title attribute.
  return new Date(ms).toLocaleTimeString();
}

function formatDuration(entry: AuditEntry): string {
  // Prefer microsecond precision when present (ADR
  // 0372); fall back to ms (ADR 0354); dash otherwise.
  if (entry.duration_us !== undefined) {
    if (entry.duration_us < 1000) return `${entry.duration_us} µs`;
    if (entry.duration_us < 1_000_000) return `${(entry.duration_us / 1000).toFixed(2)} ms`;
    return `${(entry.duration_us / 1_000_000).toFixed(2)} s`;
  }
  if (entry.duration_ms !== undefined) return `${entry.duration_ms} ms`;
  return '—';
}

function formatBytes(n?: number): string {
  if (n === undefined) return '';
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KiB`;
  return `${(n / (1024 * 1024)).toFixed(1)} MiB`;
}

export function SecurityPage() {
  // ADR 0396 — "Load older" uses before_ms to page
  // backwards. `olderPages` holds frozen pages the
  // user has walked back through; the live `tail`
  // query always renders the newest window.
  const [olderPages, setOlderPages] = useState<AuditEntry[][]>([]);
  // ADR 0401 — opaque base64url cursor (walks
  // collision-safe across entries sharing a
  // millisecond). Replaces the ADR 0396 ms-only
  // cursor.
  const [beforeCursor, setBeforeCursor] = useState<string | undefined>(undefined);

  const tail = useQuery({
    queryKey: ['audit-tail'],
    queryFn: () => api.auditTail(100),
    // Stop live-polling once the user starts paging
    // backwards — otherwise each refetch would
    // scroll the accumulated history back to the
    // tail.
    refetchInterval: olderPages.length === 0 ? 5_000 : false,
  });

  const entries: AuditEntry[] = tail.data?.entries ?? [];
  const parseErrors = tail.data?.parse_errors ?? 0;
  const liveOldestCursor = tail.data?.oldest_cursor;
  const effectiveCursor = beforeCursor ?? liveOldestCursor;
  const liveHasMore = tail.data?.has_more ?? false;

  const loadOlder = async () => {
    if (!effectiveCursor) return;
    const older = await api.auditTail(100, { before: effectiveCursor });
    setOlderPages((prev) => [...prev, older.entries]);
    if (older.has_more && older.oldest_cursor) {
      setBeforeCursor(older.oldest_cursor);
    } else {
      setBeforeCursor(undefined);
    }
  };

  const resetPagination = () => {
    setOlderPages([]);
    setBeforeCursor(undefined);
  };

  const canLoadOlder =
    olderPages.length === 0 ? liveHasMore : beforeCursor !== undefined && beforeCursor.length > 0;
  // Render newest-last: live tail, then each older
  // page in the order they were loaded (newest-older
  // first, oldest-older last). Reverse that for
  // "oldest at top" display.
  const allRows: AuditEntry[] = [
    ...olderPages.slice().reverse().flat(),
    ...entries,
  ];

  return (
    <div className="stack">
      <div>
        <h1>Security &amp; Audit</h1>
        <p className="page-sub">
          Principals, roles, OU scopes and the append-only audit log for queries, exports
          and administrative actions.
        </p>
      </div>

      <ReadOnlyBanner cli="`bradian-admin` for token registration; audit log below is live" />

      <section className="panel">
        <div className="panel-head">
          <h2>Principals</h2>
          <Pill tone="neutral">{PRINCIPALS.length}</Pill>
        </div>
        {PRINCIPALS.length === 0 ? (
          <div className="panel-body">
            <EmptyState
              title="No principals loaded"
              description="Register tokens through the admin CLI; the TokenStore hashes them with BLAKE3 before storage."
            />
          </div>
        ) : (
          <table className="table">
            <thead>
              <tr>
                <th>ID</th>
                <th>Role</th>
                <th>OU scope</th>
              </tr>
            </thead>
            <tbody>
              {PRINCIPALS.map((p) => (
                <tr key={p.id}>
                  <td>{p.id}</td>
                  <td>{p.role}</td>
                  <td className="mono">{p.scope.join(', ') || 'unrestricted'}</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </section>

      <section className="panel">
        <div className="panel-head">
          <h2>Audit log</h2>
          <div className="btn-row">
            <Pill tone="info">{allRows.length} entries</Pill>
            {parseErrors > 0 && (
              <Pill tone="warn">{parseErrors} unparseable</Pill>
            )}
            {olderPages.length > 0 && (
              <Pill tone="neutral">paged (live paused)</Pill>
            )}
            {tail.isLoading && <Pill tone="neutral">loading…</Pill>}
            {tail.error && <Pill tone="err">read failed</Pill>}
            {olderPages.length > 0 && (
              <button className="btn" onClick={resetPagination}>
                Back to live
              </button>
            )}
            {canLoadOlder && (
              <button className="btn" onClick={loadOlder}>
                Load older
              </button>
            )}
          </div>
        </div>
        {allRows.length === 0 ? (
          <div className="panel-body">
            <EmptyState
              title={tail.error ? 'Audit log unreachable' : 'No audit events recorded'}
              description={tail.error
                ? `${(tail.error as Error).message}`
                : "The AuditLog writes JSON Lines; attach a path to `ServerState` to tail it here."}
            />
          </div>
        ) : (
          <table className="table">
            <thead>
              <tr>
                <th>Time</th>
                <th>Principal</th>
                <th>Action</th>
                <th>Target</th>
                <th className="num">Duration</th>
                <th className="num">Rows</th>
                <th className="num">Bytes</th>
                <th>Notes</th>
              </tr>
            </thead>
            <tbody>
              {allRows.slice().reverse().map((e, i) => (
                <tr key={`${e.timestamp_ms}-${i}`}>
                  <td className="mono" title={new Date(e.timestamp_ms).toISOString()}>
                    {formatTs(e.timestamp_ms)}
                  </td>
                  <td>
                    {e.principal_id}
                    {/* ADR 0416 / 0417 — role hint from
                        Subject DN OU, when the trusted-
                        upstream header forwarded one. */}
                    {e.principal_ou && (
                      <span className="mono" style={{
                        marginLeft: 'var(--sp-2)',
                        color: 'var(--text-muted)',
                        fontSize: 'var(--fs-11)',
                      }}>OU={e.principal_ou}</span>
                    )}
                    {/* ADR 0416 / 0418 — SPIFFE workload
                        identity, trust-domain-filtered. */}
                    {e.principal_uri && (
                      <div className="mono" style={{
                        color: 'var(--text-muted)',
                        fontSize: 'var(--fs-11)',
                      }} title={e.principal_uri}>
                        {e.principal_uri.length > 44
                          ? `${e.principal_uri.slice(0, 44)}…`
                          : e.principal_uri}
                      </div>
                    )}
                  </td>
                  <td>
                    <Pill tone={toneForAction(e.action)}>{e.action}</Pill>
                  </td>
                  <td className="mono">{e.target}</td>
                  <td className="num mono">{formatDuration(e)}</td>
                  <td className="num mono">
                    {e.rows_returned ?? e.affected_rows ?? ''}
                  </td>
                  <td className="num mono">{formatBytes(e.bytes_emitted)}</td>
                  <td style={{ color: 'var(--text-secondary)', fontSize: 'var(--fs-12)' }}>
                    {e.cancel_cause && (
                      <Pill tone="warn">cause: {e.cancel_cause}</Pill>
                    )}
                    {e.deadline_ms !== undefined && (
                      <span className="mono"> deadline: {e.deadline_ms} ms</span>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </section>
    </div>
  );
}
