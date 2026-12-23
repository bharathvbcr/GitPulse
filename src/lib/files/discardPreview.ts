// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

export interface AgentEditInfo {
  title: string;
  working: boolean;
}

export interface BatchDiscardConfirmOptions {
  mode: "discard" | "clean";
  /** Active Mavi agent edits keyed by repo-relative path. */
  agentByPath?: ReadonlyMap<string, AgentEditInfo>;
  /** Maximum number of sample paths to display before summarizing overflow. */
  maxSamplePaths?: number;
}

export interface BatchDiscardConfirmDialog {
  title: string;
  message: string;
  confirmLabel: string;
  destructive: true;
}

/**
 * Formats a single confirmation dialog for batch discard or untracked-file
 * cleanup, showing the exact path count, a bounded sample of paths, and a
 * warning whenever an active Mavi agent is editing any listed path.
 */
export function formatBatchDiscardConfirm(
  paths: readonly string[],
  options: BatchDiscardConfirmOptions,
): BatchDiscardConfirmDialog {
  const count = paths.length;
  const noun = count === 1 ? "path" : "paths";
  const maxSamples = options.maxSamplePaths ?? 10;
  const sample = paths.slice(0, maxSamples);
  const remaining = count - sample.length;

  const lines: string[] = [];
  if (options.mode === "clean") {
    lines.push(
      `Remove ${count} untracked ${noun}? Ignored files are preserved. This cannot be undone.`,
    );
  } else {
    lines.push(
      `Discard all uncommitted changes across ${count} ${noun}? This cannot be undone.`,
    );
  }

  if (sample.length > 0) {
    lines.push("");
    for (const p of sample) {
      lines.push(`• ${p}`);
    }
    if (remaining > 0) {
      lines.push(`…and ${remaining} more`);
    }
  }

  if (options.agentByPath && options.agentByPath.size > 0) {
    const activeByThread = new Map<string, Set<string>>();
    for (const [editedPath, agent] of options.agentByPath.entries()) {
      if (!agent?.working) continue;
      const matched = paths.some((p) => {
        const normalized = p.replace(/\/+$/, "");
        return editedPath === normalized || editedPath.startsWith(`${normalized}/`);
      });
      if (matched) {
        const set = activeByThread.get(agent.title) ?? new Set<string>();
        set.add(editedPath);
        activeByThread.set(agent.title, set);
      }
    }
    if (activeByThread.size > 0) {
      const details = [...activeByThread.entries()]
        .map(
          ([title, edited]) =>
            `"${title}" (${edited.size} ${edited.size === 1 ? "file" : "files"})`,
        )
        .join(", ");
      lines.push("");
      lines.push(
        `Warning: active Mavi ${activeByThread.size === 1 ? "thread" : "threads"} ${details} ${activeByThread.size === 1 ? "is" : "are"} editing listed files right now and may write to them again.`,
      );
    }
  }

  const isClean = options.mode === "clean";
  return {
    title: isClean ? "Clean untracked files" : "Discard changes",
    message: lines.join("\n"),
    confirmLabel: isClean
      ? `Clean ${count} ${count === 1 ? "item" : "items"}`
      : `Discard ${count} ${count === 1 ? "file" : "files"}`,
    destructive: true,
  };
}
