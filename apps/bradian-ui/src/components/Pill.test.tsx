import { render, screen } from '@testing-library/react';
import { describe, it, expect } from 'vitest';
import { Pill } from './Pill';

describe('Pill', () => {
  it('renders the default (neutral) tone when none is supplied', () => {
    render(<Pill>Idle</Pill>);
    const el = screen.getByText('Idle');
    expect(el).toBeInTheDocument();
    expect(el.className).toBe('pill neutral');
  });

  it('applies the explicit tone class when supplied', () => {
    render(<Pill tone="err">Failed</Pill>);
    expect(screen.getByText('Failed').className).toBe('pill err');
  });
});
