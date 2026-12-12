import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { appVersion } from "./app-version.mjs";

const EXPECTED_SKILLS = [
  "a2a",
  "collisions",
  "commit-and-merge",
  "coverage",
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

/**
 * Cursor is the only client of the three that renders a plugin logo.
 *
 * Claude Code has no field for one — not in `plugin.json` (its documented
 * manifest lists none), not in `hooks.json`, not in `.mcp.json` — and the
 * Agent Plugins 1.0.0 schema sets `additionalProperties: false`, so putting
 * `logo` in the portable manifest makes a conformant client reject the
 * package. That asymmetry is the whole reason this file exists: it pins where
 * the logo may live, so a later edit cannot quietly move it somewhere that
 * silently drops it or invalidates the package.
 */
const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const PLUGIN = path.join(ROOT, "plugins", "waylode");

function readJson(file: string): Record<string, unknown> {
  return JSON.parse(readFileSync(file, "utf8")) as Record<string, unknown>;
}

describe("native Cursor plugin package", () => {
  const manifestPath = path.join(PLUGIN, ".cursor-plugin", "plugin.json");

  it("carries a manifest whose identity and version match the package", () => {
    expect(existsSync(manifestPath), `${manifestPath} exists`).toBe(true);
    const manifest = readJson(manifestPath);
    expect(manifest.name).toBe(path.basename(PLUGIN));
    // Derived, never typed — see the note in codex-plugin-contract.test.ts.
    // `check-release-version.mjs` lists this manifest in
    // OPTIONAL_PLUGIN_MANIFESTS so it cannot drift from the others.
    expect(manifest.version).toBe(appVersion());
  });

  it("names the app rather than the package slug", () => {
    expect(readJson(manifestPath).displayName).toBe("Waylode");
  });

  it("points at a logo that is really there", () => {
    // A `logo` naming a file that does not exist is the failure this whole
    // surface rots into: the manifest still parses, the client shows nothing,
    // and no other check looks. Resolve it and read the bytes.
    const logo = readJson(manifestPath).logo;
    expect(typeof logo).toBe("string");
    const rel = String(logo);
    expect(path.isAbsolute(rel), "logo must be package-relative").toBe(false);

    const resolved = path.resolve(PLUGIN, rel);
    expect(
      resolved.startsWith(PLUGIN + path.sep),
      "logo must stay inside the package",
    ).toBe(true);
    expect(existsSync(resolved), `${rel} exists`).toBe(true);

    const bytes = readFileSync(resolved);
    expect(bytes.byteLength).toBeGreaterThan(0);
    // PNG magic. An HTML error page or an LFS pointer saved under a .png name
    // parses as neither, and would otherwise ship as a broken image.
    expect([...bytes.subarray(0, 8)]).toEqual([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  });

  it("exposes all 13 shared skills with valid Agent Plugins 1.0.0 frontmatter", () => {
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

describe("Cursor peer-inbox push delivery", () => {
  // Source: https://cursor.com/docs/hooks and https://cursor.com/docs/reference/plugins.
  // A plugin's `hooks` manifest field names the hooks file; its default is
  // `hooks/hooks.json`, which here holds Claude's PascalCase, nested format.
  // Of Cursor's events only `sessionStart` and `postToolUse` can inject context
  // (`additional_context`). `beforeSubmitPrompt` can only allow or block, and
  // `stop` can only auto-submit a `followup_message`, so neither carries a peer
  // message and neither is wired: those moments stay pull-only.
  const manifestPath = path.join(PLUGIN, ".cursor-plugin", "plugin.json");

  it("points the manifest at a Cursor-format hooks file inside the package", () => {
    const hooks = readJson(manifestPath).hooks;
    expect(hooks).toBe("./hooks/cursor-hooks.json");
    const resolved = path.resolve(PLUGIN, String(hooks));
    expect(resolved.startsWith(PLUGIN + path.sep)).toBe(true);
    expect(existsSync(resolved)).toBe(true);
  });

  it("registers preToolUse safety guards, peer-inbox at sessionStart and postToolUse, post-tool claim recording, and turn-boundary hooks for checkpoints", () => {
    const file = readJson(path.join(PLUGIN, "hooks", "cursor-hooks.json")) as {
      hooks: Record<string, Array<{ command: string; matcher?: string; timeout?: number }>>;
    };
    expect(Object.keys(file.hooks).sort()).toEqual([
      "beforeSubmitPrompt",
      "postToolUse",
      "preToolUse",
      "sessionStart",
      "stop",
    ]);

    expect(file.hooks.sessionStart.map((e) => e.command)).toEqual([
      "waylode-hook peer-inbox",
    ]);
    expect(file.hooks.postToolUse.map((e) => e.command)).toEqual([
      "waylode-hook peer-inbox",
      "waylode-hook notify tool_finished",
    ]);
    expect(file.hooks.beforeSubmitPrompt.map((e) => e.command)).toEqual([
      "waylode-hook peer-inbox",
    ]);
    for (const event of ["sessionStart", "postToolUse", "beforeSubmitPrompt"]) {
      for (const entry of file.hooks[event]) {
        // No `--host=`: waylode-hook knows Cursor from `cursor_version` in the payload.
        expect(entry.command, event).not.toContain("--host=");
        expect(entry.timeout, event).toBeLessThanOrEqual(5);
      }
    }

    const pre = file.hooks.preToolUse;
    expect(pre).toHaveLength(2);
    const collision = pre.find((entry) => entry.command === "waylode-hook collision-guard");
    const commandGate = pre.find((entry) => entry.command === "waylode-hook command-gate");
    expect(collision, "collision-guard preToolUse entry").toBeDefined();
    expect(commandGate, "command-gate preToolUse entry").toBeDefined();

    // Must match file-edit/write tools and shell execution tools respectively.
    expect(collision?.matcher).toBeTruthy();
    expect(new RegExp(collision!.matcher!).test("Write")).toBe(true);
    expect(new RegExp(collision!.matcher!).test("Edit")).toBe(true);
    expect(new RegExp(collision!.matcher!).test("StrReplace")).toBe(true);
    expect(new RegExp(collision!.matcher!).test("Shell")).toBe(false);

    expect(commandGate?.matcher).toBeTruthy();
    expect(new RegExp(commandGate!.matcher!).test("Shell")).toBe(true);
    expect(new RegExp(commandGate!.matcher!).test("Bash")).toBe(true);
    expect(new RegExp(commandGate!.matcher!).test("Write")).toBe(false);

    // Timeout must exceed TOTAL_BUDGET (8s) + HOST_TIMEOUT_MARGIN (2s) = 10s so
    // Cursor does not kill a deciding hook before it prints a fail-safe notice.
    for (const entry of pre) {
      expect(entry.timeout, entry.command).toBeGreaterThanOrEqual(10);
      expect(entry.command).not.toContain("--allow");
    }
    expect(file.hooks.stop).toHaveLength(1);
    expect(file.hooks.stop[0].command).toBe("waylode-hook stop-or-notify");
    expect(file.hooks.stop[0].timeout).toBeLessThanOrEqual(5);
  });
});

describe("logo placement across the per-client manifests", () => {
  it("keeps `logo` out of the portable manifest, which forbids extra fields", () => {
    const portable = readJson(path.join(PLUGIN, "plugin.json"));
    expect(portable.logo).toBeUndefined();
    expect(portable.displayName).toBeUndefined();
  });

  it("gives Claude the display name it renders and no logo field it does not", () => {
    const claude = readJson(path.join(PLUGIN, ".claude-plugin", "plugin.json"));
    expect(claude.displayName).toBe("Waylode");
    expect(claude.logo).toBeUndefined();
  });
});
