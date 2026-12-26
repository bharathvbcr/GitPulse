// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { get } from "svelte/store";
import { describe, expect, it, vi } from "vitest";
import type { CustomLauncherProfile } from "../settings/platformOps";
import { createTerminalLaunchers } from "./customLaunchers";
import { searchTerminalPill } from "./pillSearch";
import { leafMetaForTab } from "./reloadRestore";
import { leaf, parsePersistedSplitWorkspace, serializeSplitWorkspace, splitPane } from "./splitTree";
import { isShellProgram } from "./sessionContext";
import {
  dockTabTypesFor,
  launchChoiceKey,
  openTab,
  setTabCustomLauncher,
  tabLabel,
  tabLauncherLabel,
  withCustomLaunchers,
} from "./tabs";
import { filterLaunchers } from "./tabSearch";

const profile = (id: string, mode: "terminal" | "acp" = "terminal"): CustomLauncherProfile => ({
  id,
  label: id.toUpperCase(),
  binary: `/usr/bin/${id}`,
  args: ["--secret-flag"],
  env: { TOKEN: "x" },
  mode,
  ready_pattern: null,
});
const goose = { id: "goose", label: "Goose" };

describe("the saved launchers a terminal menu offers", () => {
  it("are the Terminal ones, without their program, arguments or environment", async () => {
    const launchers = createTerminalLaunchers(async () => [profile("goose"), profile("agent", "acp")], () => true);
    await launchers.refresh();
    expect(get(launchers)).toEqual([{ id: "goose", label: "GOOSE" }]);
  });

  it("keep the last list when a read fails, and are not read outside the app", async () => {
    const read = vi.fn(async (): Promise<CustomLauncherProfile[]> => {
      throw new Error("no file");
    });
    const launchers = createTerminalLaunchers(read, () => true);
    launchers.publish([profile("goose")]);
    await launchers.refresh();
    expect(get(launchers)).toHaveLength(1);

    const outside = vi.fn(async () => [profile("goose")]);
    await createTerminalLaunchers(outside, () => false).refresh();
    expect(outside).not.toHaveBeenCalled();
  });

  it("are not put back by a read that began before Settings saved", async () => {
    let answer: (profiles: CustomLauncherProfile[]) => void = () => {};
    const launchers = createTerminalLaunchers(() => new Promise((resolve) => (answer = resolve)), () => true);
    const reading = launchers.refresh();
    launchers.publish([]);
    answer([profile("removed")]);
    await reading;
    expect(get(launchers)).toEqual([]);
  });
});

describe("a saved launcher beside the built-in types", () => {
  it("has a key of its own even when it is called like one, and is found by id and label", () => {
    const choices = withCustomLaunchers(dockTabTypesFor(true), [goose, { id: "file", label: "Filer" }]);
    const keys = choices.map(launchChoiceKey);
    expect(new Set(keys).size).toBe(keys.length);
    expect(filterLaunchers(choices, "goose").map(launchChoiceKey)).toEqual(["custom:goose"]);
  });

  it("is a quick launch in the pill, one per launcher and not merged with the shell", () => {
    const { launches } = searchTerminalPill({
      query: "goose",
      sessions: [],
      openTabs: [{ path: "/repo/app", label: "app" }],
      recentRepos: [],
      currentRepoPath: "/repo/app",
      customLaunchers: [goose, { id: "goose-2", label: "Goose 2" }],
      identity: { caseInsensitive: false },
    } as Parameters<typeof searchTerminalPill>[0]);
    expect(launches.map((launch) => [launch.launcher, launch.customLauncher?.id])).toEqual([
      ["shell", "goose"],
      ["shell", "goose-2"],
    ]);
  });
});

describe("a tab running a saved launcher", () => {
  const opened = openTab({ tabs: [], activeId: null }, "shell");
  const id = opened.tabs[0]!.id;
  const tab = setTabCustomLauncher(opened, id, goose).tabs[0]!;

  it("is named after the launcher, and never replaces another kind of tab", () => {
    expect(tabLabel(tab)).toBe("Goose");
    expect(tabLauncherLabel(tab)).toBe("Goose");
    const claude = openTab({ tabs: [], activeId: null }, "claude");
    expect(setTabCustomLauncher(claude, claude.tabs[0]!.id, goose)).toBe(claude);
  });

  it("saves the launcher with its split, and drops one that is malformed or not on a shell", () => {
    const tree = splitPane(leaf("a"), "a", "b", "row", "after", 0.5);
    const meta = leafMetaForTab(tab, 0, "ptyd-1");
    const read = (raw: unknown) =>
      parsePersistedSplitWorkspace(
        serializeSplitWorkspace(tree, { a: raw as typeof meta, b: { launcher: "shell", slotIndex: 1 } }),
      )?.leaves.a;
    expect(read(meta)?.customLauncher).toEqual(goose);
    expect(read({ ...meta, customLauncher: { id: 7 } })).not.toHaveProperty("customLauncher");
    expect(read({ ...meta, launcher: "claude" })).not.toHaveProperty("customLauncher");
  });
});

it("tells a shell from a saved program by the path the host reports", () => {
  for (const shell of ["/bin/zsh", "/usr/local/bin/fish", "C:\\Windows\\System32\\cmd.exe", "pwsh.exe"]) {
    expect(isShellProgram(shell), shell).toBe(true);
  }
  for (const other of ["/opt/tools/goose", "/opt/bash/agent", ""]) expect(isShellProgram(other), other).toBe(false);
});

describe("the dock's wiring", () => {
  const read = (path: string) => readFileSync(new URL(path, import.meta.url), "utf8");
  const panel = read("../components/TerminalPanel.svelte");
  const session = read("../components/TerminalSession.svelte");

  it("starts the tab's launcher by id, and never reports its running process as an idle shell", () => {
    expect(panel).toContain("customLauncher={tab.customLauncher}");
    expect(session).toContain("customLauncherId: customLauncher?.id ?? null,");
    expect(session).toContain('if (launcher !== "shell" || customLauncher) return false;');
    expect(session).toContain("if (attachSessionId && !isShellProgram(shellPath)) return false;");
    expect(panel).toContain('tab.launcher === "shell" && !tab.customLauncher ? null');
  });

  it("gives the launcher back only to the tab that took its process back", () => {
    expect(panel).toContain("current.attachSessionId === meta.backendSessionId");
    expect(panel).toContain("tab.customLauncher?.id === meta.customLauncher?.id");
  });
});
