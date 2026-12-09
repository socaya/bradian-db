// ADR 0393 — Studio-side TypeScript wire client.
//
// Thin wrapper over the HTTP SQL bridge at
// `POST /api/wire/v1/execute`. Exposes the wire-
// protocol semantics (typed rows, deadline, ADR 0384
// per-type cell counts, audit-rich errors) to React
// hooks without the raw TCP binary codec of the
// native `WireClient` — browsers can't speak TCP.
//
// Cancellation: an in-flight call is cancelled by
// aborting the AbortController passed via the
// optional second argument. The HTTP response is
// dropped but the server-side scan continues until
// its next row-metering checkpoint; a future ADR
// will add a server-side cancel endpoint so the
// scan stops immediately.

import type { WireExecuteResponse } from './types';

export class WireExecuteError extends Error {
  constructor(public status: number, public code: string, message: string) {
    super(message);
  }
}

export interface ExecuteOptions {
  deadlineMs?: number;
  signal?: AbortSignal;
}

export async function executeSql(
  sql: string, opts: ExecuteOptions = {},
): Promise<WireExecuteResponse> {
  const body = JSON.stringify({
    sql,
    deadline_ms: opts.deadlineMs,
  });
  const res = await fetch('/api/wire/v1/execute', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body,
    signal: opts.signal,
  });
  if (!res.ok) {
    let code = 'http_' + res.status;
    let message = res.statusText;
    try {
      const err = await res.json();
      code = err.code ?? code;
      message = err.message ?? message;
    } catch {
      // body not JSON; fall through
    }
    throw new WireExecuteError(res.status, code, message);
  }
  return (await res.json()) as WireExecuteResponse;
}

export const wire = {
  executeSql,
};
