// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { BACKGROUND_FEATURES, FEATURE_CATALOG, isPinned, sectionFeatureId } from "../src/lib/features/catalog";
import { MAVI_PREF_DEFAULTS } from "../src/lib/mavi/prefs.svelte";
import { DEFAULT_INTERFACE_PREFS } from "../src/lib/stores/interfaceStore";
import { SETTINGS_CATALOG } from "../src/lib/ui/settingsCatalog";
import { SETTINGS_SECTIONS } from "../src/lib/ui/settingsSections";

/**
 * A preference that is on by default and uses the network does so for a person
 * who never chose it, so PRIVACY.md has to say so and name the way to turn it
 * off. Every on-by-default switch is listed below, as one or the other. A new
 * one fails here until a person says which it is.
 *
 * What starts by itself with no such switch, as part of a view or in the
 * background, is in `BY_ITSELF`, by hand: nothing here finds a new one.
 *
 * Covered: the app's preferences, Mavi's, the background features, and the
 * `Default` blocks of tools.json. Not covered: a default that is not a plain
 * yes or no, settings kept in other files (Keep Awake, preflight, isolation),
 * and a listed switch that starts to use the network later.
 */
interface Networked {
  /** The row in PRIVACY.md's table. */
  row: string;
  /** Where to turn it off, as the app labels it. */
  off: string;
  /** Whether it can send something with nobody pressing a button. */
  unasked: boolean;
}

function settingPath(id: string): string {
  const setting = SETTINGS_CATALOG.find((entry) => entry.id === id);
  const section = SETTINGS_SECTIONS.find((entry) => entry.id === setting?.section);
  if (!setting || !section) throw new Error(`no setting "${id}"`);
  return `Settings → ${section.label} → ${setting.label}`;
}

function featurePath(id: string): string {
  const feature = FEATURE_CATALOG.find((entry) => entry.id === id);
  if (!feature) throw new Error(`no feature "${id}"`);
  return `Settings → Features → ${feature.label}`;
}

const STEWARD: Networked = { row: "Manvi System Steward", off: settingPath("manvi-steward"), unasked: true };

const NETWORK: Readonly<Record<string, Networked>> = {
  "interface showGithubAvatars": { row: "GitHub Profile Pictures", off: settingPath("github-avatars"), unasked: true },
  "interface autoScanGithubAlerts": { row: "GitHub Alert Check", off: settingPath("auto-github-alerts"), unasked: true },
  "interface offerCrashReports": { row: "Crash Report (after a crash)", off: settingPath("crash-reports"), unasked: false },
  "feature bg:ci-watch": { row: "CI Watch", off: featurePath("bg:ci-watch"), unasked: true },
  "tools ManviStewardSettings.enabled": STEWARD,
  // With nobody to message, an automatic check does not call a cloud model.
  "tools ManviStewardSettings.message_agents": STEWARD,
};

/**
 * Started by itself with no switch above: PRIVACY.md's row, the code that starts
 * it, and the feature that turns it off, or null where no feature does. `off`
 * names a control that turns it off elsewhere.
 */
const BY_ITSELF: readonly { row: string; telemetry: string; feature: string | null; off?: string; file: string; starts: string }[] = [
  {
    row: "Work View GitHub Lists",
    telemetry: "When a repository opens on the Work view",
    feature: null,
    file: "src/lib/work/load.ts",
    starts: 'invokeFn<GitHubContext>("cmd_github_context", { repoPath })',
  },
  {
    row: "Dependency Audit in Health",
    telemetry: "When Health is open",
    feature: sectionFeatureId("insights", "health"),
    file: "src/lib/components/HealthPanel.svelte",
    starts: "scheduleAutoScan({",
  },
  {
    row: "Automatic Task Verification",
    telemetry: "When an agent reports a task done",
    feature: null,
    off: settingPath("auto-verify"),
    file: "src-tauri/src/lib.rs",
    starts: "workbench::verification_driver::install(",
  },
  {
    row: "Automatic Task Suggestions",
    telemetry: "When a task's title or description is saved",
    feature: null,
    off: "Stop automatic suggestions",
    file: "src-tauri/vendored/dc-store/src/workbench/automation.sql",
    starts: '"enabled":true',
  },
];

/** These send nothing off this machine. */
const LOCAL: readonly string[] = [
  "feature bg:devmap-live-refresh",
  "interface collapseInactiveIncludeShells",
  "interface diffSyntaxHighlight",
  "interface fleetPulseOpen",
  "interface hideDockWhenClosed",
  "interface showGraphAvatars",
  "interface showHarnessBadges",
  "interface showLanguageBar",
  "interface stackWorktreeTabs",
  "interface statusBarWidgets.cadence",
  "interface statusBarWidgets.host_load",
  "interface statusBarWidgets.language",
  "interface statusBarWidgets.manvi",
  "interface statusBarWidgets.palette",
  "interface statusBarWidgets.shortcuts",
  "interface taskShowArchivedWorkspaces",
  "interface terminalCopyOnSelect",
  "interface terminalGpu",
  "interface terminalOptionAsMeta",
  "interface terminalRustEngine",
  "interface terminalSmoothWheel",
  "mavi autoOpenChanges",
  "mavi autoScroll",
  "mavi showThinking",
  "mavi showTurnMeta",
  "tools AgentStartSettings.hold_to_caller",
  "tools HostLoadSettings.enabled",
  "tools HostLoadSettings.govern_launches",
  "tools NotificationPreferences.desktop_banners",
  "tools NotificationPreferences.sound",
  "tools SessionAlertSettings.configure_agents",
  "tools SessionAlertSettings.enabled",
  "tools SessionAlertSettings.hook_bridge",
  // For a start over SSH it also asks the host the person is starting on.
  "tools ToolConfig.launch_guard",
];

/**
 * These offer tools to agents. Nothing is sent until an agent calls one; what
 * a call can reach is in PRIVACY.md's rows for `gh` and the browser pane.
 */
const AGENT_TOOLS: readonly string[] = ["browser", "devmap", "insights", "tasks", "terminal", "worktrees"].map(
  (family) => `tools McpFamilySettings.${family}`,
);

/** Every switch in `value` that is on, by its path. */
function switchedOn(value: unknown, path: string): string[] {
  if (value === true) return [path];
  if (typeof value !== "object" || value === null) return [];
  return Object.entries(value).flatMap(([key, inner]) => switchedOn(inner, /[ .]$/.test(path) ? path + key : `${path}.${key}`));
}

/** The fields that the `Default` blocks of `source` set to true. */
function rustDefaultsOn(source: string): string[] {
  return [...source.matchAll(/^impl Default for (\w+) \{\n([\s\S]*?)^\}/gm)].flatMap(([, name, body]) =>
    [...body.matchAll(/^\s+(\w+): true,/gm)].map(([, field]) => `tools ${name}.${field}`),
  );
}

const read = (path: string) => readFileSync(new URL(`../${path}`, import.meta.url), "utf8");
const toolConfig = read("src-tauri/src/tool_config.rs");
const onByDefault = [
  ...switchedOn(DEFAULT_INTERFACE_PREFS, "interface "),
  ...switchedOn(MAVI_PREF_DEFAULTS, "mavi "),
  ...BACKGROUND_FEATURES.map((feature) => `feature ${feature.id}`),
  ...rustDefaultsOn(toolConfig),
];

const privacy = read("PRIVACY.md");
const telemetry = read("TELEMETRY.md");

/** The default state each row of PRIVACY.md's table gives, by the row's name. */
function statesOf(page: string): Map<string, string> {
  return new Map([...page.matchAll(/^\| \*\*(.+?)\*\* \| (.+?) \| /gm)].map(([, name, state]) => [name, state]));
}

function disclosureProblems(privacyPage: string, telemetryPage: string): string[] {
  const states = statesOf(privacyPage);
  const problems: string[] = [];
  for (const { row, off, unasked } of new Set(Object.values(NETWORK))) {
    const state = states.get(row);
    if (state === undefined) {
      problems.push(`PRIVACY.md has no row "${row}"`);
      continue;
    }
    if (!state.startsWith("**On**")) problems.push(`PRIVACY.md does not say that "${row}" is on`);
    if (!state.includes(off)) problems.push(`PRIVACY.md does not say that "${row}" is turned off in ${off}`);
    if (unasked && !telemetryPage.includes(off)) problems.push(`TELEMETRY.md does not name ${off}`);
  }
  for (const { row, telemetry: words, feature, off: control } of BY_ITSELF) {
    const state = states.get(row);
    const off = control ?? (feature === null ? "with no setting to turn it off" : featurePath(feature));
    if (state === undefined) problems.push(`PRIVACY.md has no row "${row}"`);
    else if (!state.startsWith("**On**") || !state.includes(off)) {
      problems.push(`PRIVACY.md does not say that "${row}" is on, and "${off}"`);
    }
    if (!telemetryPage.includes(words)) problems.push(`TELEMETRY.md does not name "${row}"`);
    if ((feature !== null || control !== undefined) && !telemetryPage.includes(off)) problems.push(`TELEMETRY.md does not name ${off}`);
  }
  const known = new Set([...Object.values(NETWORK), ...BY_ITSELF].map(({ row }) => row));
  for (const [row, state] of states) {
    if (state.startsWith("**On**") && !known.has(row)) problems.push(`PRIVACY.md says "${row}" is on, and nothing listed here is`);
  }
  const unasked = new Set([...Object.values(NETWORK).filter((entry) => entry.unasked), ...BY_ITSELF].map(({ row }) => row)).size;
  const word = ["None", "One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine"][unasked];
  if (!privacyPage.includes(`${word} are on by default and can run without being asked`)) {
    problems.push(`PRIVACY.md does not say that ${unasked} run without being asked`);
  }
  return problems;
}

describe("preferences that are on by default", () => {
  it("are each listed as using the network or not", () => {
    expect(onByDefault.length).toBeGreaterThan(40);
    expect([...onByDefault].sort()).toEqual([...Object.keys(NETWORK), ...LOCAL, ...AGENT_TOOLS].sort());
  });

  it("are in PRIVACY.md with the way to turn them off if they use the network", () => {
    expect(disclosureProblems(privacy, telemetry)).toEqual([]);
  });

  it.each(BY_ITSELF)("still starts $row by itself", ({ file, starts }) => {
    expect(read(file)).toContain(starts);
  });

  it("cannot be turned off with the Work view", () => {
    expect(isPinned("view:work")).toBe(true);
  });

  it.each([...new Set([...Object.values(NETWORK), ...BY_ITSELF].map(({ row }) => row))])("misses the row %s when it is taken out", (row) => {
    const without = privacy.split("\n").filter((line) => !line.startsWith(`| **${row}** |`)).join("\n");
    expect(disclosureProblems(without, telemetry)).toEqual([`PRIVACY.md has no row "${row}"`]);
  });

  it("finds a switch that is added turned on", () => {
    expect(switchedOn({ shareUsage: true, nested: { ping: true, off: false } }, "interface ")).toEqual([
      "interface shareUsage",
      "interface nested.ping",
    ]);
    expect(rustDefaultsOn("impl Default for Usage {\n    fn default() -> Self {\n        Self {\n            share: true,\n            sound: false,\n        }\n    }\n}\n")).toEqual([
      "tools Usage.share",
    ]);
  });
});
