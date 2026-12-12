import { render, screen, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { SecurityPage } from './Security';

const mockTail = {
  entries: [
    {
      timestamp_ms: 1735_000_000_000,
      principal_id: 'alice',
      action: 'execute_rows',
      target: 't.public.items',
      plan_fingerprint: 'f'.repeat(64),
      detail: 'rows=2',
      duration_us: 3210,
      rows_returned: 2,
      bytes_emitted: 128,
    },
    {
      timestamp_ms: 1735_000_001_000,
      principal_id: 'alice',
      action: 'session_cancel',
      target: 'session=7',
      cancel_cause: 'deadline',
      duration_us: 500,
    },
  ],
  parse_errors: 0,
};

describe('SecurityPage', () => {
  let queryClient: QueryClient;
  beforeEach(() => {
    queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    });
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: string | URL | Request) => {
        const url = String(input);
        if (url.includes('/api/analytics/v1/audit/tail')) {
          return new Response(JSON.stringify(mockTail), {
            status: 200,
            headers: { 'content-type': 'application/json' },
          });
        }
        return new Response('{}', {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      }),
    );
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    queryClient.clear();
  });

  it('renders the live audit tail table with action-tagged rows', async () => {
    render(
      <QueryClientProvider client={queryClient}>
        <SecurityPage />
      </QueryClientProvider>,
    );
    // Wait for the audit query to resolve.
    await waitFor(() =>
      expect(screen.getByText('execute_rows')).toBeInTheDocument(),
    );
    // Both actions from the mock show up.
    expect(screen.getByText('execute_rows')).toBeInTheDocument();
    expect(screen.getByText('session_cancel')).toBeInTheDocument();
    // Deadline-triggered cancel carries the cause pill.
    expect(screen.getByText(/cause: deadline/i)).toBeInTheDocument();
    // Row count from execute_rows surfaces in its cell.
    const rowCountCells = screen
      .getAllByText('2')
      .filter((el) => el.tagName === 'TD');
    expect(rowCountCells.length).toBeGreaterThanOrEqual(1);
    // Duration formatted as ms (3210 µs → 3.21 ms).
    expect(screen.getByText(/3\.21 ms/)).toBeInTheDocument();
  });

  it('renders OU and SPIFFE URI alongside principal when present (ADR 0419)', async () => {
    const richTail = {
      entries: [
        {
          timestamp_ms: 1735_000_000_000,
          principal_id: 'alice',
          action: 'execute_rows',
          target: 't.public.items',
          duration_us: 1234,
          principal_ou: 'analysts',
          principal_uri: 'spiffe://cluster.local/ns/db/sa/alice',
        },
      ],
      parse_errors: 0,
    };
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: string | URL | Request) => {
        const url = String(input);
        if (url.includes('/api/analytics/v1/audit/tail')) {
          return new Response(JSON.stringify(richTail), {
            status: 200,
            headers: { 'content-type': 'application/json' },
          });
        }
        return new Response('{}', {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      }),
    );
    render(
      <QueryClientProvider client={queryClient}>
        <SecurityPage />
      </QueryClientProvider>,
    );
    await waitFor(() =>
      expect(screen.getByText('execute_rows')).toBeInTheDocument(),
    );
    expect(screen.getByText(/OU=analysts/)).toBeInTheDocument();
    expect(
      screen.getByText('spiffe://cluster.local/ns/db/sa/alice'),
    ).toBeInTheDocument();
  });

  it('keeps the Principals half under the preview banner', async () => {
    render(
      <QueryClientProvider client={queryClient}>
        <SecurityPage />
      </QueryClientProvider>,
    );
    // The ReadOnlyBanner (ADR 0363) is rendered.
    expect(screen.getByText('preview')).toBeInTheDocument();
    // Principals section still reports empty.
    expect(screen.getByText(/No principals loaded/i)).toBeInTheDocument();
  });
});
