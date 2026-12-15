import { writable, get } from "svelte/store";
import { invoke } from "../ipc/invoke";

export interface BinaryCheck {
  id: string;
  installed: boolean;
  path: string | null;
  version: string | null;
  mtime_epoch_secs: number | null;
  reason: string | null;
}

export interface StaleProcessCheck {
  pid: number;
  binary_id: string;
  binary_path: string;
  command: string;
  started_epoch_secs: number;
  binary_mtime_epoch_secs: number;
  killed: boolean;
  fix_detail: string | null;
}

export interface McpDuplicateCheck {
  host: string;
  config_path: string;
  status: string;
  detail: string;
}

export interface SandboxSupport {
  backend: string;
  available: boolean;
  detail: string;
}

export interface EnvironmentDoctorReport {
  ok: boolean;
  fix_requested: boolean;
  binaries: BinaryCheck[];
  agent_clis: BinaryCheck[];
  effective_path: string;
  agent_binary_paths: Record<string, string>;
  stale_processes: StaleProcessCheck[];
  mcp_duplicates: McpDuplicateCheck[];
  sandbox: SandboxSupport;
  fixes_applied: string[];
  warnings: string[];
}

export type DiagnosticsTab = "logs" | "environment";

export interface DoctorStoreState {
  report: EnvironmentDoctorReport | null;
  loading: boolean;
  error: string | null;
}

export const AGENT_CLI_LABELS: Record<string, string> = {
  claude: "Claude Code",
  manvi: "Manvi",
  codex: "Codex",
  grok: "Grok",
  agy: "Antigravity",
};

export function isAgentCliId(kind: string): boolean {
  return kind in AGENT_CLI_LABELS;
}

export function splitPathEntries(effectivePath: string): string[] {
  if (!effectivePath.trim()) return [];
  // Detect Windows semicolon separator when drive letters or semicolons are present.
  const sep = effectivePath.includes(";") ? ";" : ":";
  return effectivePath
    .split(sep)
    .map((entry) => entry.trim())
    .filter((entry) => entry.length > 0);
}

/**
 * Opens the Diagnostics modal directly to the Environment & Agents tab.
 */
export function openEnvironmentDiagnostics(): void {
  if (typeof window === "undefined") return;
  window.dispatchEvent(
    new CustomEvent("gitpulse:diagnostics", {
      detail: { tab: "environment" satisfies DiagnosticsTab },
    }),
  );
}

function createDoctorStore() {
  const store = writable<DoctorStoreState>({
    report: null,
    loading: false,
    error: null,
  });

  let inflight: Promise<EnvironmentDoctorReport | null> | null = null;

  async function load(refreshPath = false): Promise<EnvironmentDoctorReport | null> {
    if (!refreshPath && inflight) return inflight;
    store.update((s) => ({ ...s, loading: true, error: null }));
    const req = invoke<EnvironmentDoctorReport>("cmd_doctor_report", {
      refreshPath,
    })
      .then((report) => {
        store.set({ report, loading: false, error: null });
        return report;
      })
      .catch((err) => {
        const message = err instanceof Error ? err.message : String(err);
        store.update((s) => ({ ...s, loading: false, error: message }));
        return null;
      })
      .finally(() => {
        if (inflight === req) inflight = null;
      });
    inflight = req;
    return req;
  }

  async function ensureLoaded(): Promise<EnvironmentDoctorReport | null> {
    const current = get(store);
    if (current.report) return current.report;
    return load(false);
  }

  async function setAgentBinaryPath(
    agent: string,
    path: string | null,
  ): Promise<EnvironmentDoctorReport> {
    const report = await invoke<EnvironmentDoctorReport>("cmd_set_agent_binary_path", {
      agent,
      path: path && path.trim().length > 0 ? path.trim() : null,
    });
    store.set({ report, loading: false, error: null });
    return report;
  }

  function reset(): void {
    inflight = null;
    store.set({ report: null, loading: false, error: null });
  }

  return {
    subscribe: store.subscribe,
    load,
    ensureLoaded,
    setAgentBinaryPath,
    reset,
  };
}

export const doctorStore = createDoctorStore();

export function findAgentCheck(
  report: EnvironmentDoctorReport | null,
  agentId: string,
): BinaryCheck | null {
  if (!report) return null;
  return report.agent_clis.find((entry) => entry.id === agentId) ?? null;
}
