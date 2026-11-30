import { render, screen, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { OverviewPage } from './Overview';

// Minimal fetch stub. The page issues three GETs:
//   /api/analytics/v1/engine/health
//   /api/analytics/v1/jobs
//   /api/analytics/v1/data-products
// Shape each response just enough that the page doesn't
// throw; the assertion focuses on the page rendering its
// heading and the engine-status pill from the health probe.
const mockHealth = {
  status: 'ok',
  roots: 1,
  partitions: 2,
  catalog_revision: 'deadbeefcafe0001',
  storage: {
    page_cache: { capacity_pages: 100, resident_pages: 0 },
    segments: 0,
    total_segment_bytes: 0,
  },
};

describe('OverviewPage', () => {
  let queryClient: QueryClient;
  beforeEach(() => {
    queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    });
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: string | URL | Request) => {
        const url = String(input);
        if (url.endsWith('/engine/health')) {
          return new Response(JSON.stringify(mockHealth), {
            status: 200,
            headers: { 'content-type': 'application/json' },
          });
        }
        return new Response('[]', {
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

  it('renders the heading and the live engine-status pill', async () => {
    render(
      <QueryClientProvider client={queryClient}>
        <OverviewPage />
      </QueryClientProvider>,
    );
    // Heading is rendered unconditionally once the health
    // query resolves.
    await waitFor(() => {
      expect(screen.getByRole('heading', { name: /platform overview/i })).toBeInTheDocument();
    });
    // The health pill renders `status` from the response.
    expect(screen.getByText('ok')).toBeInTheDocument();
  });
});
