// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

// Pure Keep Awake formatting, kept apart from the IPC client so the status
// popover can show a countdown without importing the client's command calls
// (tests/acl_contract.rs grants the popover only the commands its imports reach).

/** Remaining time as "2h", "1h 30m", "30m" or "45s"; "—" when unknown. */
export function formatRemainingSecs(secs: number | null): string {
  if (secs === null || !Number.isFinite(secs) || secs < 0) return "—";
  const total = Math.floor(secs);
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = total % 60;
  if (hours > 0) {
    return minutes > 0 ? `${hours}h ${minutes}m` : `${hours}h`;
  }
  if (minutes > 0) return `${minutes}m`;
  return `${seconds}s`;
}
