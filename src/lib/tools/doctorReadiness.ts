/**
 * Unified setup doctor client and reactive readiness store.
 *
 * Calls `cmd_doctor_report` (shared with `waylode doctor [--fix] [--json]`),
 * formats redacted reports safe for issue filing, and refreshes readiness when
 * the window regains focus after external terminal auth (`gh auth login`, etc.).
 */
import { writable, get } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { invalidateGitHubContext } from "../ipc/githubContext";
import { redactDiagnosticText } from "../diagnostics/diagnostics";
import { scrubHomeDir } from "../diagnostics/logReport";
import { describeError } from "../ui/copy/describeFailure";

export type ReadinessCategory = "core" | "tools" | "agents" | "fixes";

export interface BinaryCheck {
  id: string;
  installed: boolean;
  path: string | null;
  version: string | null;
  mtime_epoch_secs: number | null;
  reason: string | null;
}

export interface CredentialCheck {
  id: string;
  label: string;
  category: "core" | "agent" | string;
  status: "ready" | "warning" | "missing" | string;
  detail: string;
  fix_command: string | null;
}

export interface AgentCliCheck {
  host: string;
  label: string;
  program: string;
  installed: boolean;
  path: string | null;
  config_present: boolean;
  config_path: string | null;
  status: "ready" | "warning" | "missing" | string;
  detail: string;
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
  status: "ok" | "missing_env" | "fixed" | "malformed" | string;
  detail: string;
}

export interface SandboxSupport {
  backend: string;
  available: boolean;
  reason: string | null;
}

export interface DoctorReport {
  ok: boolean;
  fix_requested: boolean;
  binaries: BinaryCheck[];
  core_tools: BinaryCheck[];
  credentials: CredentialCheck[];
  agent_clis: AgentCliCheck[];
  stale_processes: StaleProcessCheck[];
  mcp_duplicates: McpDuplicateCheck[];
  sandbox: SandboxSupport;
  fixes_applied: string[];
  warnings: string[];
}

export interface DoctorReadinessState {
  report: DoctorReport | null;
  loading: boolean;
  fixing: boolean;
  error: string | null;
  lastCheckedAt: number | null;
}

export interface CategorySummary {
  id: ReadinessCategory;
  passed: number;
  total: number;
  issues: number;
}

export interface ReadinessSummary {
  passed: number;
  total: number;
  issues: number;
  safeFixCount: number;
  categories: Record<ReadinessCategory, CategorySummary>;
}

const initialState: DoctorReadinessState = {
  report: null,
  loading: false,
  fixing: false,
  error: null,
  lastCheckedAt: null,
};

const state = writable<DoctorReadinessState>(initialState);

export const doctorReadinessStore = {
  subscribe: state.subscribe,
};

/** Invokes the shared Rust setup doctor service via Tauri IPC. */
export async function fetchDoctorReport(fix = false): Promise<DoctorReport> {
  return invoke<DoctorReport>("cmd_doctor_report", { fix });
}

let inFlightRefresh: Promise<DoctorReport | null> | null = null;

/** Runs a non-mutating doctor probe (or applies safe fixes when `fix` is true). */
export async function refreshDoctorReport(options: { fix?: boolean } = {}): Promise<DoctorReport | null> {
  const fix = options.fix === true;
  if (!fix && inFlightRefresh) return inFlightRefresh;

  state.update((s) => ({
    ...s,
    loading: !fix,
    fixing: fix,
    error: null,
  }));

  const run = (async (): Promise<DoctorReport | null> => {
    try {
      const report = await fetchDoctorReport(fix);
      state.set({
        report,
        loading: false,
        fixing: false,
        error: null,
        lastCheckedAt: Date.now(),
      });
      return report;
    } catch (e) {
      const message = describeError(e, "setup");
      state.update((s) => ({
        ...s,
        loading: false,
        fixing: false,
        error: message,
      }));
      return null;
    } finally {
      if (!fix) inFlightRefresh = null;
    }
  })();

  if (!fix) inFlightRefresh = run;
  return run;
}

/** Test seam: resets the reactive doctor readiness store. */
export function resetDoctorReadinessStore(): void {
  inFlightRefresh = null;
  state.set(initialState);
}

/**
 * Computes per-category readiness counts for the Environment Readiness UI:
 *  - `core`: git, gh, and core credential checks
 *  - `tools`: optional native binaries (`devmap`, `manvi`, `dcstore`, `dcverify`, `dcgrep`, etc.)
 *  - `agents`: detected host agent CLIs & MCP configuration
 *  - `fixes`: stale processes and duplicate MCP entries that `doctor --fix` can repair
 */
export function computeReadinessSummary(report: DoctorReport): ReadinessSummary {
  const coreCredentials = report.credentials.filter((c) => c.category === "core");
  const coreTotal = report.core_tools.length + coreCredentials.length;
  const corePassed =
    report.core_tools.filter((b) => b.installed).length +
    coreCredentials.filter((c) => c.status === "ready").length;

  const optionalIds = new Set(["devmap", "manvi", "dcstore", "dcverify", "dcgrep"]);
  const optionalTools = report.binaries.filter((b) => optionalIds.has(b.id));
  const toolsTotal = optionalTools.length;
  const toolsPassed = optionalTools.filter((b) => b.installed).length;

  const agentsTotal = report.agent_clis.length;
  const agentsPassed = report.agent_clis.filter((a) => a.status === "ready").length;

  const unfixedStale = report.stale_processes.filter((p) => !p.killed).length;
  const unfixedMcp = report.mcp_duplicates.filter((d) => d.status === "missing_env").length;
  const safeFixCount = unfixedStale + unfixedMcp;
  const fixesTotal = Math.max(1, report.stale_processes.length + report.mcp_duplicates.length);
  const fixesPassed = Math.max(0, fixesTotal - safeFixCount);

  const categories: Record<ReadinessCategory, CategorySummary> = {
    core: {
      id: "core",
      passed: corePassed,
      total: coreTotal,
      issues: Math.max(0, coreTotal - corePassed),
    },
    tools: {
      id: "tools",
      passed: toolsPassed,
      total: toolsTotal,
      issues: Math.max(0, toolsTotal - toolsPassed),
    },
    agents: {
      id: "agents",
      passed: agentsPassed,
      total: agentsTotal,
      issues: Math.max(0, agentsTotal - agentsPassed),
    },
    fixes: {
      id: "fixes",
      passed: fixesPassed,
      total: fixesTotal,
      issues: safeFixCount,
    },
  };

  const total = coreTotal + toolsTotal + agentsTotal;
  const passed = corePassed + toolsPassed + agentsPassed;
  const issues = Math.max(0, total - passed) + safeFixCount;

  return { passed, total, issues, safeFixCount, categories };
}

/** Scrubs home directory prefixes and secret tokens from diagnostic text. */
export function redactReadinessText(text: string, homeDir = ""): string {
  let out = scrubHomeDir(text, homeDir);
  // Fallback scrubbing for standard home directory paths even when homeDir is unknown.
  out = out.replace(/(?:\/Users\/|\/home\/)[^/\s:'"`]+/g, "~");
  out = out.replace(/[A-Za-z]:\\Users\\[^\\\s:'"`]+/g, "~");
  return redactDiagnosticText(out);
}

/** Formats a doctor report as plain text with home directories and tokens redacted. */
export function formatRedactedDoctorReport(report: DoctorReport, homeDir = ""): string {
  const summary = computeReadinessSummary(report);
  const lines: string[] = [
    `Waylode Environment Readiness (${summary.passed}/${summary.total} checks ready)`,
    `Overall: ${report.ok ? "ok" : "needs attention"}`,
    "",
    "Core Git & GitHub:",
  ];

  for (const tool of report.core_tools) {
    const status = tool.installed ? "READY" : "MISSING";
    const meta = [tool.version, tool.path, tool.reason].filter(Boolean).join(" — ");
    lines.push(`  [${status}] ${tool.id}${meta ? ` (${meta})` : ""}`);
  }
  for (const cred of report.credentials) {
    lines.push(`  [${cred.status.toUpperCase()}] ${cred.label}: ${cred.detail}`);
  }

  lines.push("", "Optional Analysis & Companion Tools:");
  for (const bin of report.binaries) {
    const status = bin.installed ? "READY" : "MISSING";
    const meta = [bin.version, bin.path, bin.reason].filter(Boolean).join(" — ");
    lines.push(`  [${status}] ${bin.id}${meta ? ` (${meta})` : ""}`);
  }

  lines.push("", "Agent CLIs & MCP:");
  for (const agent of report.agent_clis) {
    const meta = [agent.path, agent.detail].filter(Boolean).join(" — ");
    lines.push(`  [${agent.status.toUpperCase()}] ${agent.label} (${agent.program}): ${meta}`);
  }

  lines.push("", "Safe Fixes & Health:");
  lines.push(`  Stale processes: ${report.stale_processes.length}`);
  for (const proc of report.stale_processes) {
    lines.push(`    - pid ${proc.pid} (${proc.binary_id}) ${proc.killed ? "[restarted]" : "[stale]"}`);
  }
  lines.push(`  Duplicate MCP entries: ${report.mcp_duplicates.length}`);
  for (const dup of report.mcp_duplicates) {
    lines.push(`    - ${dup.host}: ${dup.status} (${dup.config_path}) — ${dup.detail}`);
  }
  lines.push(
    `  Sandbox: ${report.sandbox.backend} (${report.sandbox.available ? "available" : (report.sandbox.reason ?? "unavailable")})`,
  );

  if (report.fixes_applied.length > 0) {
    lines.push("", "Fixes Applied:");
    for (const fix of report.fixes_applied) {
      lines.push(`  - ${fix}`);
    }
  }
  if (report.warnings.length > 0) {
    lines.push("", "Warnings:");
    for (const warning of report.warnings) {
      lines.push(`  - ${warning}`);
    }
  }

  return redactReadinessText(lines.join("\n"), homeDir);
}

/**
 * Watches window focus while the readiness UI is open so external terminal
 * authentication (`gh auth login`, `git config`, agent CLI login) automatically
 * updates readiness on return. Mirrors `src/lib/ipc/githubContext.ts`.
 */
export function watchWindowFocusForReadiness(
  onRefresh: () => void = () => {
    const current = get(state);
    if (!current.loading && !current.fixing) {
      void refreshDoctorReport();
    }
  },
  target: Pick<EventTarget, "addEventListener" | "removeEventListener"> | null =
    typeof window !== "undefined" ? window : null,
): () => void {
  if (!target) return () => {};
  const handleFocus = () => {
    invalidateGitHubContext();
    onRefresh();
  };
  target.addEventListener("focus", handleFocus);
  return () => target.removeEventListener("focus", handleFocus);
}
