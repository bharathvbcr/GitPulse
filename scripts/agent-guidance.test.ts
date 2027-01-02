// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { AGENT_COPY_COMPLETION, AGENT_GUIDANCE_SECTION as GUIDANCE } from "../src/lib/workbench/taskCompose";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

it.each(["AGENTS.md", "CLAUDE.md"])("%s is DevMap-pivotal, Waylode-branded, and has no GitNexus block", (name) => {
  const guide = readFileSync(new URL(`../${name}`, import.meta.url), "utf8");
  expect(guide).not.toContain("<!-- gitnexus:start -->");
  expect(guide).not.toContain("<!-- gitnexus:end -->");
  // GitNexus is retired: the guide must not offer it even as a fallback.
  expect(guide).not.toMatch(/gitnexus/i);
  expect(guide).not.toContain("MUST run impact analysis before editing");
  expect(guide).not.toContain(".cursor/skills/");
  expect(guide).toContain("devmap status --json");
  expect(guide).toContain("devmap_search");
  expect(guide).toContain("waylode_insights");
  expect(guide).toContain("waylode_codeintel_search");
  expect(guide).toContain("waylode-mcp");
  expect(guide).toContain("WAYLODE_MCP_NO_DEVMAP=1");
  expect(guide).toContain("devmap impact");
  expect(guide).toContain("devmap paths --json");
  expect(guide).toContain("devmap build --manifest");
  expect(guide).toContain("Never copy another worktree");
  expect(guide).toContain("unavailable");
  expect(guide).toContain("truncated");
  expect(guide).toContain("DevMap is the primary index");
  expect(guide).toContain("components and modules");
  expect(guide).toContain("Manvi wraps them");
  expect(guide).toContain("Waylode uses");
});

it("keeps the bundled DevMap skills and plugin marketplace available to Git", () => {
  const published = ["devmap", "devmap-debugging", "devmap-exploring", "devmap-impact", "devmap-refactoring"]
    .map((skill) => `.agents/skills/${skill}/SKILL.md`);
  published.push(".agents/plugins/marketplace.json");
  for (const path of published) {
    const result = spawnSync("git", ["check-ignore", "--no-index", "-q", path], {
      cwd: new URL("..", import.meta.url),
    });
    expect(result.error).toBeUndefined();
    expect(result.status, path).toBe(1);
  }
  for (const path of [
    ".agents/session.json",
    ".agents/skills/private/SKILL.md",
    ".agents/skills/devmap/local.txt",
    ".cursor/mcp.json",
    ".cursor/rules/devmap.mdc",
    ".cursor/skills/devmap/SKILL.md",
  ]) {
    const result = spawnSync("git", ["check-ignore", "--no-index", "-q", path], {
      cwd: new URL("..", import.meta.url),
    });
    expect(result.error).toBeUndefined();
    expect(result.status, path).toBe(0);
  }
});

it.each(["AGENTS.md", "CLAUDE.md"])("%s lists the five DevMap skills and all twelve Waylode plugin skills", (name) => {
  const guide = readFileSync(new URL(`../${name}`, import.meta.url), "utf8");
  for (const skill of ["devmap", "devmap-debugging", "devmap-exploring", "devmap-impact", "devmap-refactoring"]) {
    const rel = `.agents/skills/${skill}/SKILL.md`;
    expect(guide).toContain(rel);
    const contents = readFileSync(new URL(`../${rel}`, import.meta.url), "utf8");
    expect(contents).toContain(`name: ${skill}\n`);
    expect(contents).toContain("devmap paths --json");
  }
  const pluginSkillDirs = readdirSync(path.join(ROOT, "plugins", "waylode", "skills"))
    .filter((entry) => statSync(path.join(ROOT, "plugins", "waylode", "skills", entry)).isDirectory())
    .sort();
  expect(pluginSkillDirs.length).toBeGreaterThanOrEqual(12);
  for (const skill of pluginSkillDirs) {
    const rel = `plugins/waylode/skills/${skill}/SKILL.md`;
    expect(guide, `${name} omits ${rel}`).toContain(rel);
  }
});

// Antigravity loads only the first 24000 bytes of a skill body and `agy plugin
// validate --strict` rejects a longer one, so the staged plugin bundle fails to
// validate. The file size bounds the body size from above.
const SKILL_BYTE_BUDGET = 24_000;
it.each(
  readdirSync(path.join(ROOT, "plugins", "waylode", "skills"))
    .filter((entry) => statSync(path.join(ROOT, "plugins", "waylode", "skills", entry)).isDirectory())
    .sort(),
)("plugin skill %s stays under the Antigravity load limit", (skill) => {
  const bytes = statSync(path.join(ROOT, "plugins", "waylode", "skills", skill, "SKILL.md")).size;
  expect(bytes, `${skill}/SKILL.md is ${bytes} bytes; keep it under ${SKILL_BYTE_BUDGET}`).toBeLessThan(SKILL_BYTE_BUDGET);
});

const pluginSkillText = (skill: string) =>
  readFileSync(path.join(ROOT, "plugins", "waylode", "skills", skill, "SKILL.md"), "utf8");

it("the fan-out skill says what to call when a worker fails or goes quiet", () => {
  const section = /\*\*When a worker fails or goes quiet:\*\*[\s\S]*?\n- \*\*/.exec(pluginSkillText("parallel-tasks"))?.[0] ?? "";
  for (const name of [
    "waylode_failure_analysis",
    "waylode_watchdog_status",
    "waylode_wait_graph",
    "waylode_replay_outcome",
    "event_ulid",
  ]) {
    expect(section, `parallel-tasks omits ${name}`).toContain(name);
  }
});

it("the a2a skill names the limits an offer can carry and who may report a result", () => {
  const skill = pluginSkillText("a2a");
  for (const name of ["authority_paths", "authority_read_only", "authority_ttl_minutes", "authority_enforcement"]) {
    expect(skill, `a2a omits ${name}`).toContain(name);
  }
  expect(skill).toContain("only the session that accepted may report");
  expect(skill).not.toContain("Only the handoff's addressee may report any status");
});

it("the documents give the limits' real end, what checks them and the replay counts of the code", () => {
  const text = (file: string) => readFileSync(path.join(ROOT, file), "utf8").replace(/\s+/g, " ");
  const rule = text("src-tauri/src/engine/agent_bus/authority.rs");
  expect(rule).toMatch(/DEFAULT_TTL_MINUTES: u64 = 24 \* 60;/);
  expect(rule).toMatch(/MAX_TTL_MINUTES: u64 = 7 \* 24 \* 60;/);
  const guide = text("docs/AGENTS_GUIDE.md");
  expect(guide).toContain("24 hours after the offer (not after the acceptance)");
  expect(guide).toContain("The longest time is 7 days");
  expect(text("docs/FEATURES.md")).toContain("24 hours after the offer unless you say otherwise");
  const spec = "specs/007-causal-trace-and-safe-handoffs/spec.md";
  for (const file of ["docs/AGENTS_GUIDE.md", "docs/SECURITY.md", spec]) {
    for (const tool of ["waylode_checkpoint_restore", "waylode_resolve_conflicts"]) expect(text(file), file).toContain(tool);
    expect(text(file), file).not.toContain("Waylode tools that write files for an agent");
  }
  expect(text("docs/SECURITY.md")).toContain("Limits on a handoff are not a sandbox");
  const trials = text("src-tauri/src/trace/trials.rs");
  expect(trials).toMatch(/MIN_RUNS: u\d+ = 3;/);
  expect(trials).toMatch(/MIN_RUNS_TO_REFUTE: u\d+ = 5;/);
  expect(guide).toContain("at least 3 runs with the change and 3 without");
  expect(guide).toContain("`refuted` takes at least 5 of each");
});

it("does not ship GitNexus skills under .claude/skills", () => {
  const result = spawnSync("test", ["!", "-e", ".claude/skills/gitnexus"], {
    cwd: new URL("..", import.meta.url),
  });
  expect(result.status).toBe(0);
});

/**
 * The guidance an agent gets when it is handed a *task*, rather than when it
 * opens the repository.
 *
 * `AGENTS.md` and `CLAUDE.md` reach an agent that is already working in this
 * checkout. A copied task reaches one that is not: the handoff sends only
 * `{id, request_id, expected_revision}` to Manvi, and a clipboard copy is
 * pasted into a session that has never seen this repository. Everything the
 * two guides say about DevMap and GitPulse was therefore unavailable on
 * exactly the path where an agent is least oriented, and the preamble said
 * nothing about either.
 *
 * The skill names are read from the directories that ship them rather than
 * listed here, so adding or renaming a skill fails this test instead of
 * quietly leaving the preamble a version behind.
 */
const skillNames = (dir: string): string[] => {
  // Ask git, not the filesystem: ignored local skills (.agents/skills/<private>)
  // exist on one machine and in no clone, and must not decide this contract.
  const listed = spawnSync("git", ["ls-files", "-z", "--", dir], {
    cwd: new URL("..", import.meta.url),
    encoding: "utf8",
    timeout: 5_000,
  });
  expect(listed.error, "git ls-files could not run").toBeUndefined();
  expect(listed.status, `git ls-files ${dir} failed`).toBe(0);
  const prefix = `${dir}/`;
  return [
    ...new Set(
      listed.stdout
        .split("\0")
        .filter((path) => path.startsWith(prefix) && path.split("/").length > 3)
        .map((path) => path.slice(prefix.length).split("/")[0]),
    ),
  ].sort();
};
const pluginSkills = skillNames("plugins/waylode/skills");
const bundledSkills = [...skillNames(".agents/skills"), ...pluginSkills];
/**
 * Host-bound skills that require a live GitPulse PTY (`GITPULSE_SESSION_TOKEN`)
 * rather than the lane-neutral brief shared with headless Manvi runs and
 * external clipboard copies (`dc-store`'s vendored `agent_guidance.md`).
 * Until `dc-store` names them directly, the terminal launch lane
 * (`terminal_command.rs`) must name every one of them explicitly.
 * `load`, `merge-train`, `commit-and-merge`, `merge-prs` and `wrap-up` are here for the second reason,
 * not the first: `dc-store`'s brief is owned there, and a launched agent still
 * has to be told the skill exists.
 */
const TERMINAL_HOST_SKILLS = new Set([
  "terminal",
  "load",
  "merge-train",
  "commit-and-merge",
  "merge-prs",
  "wrap-up",
]);
/**
 * Newly added Waylode plugin skills documented in `AGENTS.md`/`CLAUDE.md`
 * pending the next `dc-store` vendor sync of `agent_guidance.md`.
 */
const REPO_GUIDE_COVERED_SKILLS = new Set(["a2a", "parallel-tasks", "worktrees"]);
const agentsGuideText = readFileSync(new URL("../AGENTS.md", import.meta.url), "utf8");
const terminalLaunchSource = readFileSync(
  new URL("../src-tauri/src/workbench/terminal_command.rs", import.meta.url),
  "utf8",
);
/** "devmap" must match on its own, not inside "devmap-impact". */
const namesWhole = (haystack: string, needle: string): boolean =>
  new RegExp(`(?<![\\w-])${needle.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}(?![\\w-])`).test(haystack);
/**
 * The host namespaces a plugin's skills by the plugin's name, so the plugin's
 * `insights` is `waylode:insights`; the bare name would match ordinary prose
 * ("load", "tasks"). dc-store's vendored brief is owned by DevCouncil and may
 * spell them with the legacy prefix (`gitpulse-insights`) until vendored;
 * either spelling names the skill.
 */
const namesSkill = (haystack: string, skill: string): boolean =>
  pluginSkills.includes(skill)
    ? namesWhole(haystack, `waylode:${skill}`) ||
      namesWhole(haystack, `waylode-${skill}`) ||
      namesWhole(haystack, `gitpulse:${skill}`) ||
      namesWhole(haystack, `gitpulse-${skill}`)
    : namesWhole(haystack, skill);

describe("the agent guidance every task handoff carries", () => {
  it("names every bundled Waylode and DevMap skill", () => {
    // Non-vacuity: an empty read would make every assertion below trivially true.
    expect(bundledSkills.length).toBeGreaterThanOrEqual(6);
    for (const skill of bundledSkills) {
      if (TERMINAL_HOST_SKILLS.has(skill) && !namesSkill(GUIDANCE, skill)) {
        // Waylode owns the launch prompt; it spells each skill for the agent
        // it launches (agy_plugin::skill_reference, tested in Rust).
        expect(
          namesWhole(terminalLaunchSource, `skill("${skill}")`),
          `neither preamble nor terminal launch prompt names ${skill}`,
        ).toBe(true);
      } else if (REPO_GUIDE_COVERED_SKILLS.has(skill) && !namesSkill(GUIDANCE, skill)) {
        expect(
          agentsGuideText.includes(`plugins/waylode/skills/${skill}/SKILL.md`),
          `neither preamble nor AGENTS.md names ${skill}`,
        ).toBe(true);
      } else {
        expect(namesSkill(GUIDANCE, skill), `preamble omits ${skill}`).toBe(true);
      }
    }
  });

  it("names both MCP tool families and the argument every call needs", () => {
    expect(GUIDANCE).toContain("devmap_* MCP tools");
    expect(GUIDANCE).toMatch(/(?:waylode|gitpulse)_\* MCP tools/);
    expect(GUIDANCE).toContain("absolute repo_path");
  });

  it("repeats the repository's own rule that an unanswered query is not an answer", () => {
    // The same invariant AGENTS.md and CLAUDE.md state, and the one an agent
    // reaching for these tools for the first time is most likely to break.
    expect(GUIDANCE).toMatch(/unavailable, truncated or empty is not evidence/);
    expect(GUIDANCE).toMatch(/name the check you could not run/);
  });

  it("tells the agent to preserve the author's wording, not just the gist", () => {
    expect(GUIDANCE).toContain("Preserve the author's intent and message");
    expect(GUIDANCE).toMatch(/exactly as written/);
    expect(GUIDANCE).toMatch(/not restate the task as a smaller or easier one/);
  });

  it("is the store's own section, rendered the way the store renders it", () => {
    // dc-store owns the text: every saved brief opens with it, and the
    // terminal and managed lanes deliver that brief. The copy lane renders the
    // same file for unsaved drafts, under the heading the store declares, so a
    // draft and a saved brief cannot drift apart.
    const vendored = new URL("../src-tauri/vendored/dc-store/src/workbench/", import.meta.url);
    const text = readFileSync(new URL("agent_guidance.md", vendored), "utf8").trim();
    expect(text.length).toBeGreaterThan(1000);
    const heading = /AGENT_GUIDANCE_HEADING: &str = "([^"]+)";/.exec(readFileSync(new URL("briefs.rs", vendored), "utf8"))?.[1];
    expect(heading).toBeDefined();
    expect(GUIDANCE).toBe(`${heading}\n${text}`);
    // No GitPulse-side copy may come back beside the store's.
    expect(readFileSync(new URL("../src-tauri/src/workbench/terminal_command.rs", import.meta.url), "utf8")).not.toMatch(/include_str!\([^)]*guidance/i);
    // Shared by every permission mode, so the completion rule stays per lane:
    // an inspect launch is told not to change the task's status.
    expect(text).not.toMatch(/(?:waylode|gitpulse)_complete_task/);
    expect(AGENT_COPY_COMPLETION).toMatch(/waylode_complete_task/);
  });

  it("names DevCouncil alongside Waylode and DevMap, without making its loop mandatory", () => {
    for (const skill of ["devcouncil", "devcouncil-verification", "core-engineering"]) {
      expect(namesWhole(GUIDANCE, skill), `preamble omits ${skill}`).toBe(true);
    }
    expect(GUIDANCE).toContain("devcouncil_* MCP tools");
    // DevCouncil's own skill: tasks, leases and verification are opt-in
    // outside `gates.mode=enforce`, so the handoff must not demand them.
    expect(GUIDANCE).toContain("check its gates.mode");
    for (const tool of ["devmap_impact", "devmap_affected_tests"]) {
      expect(namesWhole(GUIDANCE, tool), `preamble omits ${tool}`).toBe(true);
    }
    for (const suffix of ["insights", "collision_risk"]) {
      expect(
        namesWhole(GUIDANCE, `waylode_${suffix}`) || namesWhole(GUIDANCE, `gitpulse_${suffix}`),
        `preamble omits waylode_${suffix}/gitpulse_${suffix}`,
      ).toBe(true);
    }
  });

  it("tells the agent to read before it writes and to extend before it adds", () => {
    expect(GUIDANCE).toContain("Read before you write");
    expect(GUIDANCE).toMatch(/AGENTS\.md, CLAUDE\.md/);
    expect(GUIDANCE).toMatch(/where they conflict with this text, they win/);
    expect(GUIDANCE).toMatch(/Never write over a file you have not read/);
    expect(GUIDANCE).toMatch(/before searching for the one that already does the job/);
    expect(GUIDANCE).toMatch(/Fix the root cause/);
    expect(GUIDANCE).toMatch(/Every fix ships with a test that fails without it/);
    expect(GUIDANCE).toMatch(/Ask before adding a dependency/);
  });

  it("carries the verification rule that a check that could not run is not a pass", () => {
    expect(GUIDANCE).toContain("Verify before you claim");
    expect(GUIDANCE).toMatch(/could not run is never reported as one that passed/);
    expect(GUIDANCE).toMatch(/capped sample is never presented as complete coverage/);
  });

  it("keeps the field roles the preamble already established", () => {
    // The addition must not have displaced what was there: an agent that
    // reads acceptance criteria as suggestions is the older failure.
    expect(GUIDANCE).toContain("Use the title as the goal");
    expect(GUIDANCE).toContain("acceptance criteria as the definition of done");
    expect(GUIDANCE).toContain("Raw logs, when present, are evidence");
    expect(GUIDANCE).toContain("Do not invent repositories or skip criteria");
  });
});
