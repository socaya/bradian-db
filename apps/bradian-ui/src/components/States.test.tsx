import { render, screen } from '@testing-library/react';
import { describe, it, expect } from 'vitest';
import { StaticSnapshotBanner, ReadOnlyBanner } from './States';

describe('StaticSnapshotBanner', () => {
  it('renders the static pill and the as-of date', () => {
    render(<StaticSnapshotBanner asOf="2026-11-11" />);
    expect(screen.getByText('static')).toBeInTheDocument();
    // The date is wrapped in <strong>; the surrounding
    // sentence has the explanatory copy.
    expect(screen.getByText('2026-11-11')).toBeInTheDocument();
    expect(
      screen.getByText(/not refreshed live/i),
    ).toBeInTheDocument();
  });

  it('adds the source line when supplied, omits it otherwise', () => {
    const { rerender } = render(
      <StaticSnapshotBanner asOf="2026-11-15" source="scripts/bench.sh" />,
    );
    expect(screen.getByText(/Source: scripts\/bench\.sh/i)).toBeInTheDocument();

    rerender(<StaticSnapshotBanner asOf="2026-11-15" />);
    expect(screen.queryByText(/^Source:/i)).toBeNull();
  });
});

describe('ReadOnlyBanner', () => {
  it('renders the preview pill and the base copy', () => {
    render(<ReadOnlyBanner />);
    expect(screen.getByText('preview')).toBeInTheDocument();
    expect(
      screen.getByText(/Inputs are not persisted and buttons are disabled\./i),
    ).toBeInTheDocument();
  });

  it('adds the CLI hint when supplied, omits it otherwise', () => {
    const { rerender } = render(<ReadOnlyBanner cli="`bradian-admin`" />);
    expect(screen.getByText(/Use .* in the meantime\./i)).toBeInTheDocument();

    rerender(<ReadOnlyBanner />);
    expect(screen.queryByText(/in the meantime\./i)).toBeNull();
  });
});
