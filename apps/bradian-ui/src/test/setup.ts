// Vitest + Testing Library setup.
//
// Provides `expect(...).toBeInTheDocument()` and friends, plus
// a global `cleanup()` between tests so Testing Library tears
// down the jsdom tree each run (prevents cross-test leakage
// into `document.body`).
import '@testing-library/jest-dom/vitest';
import { afterEach } from 'vitest';
import { cleanup } from '@testing-library/react';

afterEach(() => {
  cleanup();
});
