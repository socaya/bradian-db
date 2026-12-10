// ADR 0393 — TypeScript mirror of the `WireValue` /
// `WireType` / `WireExecuteResponse` JSON shapes
// returned by the HTTP SQL bridge at
// `POST /api/wire/v1/execute`. Keep aligned by hand
// with `crates/bradian-serving/src/wire.rs` and
// `crates/bradian-serving/src/routes.rs::WireExecuteResponse`.

export type WireType =
  | 'unknown'
  | 'bool'
  | 'int32'
  | 'int64'
  | 'decimal'
  | 'string'
  | 'timestamp_tz'
  | 'uuid'
  | 'json';

// WireValue is a tagged union. `type` selects the
// variant; the payload fields depend on the variant.
export type WireValue =
  | { type: 'null' }
  | { type: 'bool'; value: boolean }
  | { type: 'int32'; value: number }
  | { type: 'int64'; value: number }
  | { type: 'decimal'; value: string }
  | { type: 'string'; value: string }
  | { type: 'timestamp_tz'; micros: number }
  | { type: 'uuid'; value: string }
  | { type: 'json'; value: string };

export interface WireRowSet {
  type: 'row_set';
  columns: string[];
  column_types: WireType[];
  rows: WireValue[][];
  rows_returned: number;
  bytes_emitted: number;
  duration_ms: number;
  duration_us: number;
  /// ADR 0398 — microseconds inside the engine.
  /// `duration_us - phase_engine_us` is the
  /// serialize + handler overhead.
  phase_engine_us: number;
  deadline_ms?: number;
  cancel_cause?: string;
}

export interface WireCommand {
  type: 'command';
  affected: number;
  duration_ms: number;
  duration_us: number;
  phase_engine_us: number;
  deadline_ms?: number;
}

export interface WireErrorMsg {
  type: 'error_msg';
  code: number;
  message: string;
  duration_ms: number;
  duration_us: number;
  phase_engine_us: number;
  deadline_ms?: number;
  cancel_cause?: string;
}

export type WireExecuteResponse = WireRowSet | WireCommand | WireErrorMsg;

export interface WireExecuteRequest {
  sql: string;
  deadline_ms?: number;
}

// ADR 0395 — NDJSON streaming frame types.
// `header` always first (unless `error` lands pre-
// scan), `row` repeats, `end` closes. `command`
// frames stand alone (no header/row). `error` can
// appear in place of any later frame.

export interface WireStreamHeader {
  type: 'header';
  columns: string[];
  column_types: WireType[];
  deadline_ms?: number;
}

export interface WireStreamRow {
  type: 'row';
  row: WireValue[];
}

export interface WireStreamEnd {
  type: 'end';
  rows_returned: number;
  bytes_emitted: number;
  duration_ms: number;
  duration_us: number;
  phase_engine_us: number;
  cancel_cause?: string;
}

export interface WireStreamCommand {
  type: 'command';
  affected: number;
  duration_ms: number;
  duration_us: number;
  phase_engine_us: number;
  deadline_ms?: number;
}

export interface WireStreamError {
  type: 'error';
  code: number;
  message: string;
  duration_ms: number;
  duration_us: number;
  phase_engine_us: number;
  deadline_ms?: number;
  cancel_cause?: string;
}

export type WireStreamFrame =
  | WireStreamHeader
  | WireStreamRow
  | WireStreamEnd
  | WireStreamCommand
  | WireStreamError;

/// Render a `WireValue` back to a UI-displayable string.
/// Null → "NULL", decimal/int → the literal, timestamp
/// → ISO-ish local time, bool → "true"/"false".
export function renderCell(v: WireValue): string {
  switch (v.type) {
    case 'null':         return 'NULL';
    case 'bool':         return v.value ? 'true' : 'false';
    case 'int32':
    case 'int64':        return String(v.value);
    case 'decimal':
    case 'string':
    case 'uuid':
    case 'json':         return v.value;
    case 'timestamp_tz': return new Date(v.micros / 1000).toISOString();
  }
}
