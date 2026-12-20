// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

export interface AsyncGuard {
  isLive(): boolean;
  cancel(): void;
}

export function createAsyncGuard(): AsyncGuard {
  let cancelled = false;
  return {
    isLive: () => !cancelled,
    cancel: () => {
      cancelled = true;
    },
  };
}

export function beginGeneration(): { next(): number; isCurrent(token: number): boolean } {
  let current = 0;
  return {
    next: () => ++current,
    isCurrent: (token: number) => token === current,
  };
}
