import { render, screen } from '@testing-library/react';
import { describe, it, expect } from 'vitest';
import { SettingsPage } from './Settings';

describe('SettingsPage', () => {
  it('renders the preview banner and keeps every input disabled', () => {
    render(<SettingsPage />);
    // The banner (ADR 0363) lives on every honest preview
    // surface and shouts the "preview" pill.
    expect(screen.getByText('preview')).toBeInTheDocument();
    // No active submit / discard controls — the page used
    // to show "Validate & apply" and "Discard" buttons that
    // were permanently disabled; both are now removed.
    expect(screen.queryByRole('button', { name: /validate/i })).toBeNull();
    expect(screen.queryByRole('button', { name: /discard/i })).toBeNull();
    // Every checkbox and number input must be disabled —
    // the previous state-driven mutation path is gone.
    screen
      .getAllByRole<HTMLInputElement>('checkbox')
      .forEach((cb) => expect(cb.disabled).toBe(true));
    screen
      .getAllByRole<HTMLInputElement>('spinbutton')
      .forEach((input) => expect(input.disabled).toBe(true));
  });

  it('points operators at the working configuration path', () => {
    render(<SettingsPage />);
    // The banner's `cli` prop must surface the startup-config / bradian-admin hint
    // so operators don't have to read source to find out where to configure.
    expect(
      screen.getByText(/Use .* in the meantime\./i),
    ).toBeInTheDocument();
  });
});
