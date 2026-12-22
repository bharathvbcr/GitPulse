// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** Which engine this window's terminals run on, and why any that should run on Rust do not. */
import { readonly, writable } from "svelte/store";
import { redactDiagnosticText } from "../diagnostics/diagnostics";

export type TerminalEngine = "rust" | "xterm";
export interface TerminalEngineStatus {
  /** Open terminals on each engine. */
  rust: number;
  xterm: number;
  /** Why the Rust engine was given up last, or could not be used at all. */
  fallback: string | null;
}

const status = writable<TerminalEngineStatus>({ rust: 0, xterm: 0, fallback: null });
export const terminalEngineStatus = readonly(status);

/** Counts an open terminal until the returned function is called. */
export function countTerminal(engine: TerminalEngine): () => void {
  let counted = true;
  status.update((now) => ({ ...now, [engine]: now[engine] + 1 }));
  return () => {
    if (!counted) return;
    counted = false;
    status.update((now) => ({ ...now, [engine]: now[engine] - 1 }));
  };
}

export function noteEngineFallback(reason: string) {
  status.update((now) => ({ ...now, fallback: reason }));
}

/** The status in a sentence, for Settings. Null while no terminal is open and nothing went wrong. */
export function describeTerminalEngines({ rust, xterm, fallback }: TerminalEngineStatus): string | null {
  const terminals = (count: number) => `${count} ${count === 1 ? "terminal" : "terminals"}`;
  const open = [rust && `${terminals(rust)} on the Rust engine`, xterm && `${terminals(xterm)} on the standard engine`].filter(Boolean);
  const parts = [open.length ? `Open now: ${open.join(", ")}.` : "", fallback ? `The Rust engine was not used: ${fallback}.` : ""].filter(Boolean);
  return parts.length ? parts.join(" ") : null;
}

/** Adds the status to a diagnostics report: counts and a reason, never what a terminal shows. */
export function withTerminalEngineSection(report: string, status: TerminalEngineStatus): string {
  return `${report}\n\nTerminal engine\n  ${redactDiagnosticText(describeTerminalEngines(status) ?? "No terminal is open.")}`;
}
