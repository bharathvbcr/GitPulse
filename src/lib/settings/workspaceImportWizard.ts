// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import type {
  BatchRepoImportItem,
  ImportedMcpEntry,
  ImportedSessionEntry,
  ImportedSettingEntry,
  McpConflictPolicy,
  McpImportItem,
  SavedSettingImport,
  SessionImportItem,
  SettingImportItem,
  WorkspaceImportApplyRequest,
} from "./platformOps";
import type { ImportRow } from "./workspaceImportRun";
import { interfaceStore, type InterfacePrefs } from "../stores/interfaceStore";
import { themeStore } from "../stores/themeStore";

export type WizardStep = 1 | 2 | 3 | 4;

export interface WizardStepMeta {
  step: WizardStep;
  label: string;
  heading: string;
}

export const WIZARD_STEPS: readonly WizardStepMeta[] = [
  { step: 1, label: "Sources", heading: "Step 1: Detect clients & sources" },
  { step: 2, label: "Repositories", heading: "Step 2: Select repositories & groups" },
  { step: 3, label: "Review & Opt-In", heading: "Step 3: Review MCP servers, settings & sessions" },
  { step: 4, label: "Receipt", heading: "Step 4: Import receipt" },
] as const;

/** Under the window title. Storing MCP definitions writes Waylode's own file. */
export const WIZARD_SUMMARY =
  "Finds repositories, workspace groups, MCP servers, portable settings and archived sessions in your other tools, and never changes their files. Nothing is added to Waylode until you import it.";

export interface ImportSourceOption {
  value: string;
  label: string;
}

/**
 * "All sources" leaves these out, and the host decides that
 * (`ImportSourceFilter::only_when_picked` in importers.rs).
 */
export const PICKED_SOURCES_NOTE =
  "GitHub Desktop, Sublime Merge, Tower, Fork, Conductor, T3 Code and Orca are read only when you pick them. The import from Tower, Fork, Conductor, T3 Code and Orca has not been tried on real files yet.";

export const IMPORT_SOURCE_OPTIONS: readonly ImportSourceOption[] = [
  { value: "", label: "All sources (5 tools)" },
  { value: "cursor", label: "Cursor" },
  { value: "vscode", label: "VS Code (.code-workspace)" },
  { value: "gitkraken", label: "GitKraken" },
  { value: "claude", label: "Claude Code" },
  { value: "codex", label: "Codex" },
  { value: "tower", label: "Tower" },
  { value: "fork", label: "Fork" },
  { value: "sublime_merge", label: "Sublime Merge" },
  { value: "github_desktop", label: "GitHub Desktop" },
  { value: "conductor", label: "Conductor" },
  { value: "t3_code", label: "T3 Code" },
  { value: "orca", label: "Orca" },
] as const;

/** Stored disabled until explicitly enabled per-server in Mavi's MCP drawer. */
export const MCP_STORED_NOTE =
  "Definitions are stored disabled in Waylode's own tools.json. Enable individual servers later in Mavi's MCP drawer when you want an agent to use them.";

/** Strict allowlist of portable non-security preference keys accepted on import. */
export const PORTABLE_SETTING_KEYS = [
  "theme",
  "terminalFontSize",
  "tabWidth",
  "diffWordWrap",
  "diffLayout",
  "sidebarSide",
  "fontMono",
] as const;

export type PortableSettingKey = (typeof PORTABLE_SETTING_KEYS)[number];

export function settingEntryKey(setting: ImportedSettingEntry): string {
  return `${setting.source}\u0000${setting.target_key}`;
}

export function sessionEntryKey(session: ImportedSessionEntry): string {
  return `${session.source}\u0000${session.id}`;
}

export function formatSettingValue(value: unknown): string {
  if (typeof value === "boolean") return value ? "On" : "Off";
  if (typeof value === "number") return String(value);
  if (typeof value === "string") return value || "Default";
  if (value === null || value === undefined) return "Default";
  return JSON.stringify(value);
}

/** Reads Waylode's current value for a portable setting key so Step 3 can show a diff. */
export function currentWaylodeSettingValue(key: string): unknown {
  if (key === "theme") {
    return get(themeStore);
  }
  const prefs = get(interfaceStore);
  switch (key) {
    case "terminalFontSize":
      return prefs.terminalFontSize;
    case "tabWidth":
      return prefs.tabWidth;
    case "diffWordWrap":
      return prefs.diffWordWrap;
    case "diffLayout":
      return prefs.diffLayout;
    case "sidebarSide":
      return prefs.sidebarSide;
    case "fontMono":
      return prefs.fontMono;
    default:
      return undefined;
  }
}

/**
 * Applies host-validated portable settings to Waylode's UI stores.
 * Strictly ignores any key outside `PORTABLE_SETTING_KEYS` so trust,
 * command gates, policy locks, protection modes and secrets are never touched.
 */
export function applyImportedPortableSettings(
  imported: readonly SavedSettingImport[],
): PortableSettingKey[] {
  const applied: PortableSettingKey[] = [];
  const patch: Partial<InterfacePrefs> = {};

  for (const item of imported) {
    switch (item.target_key) {
      case "theme":
        if (item.value === "dark" || item.value === "light") {
          themeStore.setTheme(item.value);
          applied.push("theme");
        }
        break;
      case "terminalFontSize":
        if (typeof item.value === "number" && Number.isFinite(item.value) && item.value >= 10 && item.value <= 24) {
          patch.terminalFontSize = Math.round(item.value);
          applied.push("terminalFontSize");
        }
        break;
      case "tabWidth":
        if (item.value === 2 || item.value === 4 || item.value === 8) {
          patch.tabWidth = item.value as InterfacePrefs["tabWidth"];
          applied.push("tabWidth");
        }
        break;
      case "diffWordWrap":
        if (typeof item.value === "boolean") {
          patch.diffWordWrap = item.value;
          applied.push("diffWordWrap");
        }
        break;
      case "diffLayout":
        if (item.value === "unified" || item.value === "split") {
          patch.diffLayout = item.value as InterfacePrefs["diffLayout"];
          applied.push("diffLayout");
        }
        break;
      case "sidebarSide":
        if (item.value === "left" || item.value === "right") {
          patch.sidebarSide = item.value as InterfacePrefs["sidebarSide"];
          applied.push("sidebarSide");
        }
        break;
      case "fontMono":
        if (typeof item.value === "string" && item.value.trim().length > 0 && item.value.length <= 120) {
          interfaceStore.setFontMono(item.value.trim());
          applied.push("fontMono");
        }
        break;
      default:
        break;
    }
  }

  if (Object.keys(patch).length > 0) {
    interfaceStore.applySettingsPatch(patch);
  }
  return applied;
}

/** What storing the chosen definitions did, for the receipt. */
export function mcpStoredSummary(
  stored: readonly { name: string }[],
): string {
  const what = stored.length === 1 ? "MCP server definition" : "MCP server definitions";
  return `Stored ${stored.length} ${what}: ${stored.map((entry) => entry.name).join(", ")}. ${MCP_STORED_NOTE}`;
}

export interface McpConflictOverride {
  policy: McpConflictPolicy;
  targetName: string;
}

export interface McpConflictInfo {
  conflictsWith: "existing" | "batch";
  effectiveName: string;
  policy: McpConflictPolicy;
}

export function mcpEntryKey(mcp: ImportedMcpEntry): string {
  return `${mcp.source}\u0000${mcp.name}\u0000${mcp.command}`;
}

export function suggestedMcpRename(mcp: ImportedMcpEntry): string {
  const cleanSource = mcp.source.replace(/[^a-z0-9_-]/gi, "-").toLowerCase();
  return `${mcp.name}-${cleanSource || "imported"}`;
}

export function detectMcpConflicts(
  mcps: readonly ImportedMcpEntry[],
  selectedKeys: ReadonlySet<string>,
  existingNames: readonly string[],
  overrides: Readonly<Record<string, McpConflictOverride>>,
): Map<string, McpConflictInfo> {
  const existingSet = new Set(existingNames.map((n) => n.trim().toLowerCase()).filter(Boolean));
  const seenBatch = new Set<string>();
  const conflicts = new Map<string, McpConflictInfo>();

  for (const mcp of mcps) {
    const key = mcpEntryKey(mcp);
    const override = overrides[key];
    const policy: McpConflictPolicy = override?.policy ?? "skip";
    const effectiveName =
      policy === "rename" && override?.targetName.trim()
        ? override.targetName.trim()
        : mcp.name.trim();
    const baseKey = mcp.name.trim().toLowerCase();
    const effKey = effectiveName.toLowerCase();

    if (existingSet.has(baseKey)) {
      conflicts.set(key, { conflictsWith: "existing", effectiveName, policy });
    } else if (selectedKeys.has(key) && seenBatch.has(baseKey)) {
      conflicts.set(key, { conflictsWith: "batch", effectiveName, policy });
    } else if (policy === "rename" && (existingSet.has(effKey) || (selectedKeys.has(key) && seenBatch.has(effKey)))) {
      conflicts.set(key, {
        conflictsWith: existingSet.has(effKey) ? "existing" : "batch",
        effectiveName,
        policy,
      });
    }

    if (selectedKeys.has(key)) {
      seenBatch.add(effKey);
    }
  }
  return conflicts;
}

export function buildWorkspaceImportApplyRequest(
  chosenRepos: readonly ImportRow[],
  chosenMcps: readonly ImportedMcpEntry[],
  overrides: Readonly<Record<string, McpConflictOverride>>,
  chosenSettings: readonly ImportedSettingEntry[] = [],
  chosenSessions: readonly ImportedSessionEntry[] = [],
): WorkspaceImportApplyRequest {
  const repositories: BatchRepoImportItem[] = chosenRepos.map((row) => ({
    path: row.path,
    name: row.name,
    group: row.groups[0]?.name ?? null,
    group_id: row.groups[0]?.id ?? null,
  }));

  const mcp_servers: McpImportItem[] = chosenMcps.map((mcp) => {
    const key = mcpEntryKey(mcp);
    const override = overrides[key];
    const policy: McpConflictPolicy = override?.policy ?? "skip";
    const target = policy === "rename" ? override?.targetName.trim() || null : null;
    return {
      name: mcp.name,
      target_name: target,
      command: mcp.command,
      args: mcp.args,
      source: mcp.source,
      on_conflict: policy,
      enabled: false,
    };
  });

  const settings: SettingImportItem[] = chosenSettings.map((setting) => ({
    source: setting.source,
    source_key: setting.source_key,
    target_key: setting.target_key,
    value: setting.value,
  }));

  const sessions: SessionImportItem[] = chosenSessions.map((session) => ({
    id: session.id,
    source: session.source,
    title: session.title,
    repo_path: session.repo_path,
    updated_at_ms: session.updated_at_ms,
    turn_count: session.turn_count,
    preview_excerpt: session.preview_excerpt,
    transcript_body: session.transcript_body,
  }));

  return {
    repositories,
    mcp_servers,
    ...(settings.length > 0 ? { settings } : {}),
    ...(sessions.length > 0 ? { sessions } : {}),
  };
}
