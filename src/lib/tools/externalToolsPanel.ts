// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { ToolsStatus } from "./externalTools";

export interface ExternalToolsPanelState {
  status: ToolsStatus | null;
  loadError: string | null;
  actionError: string | null;
  loading: boolean;
}

/**
 * Initial empty state before the first status probe completes.
 */
export function initialExternalToolsPanelState(): ExternalToolsPanelState {
  return {
    status: null,
    loadError: null,
    actionError: null,
    loading: false,
  };
}

/**
 * Applies a successful status probe result.
 *
 * Clears both `loadError` and any stale `actionError` because the fresh
 * snapshot reflects the current on-disk tool state.
 */
export function applyRefreshSuccess(
  state: ExternalToolsPanelState,
  status: ToolsStatus,
): ExternalToolsPanelState {
  return {
    ...state,
    status,
    loadError: null,
    actionError: null,
  };
}

/**
 * Applies a failed status probe.
 *
 * When no tool status has been loaded yet, records a blocking `loadError` so
 * the panel offers an in-place recovery button. Once tools are already
 * displayed, preserves `status` and surfaces the error as a non-blocking
 * `actionError` so rows stay visible and interactive.
 */
export function applyRefreshFailure(
  state: ExternalToolsPanelState,
  message: string,
): ExternalToolsPanelState {
  if (state.status === null) {
    return {
      ...state,
      loadError: message,
    };
  }
  return {
    ...state,
    actionError: message,
  };
}

/**
 * Applies a row-action failure (enable/disable or uninstall).
 *
 * Writes to `actionError` rather than `loadError` so existing tool rows stay
 * visible instead of being replaced by a full-panel error state.
 */
export function applyActionFailure(
  state: ExternalToolsPanelState,
  message: string,
): ExternalToolsPanelState {
  return {
    ...state,
    actionError: message,
  };
}

/**
 * Runs a single guarded external-tools status probe.
 *
 * Ignores overlapping calls while a probe is already in flight so rapid clicks
 * on the recovery button cannot queue duplicate status probes.
 */
export async function runExternalToolsRefresh(
  getState: () => ExternalToolsPanelState,
  setState: (next: ExternalToolsPanelState) => void,
  probe: () => Promise<ToolsStatus>,
  formatErr: (error: unknown) => string,
): Promise<boolean> {
  if (getState().loading) return false;
  setState({ ...getState(), loading: true });
  try {
    const next = await probe();
    setState(applyRefreshSuccess(getState(), next));
    return true;
  } catch (error) {
    setState(applyRefreshFailure(getState(), formatErr(error)));
    return false;
  } finally {
    setState({ ...getState(), loading: false });
  }
}
