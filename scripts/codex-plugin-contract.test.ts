// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { appVersion } from "./app-version.mjs";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const PLUGIN = path.join(ROOT, "plugins", "waylode");
const EXPECTED_SKILLS = [
  "a2a",
  "collisions",
  "commit-and-merge",
  "insights",
  "load",
  "merge-prs",
  "merge-train",
  "parallel-tasks",
  "tasks",
  "terminal",
  "worktrees",
  "wrap-up",
];

function readJson(file: string): Record<string, unknown> {
  return JSON.parse(readFileSync(file, "utf8")) as Record<string, unknown>;
}

describe("native Codex plugin package", () => {
  it("has one canonical package root", () => {
    expect(existsSync(path.join(ROOT, "plugin"))).toBe(false);
  });

  it("uses a package directory whose name matches its native manifest", () => {
    const manifestPath = path.join(PLUGIN, ".codex-plugin", "plugin.json");
    expect(existsSync(manifestPath), `${manifestPath} exists`).toBe(true);
    const manifest = readJson(manifestPath);
    expect(manifest.name).toBe(path.basename(PLUGIN));
    // Derived, never typed: a literal here is only ever correct until the next
    // release bump, and the version this manifest must carry is package.json's
    // by definition. `check-release-version.mjs` owns agreement across every
    // manifest; this restates it for the one file this suite is about.
    expect(manifest.version).toBe(appVersion());
    expect(manifest.skills).toBe("./skills/");
    expect(manifest.mcpServers).toBe("./.mcp.json");
  });

  it("declares one portable stdio server and exposes all 12 shared skills", () => {
    const mcp = readJson(path.join(PLUGIN, ".mcp.json"));
    expect(mcp).toEqual({
      mcpServers: {
        waylode: {
          type: "stdio",
          command: "waylode-mcp",
        },
      },
    });
    const skillsDir = path.join(PLUGIN, "skills");
    const actualSkills = readdirSync(skillsDir)
      .filter((name) => statSync(path.join(skillsDir, name)).isDirectory())
      .sort();
    expect(actualSkills).toEqual(EXPECTED_SKILLS);
    for (const skill of EXPECTED_SKILLS) {
      const skillPath = path.join(skillsDir, skill, "SKILL.md");
      expect(existsSync(skillPath), `${skill}/SKILL.md exists`).toBe(true);
      const body = readFileSync(skillPath, "utf8");
      expect(body, `${skill} frontmatter`).toMatch(new RegExp(`^---\\n[\\s\\S]*?^name:\\s+${skill}$`, "m"));
      expect(body, `${skill} agent-plugins metadata`).toMatch(/agent-plugins:\s*"1\.0\.0"/);
    }
  });
});

describe("Codex peer-inbox push delivery", () => {
  // Source: https://developers.openai.com/codex/hooks. An enabled plugin's
  // bundled hooks come from `hooks/hooks.json` (or the manifest's `hooks`
  // path), use Claude's event schema, and `SessionStart`, `UserPromptSubmit`
  // and `Stop` can add context. This package's shared hooks file already speaks
  // that format, so the manifest names it rather than relying on the default.
  // The entry can also be a list of paths. `Interrupt` is an event of Codex
  // alone, so it is in a file of its own that no other host is pointed to.
  const hooksFile = path.join(PLUGIN, "hooks", "hooks.json");
  type Entry = { hooks: Array<{ command: string }> };
  const events = () => (readJson(hooksFile).hooks as Record<string, Entry[]>);
  const commands = (event: string) => events()[event].flatMap((entry) => entry.hooks.map((hook) => hook.command));

  it("names the shared hooks file and Codex's own in the manifest", () => {
    const manifest = readJson(path.join(PLUGIN, ".codex-plugin", "plugin.json"));
    const files = manifest.hooks as string[];
    expect(files).toEqual(["./hooks/hooks.json", "./hooks/codex-hooks.json"]);
    for (const file of files) expect(existsSync(path.resolve(PLUGIN, file)), file).toBe(true);
  });

  it("reports an interrupted turn, within the three seconds Codex allows, and only to Codex", () => {
    const own = readJson(path.join(PLUGIN, "hooks", "codex-hooks.json"));
    expect(own).toEqual({
      hooks: {
        Interrupt: [
          { hooks: [{ type: "command", command: "waylode-hook notify turn_interrupted", timeout: 3, async: true }] },
        ],
      },
    });
    expect(Object.keys(events())).not.toContain("Interrupt");
    for (const host of [".claude-plugin", ".cursor-plugin"]) {
      expect(readFileSync(path.join(PLUGIN, host, "plugin.json"), "utf8"), host).not.toContain("codex-hooks");
    }
  });

  it("delivers peer messages when a session starts, on each prompt, and after tool calls", () => {
    for (const event of ["SessionStart", "UserPromptSubmit", "PostToolUse"]) {
      expect(commands(event), event).toContain("waylode-hook peer-inbox");
    }
    expect(commands("Stop")).toContain("waylode-hook deliver");
  });
});

describe("Codex marketplace and app-bundle discovery", () => {
  it("publishes Waylode as an installable repo plugin", () => {
    const marketplace = readJson(path.join(ROOT, ".agents", "plugins", "marketplace.json"));
    const plugins = marketplace.plugins as Array<Record<string, unknown>>;
    const entry = plugins.find((candidate) => candidate.name === "waylode");
    expect(entry).toMatchObject({
      name: "waylode",
      source: { source: "local", path: "./plugins/waylode" },
      policy: { installation: "AVAILABLE", authentication: "ON_INSTALL" },
      category: "Developer Tools",
    });
  });

  it("copies that same package into the macOS app resources", () => {
    const tauri = readJson(path.join(ROOT, "src-tauri", "tauri.conf.json"));
    const bundle = tauri.bundle as Record<string, unknown>;
    expect(bundle.resources).toMatchObject({
      "../plugins/waylode/": "plugin/",
    });
  });
});
