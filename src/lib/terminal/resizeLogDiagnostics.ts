// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Where the owner reads the terminal resize log without a new IPC command:
 * the clipboard (the palette action "Mark terminal flicker") and the durable
 * app log, through the frontend forwarder that already exists.
 */
import { copyText } from "../desktop/clipboard";
import { isTauri } from "../platform";
import { createLogForwarder, type LogForwarderDeps } from "../diagnostics/forward";
import { forwardFrontendLogs } from "../diagnostics/logFiles";
import { attachResizeLogSink, terminalResizeLog, type ResizeLog } from "./resizeLog";

/** The source the forwarded lines carry: the log's target is `frontend:term-resize`. */
export const RESIZE_LOG_SOURCE = "term-resize";

/**
 * Stamps a flicker marker and copies the last minute of the log. Resolves to
 * whether the report reached the clipboard; the report is returned either way
 * so a caller can show it when the clipboard refused.
 */
export async function markTerminalFlicker(
  deps: { log?: ResizeLog; copy?: (text: string) => Promise<boolean> } = {},
): Promise<{ copied: boolean; report: string }> {
  const report = (deps.log ?? terminalResizeLog).markFlicker();
  const copied = await (deps.copy ?? copyText)(report);
  return { copied, report };
}

/**
 * Sends a one-line summary of each resize, renderer change and context loss
 * to the app log at info level. Inert outside the Tauri runtime. Returns the
 * uninstaller.
 */
export function installResizeLogForwarding(
  deps: { enabled?: boolean; send?: LogForwarderDeps["send"]; now?: () => number } = {},
): () => void {
  if (!(deps.enabled ?? isTauri())) return () => {};
  const now = deps.now ?? (() => Date.now());
  const forwarder = createLogForwarder({ send: deps.send ?? forwardFrontendLogs });
  attachResizeLogSink((line) => forwarder.enqueue({ level: "info", source: RESIZE_LOG_SOURCE, message: line, at_ms: now() }));
  return () => {
    attachResizeLogSink(undefined);
    forwarder.stop();
  };
}
