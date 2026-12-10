// Query Workbench — query definition, EXPLAIN, actual profile, results.
//
// Two tabs:
//   * `dsl`: the original analytical Bradian DSL path
//     (POST /api/analytics/v1/query{,explain}).
//   * `sql`: ADR 0393 raw Bradian SQL via
//     POST /api/wire/v1/execute — typed rows,
//     client-side deadline, audit attribution.

import { useMutation } from '@tanstack/react-query';
import { useState } from 'react';
import { api, ApiError } from '@/api/client';
import { Pill } from '@/components/Pill';
import { FailedState } from '@/components/States';
import type { QueryRequest, QueryResponse, ExplainPlan, ValueJson } from '@/api/types';
import { cancelRequest, executeSql, streamSql, WireExecuteError } from '@/wire/client';
import { useRef } from 'react';
import type { WireStreamFrame, WireValue } from '@/wire/types';
import { renderCell as renderWireCell } from '@/wire/types';
import type { WireExecuteResponse, WireRowSet } from '@/wire/types';

const SAMPLE_DSL = `{
  "kind": "aggregate",
  "dataset": "dsAAAAAAAAA",
  "partition": "p1",
  "measures": [{ "op": "sum", "column": "value" }],
  "group_by": ["ou", "period"],
  "period": { "range": { "period_type": "MONTHLY", "start": "202601", "end": "202612" } },
  "filters": [],
  "order_by": []
}`;

const SAMPLE_SQL = `SELECT id, value FROM t.public.items ORDER BY id`;

type Mode = 'dsl' | 'sql';

export function QueryWorkbenchPage() {
  const [mode, setMode] = useState<Mode>('dsl');

  return (
    <div className="stack">
      <div>
        <h1>Query Workbench</h1>
        <p className="page-sub">
          Author a semantic query in the Bradian DSL, or run raw Bradian SQL through
          the HTTP wire bridge (ADR 0393). Policies are enforced server-side; typed rows
          round-trip with duration, bytes emitted, and (if attached) deadline attribution.
        </p>
        <div className="btn-row" style={{ marginTop: 'var(--sp-3)' }}>
          <button
            className={`btn ${mode === 'dsl' ? 'primary' : ''}`}
            onClick={() => setMode('dsl')}
          >
            Analytical DSL
          </button>
          <button
            className={`btn ${mode === 'sql' ? 'primary' : ''}`}
            onClick={() => setMode('sql')}
          >
            SQL
          </button>
        </div>
      </div>

      {mode === 'dsl' ? <DslPanel /> : <SqlPanel />}
    </div>
  );
}

// ---------- Analytical DSL (unchanged behaviour) ----------

function DslPanel() {
  const [source, setSource] = useState(SAMPLE_DSL);
  const [parseError, setParseError] = useState<string | null>(null);

  const run = useMutation({
    mutationFn: (q: QueryRequest) => api.runQuery(q),
  });
  const explain = useMutation({
    mutationFn: (q: QueryRequest) => api.explainQuery(q),
  });

  const parse = (): QueryRequest | null => {
    setParseError(null);
    try {
      return JSON.parse(source) as QueryRequest;
    } catch (e) {
      setParseError(String(e));
      return null;
    }
  };

  const onRun = () => {
    const q = parse();
    if (q) run.mutate(q);
  };
  const onExplain = () => {
    const q = parse();
    if (q) explain.mutate(q);
  };

  return (
    <>
      <section className="panel">
        <div className="panel-head">
          <h2>Query (DSL)</h2>
          <div className="btn-row">
            <button className="btn" onClick={onExplain} disabled={explain.isPending}>
              {explain.isPending ? 'Explaining…' : 'Explain'}
            </button>
            <button className="btn primary" onClick={onRun} disabled={run.isPending}>
              {run.isPending ? 'Running…' : 'Run'}
            </button>
          </div>
        </div>
        <div className="panel-body">
          <textarea
            className="textarea"
            rows={14}
            spellCheck={false}
            value={source}
            onChange={(e) => setSource(e.target.value)}
          />
          {parseError && (
            <div className="state-line err" style={{ marginTop: 'var(--sp-3)' }}>
              <Pill tone="err">parse error</Pill>
              <span className="mono">{parseError}</span>
            </div>
          )}
        </div>
      </section>

      {explain.data && <ExplainPane plan={explain.data} />}
      {explain.error && (
        <FailedState message={apiMessage(explain.error)} retry={onExplain} />
      )}

      {run.data && <ResultPane result={run.data} />}
      {run.error && <FailedState message={apiMessage(run.error)} retry={onRun} />}
    </>
  );
}

// ---------- SQL via ADR 0393 HTTP bridge ----------

function SqlPanel() {
  const [source, setSource] = useState(SAMPLE_SQL);
  const [deadlineText, setDeadlineText] = useState('');
  const [streamMode, setStreamMode] = useState(false);
  // Streaming state the UI reads while rows arrive.
  // `null` outside of a stream run.
  const [streamState, setStreamState] = useState<null | {
    header?: Extract<WireStreamFrame, { type: 'header' }>;
    rows: WireValue[][];
    end?: Extract<WireStreamFrame, { type: 'end' }>;
    command?: Extract<WireStreamFrame, { type: 'command' }>;
    error?: Extract<WireStreamFrame, { type: 'error' }>;
  }>(null);
  const inflightId = useRef<string | null>(null);

  const run = useMutation<WireExecuteResponse, Error, void>({
    mutationFn: async () => {
      const deadlineMs = deadlineText.trim() === ''
        ? undefined
        : Number(deadlineText.trim());
      if (deadlineMs !== undefined && (!Number.isFinite(deadlineMs) || deadlineMs <= 0)) {
        throw new Error('deadline_ms must be a positive integer');
      }
      const requestId = crypto.randomUUID();
      inflightId.current = requestId;
      try {
        return await executeSql(source, { deadlineMs, requestId });
      } finally {
        inflightId.current = null;
      }
    },
  });

  const runStream = useMutation<void, Error, void>({
    mutationFn: async () => {
      const deadlineMs = deadlineText.trim() === ''
        ? undefined
        : Number(deadlineText.trim());
      if (deadlineMs !== undefined && (!Number.isFinite(deadlineMs) || deadlineMs <= 0)) {
        throw new Error('deadline_ms must be a positive integer');
      }
      const requestId = crypto.randomUUID();
      inflightId.current = requestId;
      setStreamState({ rows: [] });
      try {
        for await (const frame of streamSql(source, { deadlineMs, requestId })) {
          setStreamState((prev) => {
            if (!prev) return prev;
            switch (frame.type) {
              case 'header':  return { ...prev, header: frame };
              case 'row':     return { ...prev, rows: [...prev.rows, frame.row] };
              case 'end':     return { ...prev, end: frame };
              case 'command': return { ...prev, command: frame };
              case 'error':   return { ...prev, error: frame };
            }
          });
        }
      } finally {
        inflightId.current = null;
      }
    },
  });

  const pending = run.isPending || runStream.isPending;

  const onRun = () => {
    if (streamMode) {
      runStream.mutate();
    } else {
      run.mutate();
    }
  };
  const onCancel = () => {
    const id = inflightId.current;
    if (id) void cancelRequest(id).catch(() => {});
  };

  return (
    <>
      <section className="panel">
        <div className="panel-head">
          <h2>SQL</h2>
          <div className="btn-row">
            <label style={{
              display: 'inline-flex', gap: 'var(--sp-2)',
              alignItems: 'center', fontSize: 'var(--fs-12)',
            }}>
              <input
                type="checkbox"
                checked={streamMode}
                onChange={(e) => setStreamMode(e.target.checked)}
                disabled={pending}
              />
              stream (NDJSON)
            </label>
            <input
              className="input mono"
              style={{ width: 160 }}
              placeholder="deadline_ms (optional)"
              value={deadlineText}
              onChange={(e) => setDeadlineText(e.target.value)}
            />
            {pending && (
              <button className="btn" onClick={onCancel}>
                Cancel
              </button>
            )}
            <button className="btn primary" onClick={onRun} disabled={pending}>
              {pending ? 'Running…' : 'Run'}
            </button>
          </div>
        </div>
        <div className="panel-body">
          <textarea
            className="textarea mono"
            rows={10}
            spellCheck={false}
            value={source}
            onChange={(e) => setSource(e.target.value)}
          />
        </div>
      </section>

      {!streamMode && run.data && <WireResultPane result={run.data} />}
      {!streamMode && run.error && (
        <FailedState
          message={wireMessage(run.error)}
          retry={onRun}
        />
      )}
      {streamMode && streamState && (
        <WireStreamPane
          state={streamState}
          pending={runStream.isPending}
        />
      )}
      {streamMode && runStream.error && (
        <FailedState
          message={wireMessage(runStream.error)}
          retry={onRun}
        />
      )}
    </>
  );
}

function WireStreamPane({ state, pending }: {
  state: {
    header?: Extract<WireStreamFrame, { type: 'header' }>;
    rows: WireValue[][];
    end?: Extract<WireStreamFrame, { type: 'end' }>;
    command?: Extract<WireStreamFrame, { type: 'command' }>;
    error?: Extract<WireStreamFrame, { type: 'error' }>;
  };
  pending: boolean;
}) {
  if (state.command) {
    return (
      <section className="panel">
        <div className="panel-head">
          <h2>Result</h2>
          <div className="btn-row">
            <Pill tone="ok">command</Pill>
            <span className="mono" style={{ fontSize: 'var(--fs-12)' }}>
              {state.command.affected} affected ·{' '}
              {formatDuration(state.command.duration_us)}
            </span>
          </div>
        </div>
      </section>
    );
  }
  if (state.error) {
    return (
      <section className="panel">
        <div className="panel-head">
          <h2>Error</h2>
          <div className="btn-row">
            <Pill tone={state.error.cancel_cause === 'deadline' ? 'warn' : 'err'}>
              {state.error.cancel_cause ?? `code ${state.error.code}`}
            </Pill>
            <span className="mono" style={{ fontSize: 'var(--fs-12)' }}>
              {formatDuration(state.error.duration_us)}
            </span>
          </div>
        </div>
        <div className="panel-body">
          <div className="mono" style={{ whiteSpace: 'pre-wrap' }}>
            {state.error.message}
          </div>
        </div>
      </section>
    );
  }
  const header = state.header;
  const end = state.end;
  return (
    <section className="panel">
      <div className="panel-head">
        <h2>Result</h2>
        <div className="btn-row">
          <Pill tone={pending ? 'info' : 'ok'}>
            {pending ? 'streaming' : 'rows'}
          </Pill>
          <span className="mono" style={{ fontSize: 'var(--fs-12)' }}>
            {state.rows.length} rows
            {end && <> · {formatBytes(end.bytes_emitted)} · {formatDuration(end.duration_us)}</>}
            {header?.deadline_ms !== undefined && <> · deadline {header.deadline_ms}ms</>}
          </span>
        </div>
      </div>
      <div className="scroll" style={{ borderRadius: 0, borderLeft: 0, borderRight: 0 }}>
        <table className="table">
          <thead>
            <tr>
              {(header?.columns ?? []).map((c, i) => (
                <th key={c}>
                  {c}
                  <span className="mono" style={{
                    color: 'var(--text-muted)',
                    fontSize: 'var(--fs-11)',
                    marginLeft: 'var(--sp-2)',
                  }}>
                    {header?.column_types[i] ?? ''}
                  </span>
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {state.rows.map((row, i) => (
              <tr key={i}>
                {row.map((cell, j) => (
                  <td key={j} className="mono">
                    {renderWireCell(cell)}
                  </td>
                ))}
              </tr>
            ))}
            {state.rows.length === 0 && !pending && (
              <tr className="row-empty">
                <td colSpan={header?.columns.length ?? 1}>no rows</td>
              </tr>
            )}
          </tbody>
        </table>
      </div>
    </section>
  );
}

function wireMessage(e: unknown): string {
  if (e instanceof WireExecuteError) return `${e.code}: ${e.message}`;
  if (e instanceof Error) return e.message;
  return String(e);
}

function formatDuration(us: number): string {
  if (us < 1000) return `${us} µs`;
  if (us < 1_000_000) return `${(us / 1000).toFixed(1)} ms`;
  return `${(us / 1_000_000).toFixed(2)} s`;
}

function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KiB`;
  return `${(n / (1024 * 1024)).toFixed(2)} MiB`;
}

function WireResultPane({ result }: { result: WireExecuteResponse }) {
  if (result.type === 'row_set') {
    return <WireRowSetPane rows={result} />;
  }
  if (result.type === 'command') {
    return (
      <section className="panel">
        <div className="panel-head">
          <h2>Result</h2>
          <div className="btn-row">
            <Pill tone="ok">command</Pill>
            <span className="mono" style={{ fontSize: 'var(--fs-12)' }}>
              {result.affected} affected · {formatDuration(result.duration_us)}
              {result.deadline_ms !== undefined && (
                <> · deadline {result.deadline_ms}ms</>
              )}
            </span>
          </div>
        </div>
      </section>
    );
  }
  // ErrorMsg
  return (
    <section className="panel">
      <div className="panel-head">
        <h2>Error</h2>
        <div className="btn-row">
          <Pill tone={result.cancel_cause === 'deadline' ? 'warn' : 'err'}>
            {result.cancel_cause ?? `code ${result.code}`}
          </Pill>
          <span className="mono" style={{ fontSize: 'var(--fs-12)' }}>
            {formatDuration(result.duration_us)}
            {result.deadline_ms !== undefined && (
              <> · deadline {result.deadline_ms}ms</>
            )}
          </span>
        </div>
      </div>
      <div className="panel-body">
        <div className="mono" style={{ whiteSpace: 'pre-wrap' }}>
          {result.message}
        </div>
      </div>
    </section>
  );
}

function WireRowSetPane({ rows: result }: { rows: WireRowSet }) {
  const overhead = Math.max(0, result.duration_us - result.phase_engine_us);
  const phaseTitle = `engine ${formatDuration(result.phase_engine_us)} + ` +
                     `handler/serialize ${formatDuration(overhead)}`;
  return (
    <section className="panel">
      <div className="panel-head">
        <h2>Result</h2>
        <div className="btn-row">
          <Pill tone="ok">rows</Pill>
          <span className="mono" style={{ fontSize: 'var(--fs-12)' }}>
            {result.rows_returned} rows · {formatBytes(result.bytes_emitted)} ·{' '}
            <span title={phaseTitle} style={{ textDecoration: 'underline dotted' }}>
              {formatDuration(result.duration_us)}
            </span>
            {result.deadline_ms !== undefined && (
              <> · deadline {result.deadline_ms}ms</>
            )}
          </span>
        </div>
      </div>
      <div className="scroll" style={{ borderRadius: 0, borderLeft: 0, borderRight: 0 }}>
        <table className="table">
          <thead>
            <tr>
              {result.columns.map((c, i) => (
                <th key={c}>
                  {c}
                  <span className="mono" style={{
                    color: 'var(--text-muted)',
                    fontSize: 'var(--fs-11)',
                    marginLeft: 'var(--sp-2)',
                  }}>
                    {result.column_types[i] ?? ''}
                  </span>
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {result.rows.map((row, i) => (
              <tr key={i}>
                {row.map((cell, j) => (
                  <td key={j} className="mono">
                    {renderWireCell(cell)}
                  </td>
                ))}
              </tr>
            ))}
            {result.rows.length === 0 && (
              <tr className="row-empty">
                <td colSpan={result.columns.length || 1}>no rows</td>
              </tr>
            )}
          </tbody>
        </table>
      </div>
    </section>
  );
}

// ---------- shared result rendering (DSL path) ----------

function apiMessage(e: unknown): string {
  if (e instanceof ApiError) return `${e.code}: ${e.message}`;
  if (e instanceof Error) return e.message;
  return String(e);
}

function ExplainPane({ plan }: { plan: ExplainPlan }) {
  return (
    <section className="panel">
      <div className="panel-head">
        <h2>Explain</h2>
        <span className="mono" style={{ fontSize: 'var(--fs-12)', color: 'var(--text-muted)' }}>
          metadata {plan.metadata_revision.slice(0, 12)}
        </span>
      </div>
      <div className="panel-body">
        <PlanNode node={plan.root} />
      </div>
    </section>
  );
}

function PlanNode({ node, depth = 0 }: { node: ExplainPlan['root']; depth?: number }) {
  return (
    <div style={{ marginLeft: depth * 16 }}>
      <div style={{ display: 'flex', gap: 'var(--sp-2)', alignItems: 'baseline' }}>
        <strong style={{ fontSize: 'var(--fs-13)' }}>{node.name}</strong>
        <span className="mono" style={{ color: 'var(--text-muted)', fontSize: 'var(--fs-12)' }}>
          {node.details}
        </span>
        {node.estimated_rows !== undefined && (
          <Pill tone="neutral">~{node.estimated_rows} rows</Pill>
        )}
      </div>
      {node.children.map((c, i) => (
        <PlanNode key={i} node={c} depth={depth + 1} />
      ))}
    </div>
  );
}

function ResultPane({ result }: { result: QueryResponse }) {
  return (
    <section className="panel">
      <div className="panel-head">
        <h2>Result</h2>
        <div className="btn-row">
          <Pill tone={result.provenance.is_exact ? 'ok' : 'warn'}>
            {result.provenance.is_exact ? 'exact' : 'approximate'}
          </Pill>
          <span className="mono" style={{ fontSize: 'var(--fs-12)' }}>
            {result.metrics.scanned_rows} scanned · {result.metrics.output_rows} returned
          </span>
        </div>
      </div>
      <div className="scroll" style={{ borderRadius: 0, borderLeft: 0, borderRight: 0 }}>
        <table className="table">
          <thead>
            <tr>
              {result.columns.map((c) => (
                <th key={c}>{c}</th>
              ))}
            </tr>
          </thead>
          <tbody>
            {result.rows.map((row, i) => (
              <tr key={i}>
                {row.map((cell, j) => (
                  <td key={j} className="mono">
                    {renderDslCell(cell)}
                  </td>
                ))}
              </tr>
            ))}
            {result.rows.length === 0 && (
              <tr className="row-empty">
                <td colSpan={result.columns.length}>no rows</td>
              </tr>
            )}
          </tbody>
        </table>
      </div>
      <div className="panel-footer">
        <span>
          data revision {result.provenance.data_revision} · watermark{' '}
          {result.provenance.watermark_ms > 0
            ? new Date(result.provenance.watermark_ms).toISOString()
            : '—'}
        </span>
      </div>
    </section>
  );
}

function renderDslCell(v: ValueJson): string {
  const key = Object.keys(v)[0];
  const val = (v as Record<string, unknown>)[key];
  if (val === null) return 'NULL';
  return String(val);
}
