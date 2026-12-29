// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The rules that decide what a stored preference is allowed to become.
 *
 * Everything here is about a file a user can hand-edit and a backend that may
 * be a different version from this app. The invariant under all of it: a mode
 * that cannot be applied must never read as one that was.
 */
import { describe, expect, it } from "vitest";
import {
  BYPASS_MODE,
  CLAUDE_SETTING_SOURCES,
  PERMISSION_LAUNCHERS,
  PERMISSION_MODES,
  effectiveMode,
  isLiveRunLimit,
  isPermissionMode,
  keepsTerminalsRunning,
  requiresAcknowledgement,
  canonicalSettingSources,
  canonicalCommandDenyRules,
  commandDenyRuleProblem,
  MAX_COMMAND_DENY_RULE_LEN,
  MAX_COMMAND_DENY_RULES,
  modelChoiceOf,
  withCommandDenyRules,
  withModelChoice,
  sanitizeAgentDefaults,
  settingSources,
  allowsAgentShellReads,
  withAllowAgentShellReads,
  withKeepTerminalsRunning,
  type AgentDefaults,
} from "./agentDefaults";
import { readFileSync } from "node:fs";
import { DEFAULT_LIVE_RUNS, MAX_LIVE_RUNS } from "../workbench/vocabulary";

describe("isPermissionMode", () => {
  it("accepts every declared mode and nothing else", () => {
    for (const mode of PERMISSION_MODES) expect(isPermissionMode(mode)).toBe(true);
    for (const value of [
      "",
      " ",
      "plan",
      "yolo",
      "INSPECT",
      "bypass ",
      null,
      undefined,
      0,
      1,
      {},
      [],
      ["bypass"],
      { toString: () => "bypass" },
      Object.create({ bypass: true }),
    ]) {
      expect(isPermissionMode(value), `${String(value)} was accepted`).toBe(false);
    }
  });
});

describe("effectiveMode", () => {
  const defaults: AgentDefaults = { permission: { claude: "edit", codex: BYPASS_MODE } };

  it("returns the stored mode for a supported launcher", () => {
    expect(effectiveMode(defaults, "claude")).toBe("edit");
    expect(effectiveMode(defaults, "codex")).toBe(BYPASS_MODE);
  });

  it("returns null when nothing is stored, which means the CLI's own default", () => {
    expect(effectiveMode(defaults, "grok")).toBeNull();
    expect(effectiveMode({ permission: {} }, "claude")).toBeNull();
  });

  /**
   * A hand-edited file can name a launcher with no policy. Returning null
   * means the launch never asks for a mode, so the backend's refusal is never
   * reached — while still never pretending a mode was applied.
   */
  it("ignores a stored mode for a launcher the backend has no policy for", () => {
    const stored = { permission: { shell: "edit", manvi: BYPASS_MODE } } as unknown as AgentDefaults;
    expect(effectiveMode(stored, "shell")).toBeNull();
    expect(effectiveMode(stored, "manvi")).toBeNull();
  });

  it("honours a narrowed supported list, as a downlevel backend would send", () => {
    // The backend is the authority on which launchers have a policy. If it
    // says only claude does, a stored codex mode must not be applied.
    expect(effectiveMode(defaults, "codex", ["claude"])).toBeNull();
    expect(effectiveMode(defaults, "claude", ["claude"])).toBe("edit");
  });

  it("treats a junk stored value as absent rather than coercing it", () => {
    const junk = { permission: { claude: "yolo" } } as unknown as AgentDefaults;
    expect(effectiveMode(junk, "claude")).toBeNull();
  });
});

describe("requiresAcknowledgement", () => {
  it("is true only for bypass", () => {
    expect(requiresAcknowledgement(BYPASS_MODE)).toBe(true);
    expect(requiresAcknowledgement(null)).toBe(false);
    for (const mode of PERMISSION_MODES.filter((m) => m !== BYPASS_MODE)) {
      expect(requiresAcknowledgement(mode), `${mode} asked for an acknowledgement`).toBe(false);
    }
  });
});

describe("sanitizeAgentDefaults", () => {
  it("returns an empty default for anything that is not an object", () => {
    for (const value of [null, undefined, 0, "", "x", [], true, NaN]) {
      expect(sanitizeAgentDefaults(value)).toEqual({ permission: {} });
    }
  });

  it("keeps supported launchers with valid modes", () => {
    expect(
      sanitizeAgentDefaults({ permission: { claude: "edit", grok: "inspect" } }),
    ).toEqual({ permission: { claude: "edit", grok: "inspect" } });
  });

  it("drops unknown launchers and unknown modes, keeping the rest", () => {
    // One bad key must not discard the good ones: a preference file is edited
    // by hand, and losing every setting over one typo is its own defect.
    expect(
      sanitizeAgentDefaults({
        permission: { claude: "edit", shell: "edit", manvi: "ask", codex: "yolo", nope: "ask" },
      }),
    ).toEqual({ permission: { claude: "edit" } });
  });

  /**
   * Deliberately NOT stripped. Bypass is a legitimate stored preference; what
   * makes it safe is the acknowledgement asked at launch, not the parser
   * pretending it was never chosen. Stripping it here would silently
   * downgrade a choice the reader made and confirmed.
   */
  it("preserves a stored bypass rather than quietly downgrading it", () => {
    expect(sanitizeAgentDefaults({ permission: { claude: BYPASS_MODE } })).toEqual({
      permission: { claude: BYPASS_MODE },
    });
  });

  /**
   * Which launcher a new tab starts already has an owner —
   * `interfaceStore.terminalLauncher`. A second stored answer here would be
   * how two settings come to disagree, so an incoming one is discarded with
   * every other unknown key rather than quietly kept.
   */
  it("does not adopt a default launcher, which another store owns", () => {
    const result = sanitizeAgentDefaults({ permission: {}, launcher: "claude" });
    expect(result).toEqual({ permission: {} });
    expect("launcher" in result).toBe(false);
  });

  it("survives prototype-polluting and exotic shapes", () => {
    const hostile = JSON.parse('{"permission":{"__proto__":"edit","constructor":"edit"}}');
    expect(sanitizeAgentDefaults(hostile)).toEqual({ permission: {} });
    expect(({} as Record<string, unknown>).claude).toBeUndefined();
    expect(sanitizeAgentDefaults({ permission: "edit" })).toEqual({ permission: {} });
    expect(sanitizeAgentDefaults({ permission: null })).toEqual({ permission: {} });
    expect(sanitizeAgentDefaults({ permission: [] })).toEqual({ permission: {} });
  });

  it("round-trips its own output unchanged", () => {
    // The panel saves what it read; a sanitizer that changed a valid value on
    // the second pass would rewrite a reader's settings behind their back.
    for (const launcher of PERMISSION_LAUNCHERS) {
      for (const mode of PERMISSION_MODES) {
        const once = sanitizeAgentDefaults({ permission: { [launcher]: mode } });
        expect(sanitizeAgentDefaults(once)).toEqual(once);
      }
    }
  });
});

describe("agents running at once", () => {
  it("keeps a whole number in the store's range and nothing else", () => {
    for (const ok of [1, 2, DEFAULT_LIVE_RUNS, 40, MAX_LIVE_RUNS]) {
      expect(sanitizeAgentDefaults({ permission: {}, max_live_runs: ok })).toEqual({ permission: {}, max_live_runs: ok });
      expect(isLiveRunLimit(ok)).toBe(true);
    }
    for (const bad of [0, -1, MAX_LIVE_RUNS + 1, 1.5, Number.NaN, Number.POSITIVE_INFINITY, "12", null, [8], {}]) {
      const sanitized = sanitizeAgentDefaults({ permission: { claude: "edit" }, max_live_runs: bad });
      // One bad key costs that key, never the permission beside it.
      expect(sanitized).toEqual({ permission: { claude: "edit" } });
      expect(sanitized.max_live_runs).toBeUndefined();
      expect(isLiveRunLimit(bad)).toBe(false);
    }
    expect(DEFAULT_LIVE_RUNS).toBeLessThan(MAX_LIVE_RUNS);
  });
});

describe("Claude settings sources", () => {
  it("names exactly the sources the backend stores and passes", () => {
    const rust = readFileSync(new URL("../../../src-tauri/src/tool_config.rs", import.meta.url), "utf8");
    const declared = rust.match(/pub const CLAUDE_SETTING_SOURCES: \[&str; 3\] = \[([^\]]*)\];/);
    expect(declared, "tool_config::CLAUDE_SETTING_SOURCES moved or changed shape").toBeTruthy();
    expect(JSON.parse(`[${declared?.[1]}]`)).toEqual([...CLAUDE_SETTING_SOURCES]);
  });

  it("keeps a canonical proper subset and drops everything else alone", () => {
    expect(canonicalSettingSources(["local", "user", "user"])).toEqual(["user", "local"]);
    expect(canonicalSettingSources(["project", "local", "user"])).toBeUndefined();
    for (const bad of [[], ["policy"], ["User"], ["user,project"], [""], "user", null, {}, [1], Array(17).fill("user")]) {
      expect(canonicalSettingSources(bad), JSON.stringify(bad)).toBeNull();
      const sanitized = sanitizeAgentDefaults({ permission: { claude: "edit" }, max_live_runs: 9, claude_setting_sources: bad });
      // One bad key costs that key, never the settings beside it.
      expect(sanitized).toEqual({ permission: { claude: "edit" }, max_live_runs: 9 });
      expect(settingSources(sanitized)).toEqual([...CLAUDE_SETTING_SOURCES]);
    }
    const narrowed = sanitizeAgentDefaults({ permission: {}, claude_setting_sources: ["local", "user"] });
    expect(narrowed).toEqual({ permission: {}, claude_setting_sources: ["user", "local"] });
    expect(sanitizeAgentDefaults(narrowed)).toEqual(narrowed);
    expect(settingSources(narrowed)).toEqual(["user", "local"]);
    // Every source chosen is the CLI's default, stored as absence.
    expect(sanitizeAgentDefaults({ permission: {}, claude_setting_sources: ["user", "project", "local"] })).toEqual({ permission: {} });
  });
});

describe("keep_terminals_running (managed runs)", () => {
  it("defaults to enabled when absent and stores on as absence", () => {
    expect(keepsTerminalsRunning({ permission: {} })).toBe(true);
    expect(keepsTerminalsRunning({ permission: {}, keep_terminals_running: true })).toBe(true);
    expect(keepsTerminalsRunning({ permission: {}, keep_terminals_running: false })).toBe(false);

    const optedOut = withKeepTerminalsRunning({ permission: { claude: "edit" } }, false);
    expect(optedOut).toEqual({ permission: { claude: "edit" }, keep_terminals_running: false });
    expect(keepsTerminalsRunning(optedOut)).toBe(false);

    const restored = withKeepTerminalsRunning(optedOut, true);
    expect(restored).toEqual({ permission: { claude: "edit" } });
    expect("keep_terminals_running" in restored).toBe(false);
    expect(keepsTerminalsRunning(restored)).toBe(true);
  });

  it("drops a non-boolean stored value alone without dropping sibling defaults", () => {
    for (const bad of ["yes", "false", 1, 0, null, {}, []]) {
      const sanitized = sanitizeAgentDefaults({
        permission: { claude: "edit" },
        max_live_runs: 12,
        keep_terminals_running: bad,
      });
      expect(sanitized).toEqual({ permission: { claude: "edit" }, max_live_runs: 12 });
      expect("keep_terminals_running" in sanitized).toBe(false);
      expect(keepsTerminalsRunning(sanitized)).toBe(true);
    }
    expect(sanitizeAgentDefaults({ permission: {}, keep_terminals_running: false })).toEqual({
      permission: {},
      keep_terminals_running: false,
    });
  });

  it("defaults allow_agent_shell_reads to off, stores off as absence, and drops corrupt values alone", () => {
    expect(allowsAgentShellReads({ permission: {} })).toBe(false);
    expect(allowsAgentShellReads({ permission: {}, allow_agent_shell_reads: true })).toBe(true);
    expect(allowsAgentShellReads({ permission: {}, allow_agent_shell_reads: false })).toBe(false);

    const optedIn = withAllowAgentShellReads({ permission: { claude: "edit" } }, true);
    expect(optedIn).toEqual({ permission: { claude: "edit" }, allow_agent_shell_reads: true });
    expect(allowsAgentShellReads(optedIn)).toBe(true);

    const optedOut = withAllowAgentShellReads(optedIn, false);
    expect(optedOut).toEqual({ permission: { claude: "edit" } });
    expect("allow_agent_shell_reads" in optedOut).toBe(false);

    for (const bad of ["yes", "true", 1, 0, null, {}, []]) {
      const sanitized = sanitizeAgentDefaults({
        permission: { claude: "edit" },
        max_live_runs: 12,
        allow_agent_shell_reads: bad,
      });
      expect(sanitized).toEqual({ permission: { claude: "edit" }, max_live_runs: 12 });
      expect("allow_agent_shell_reads" in sanitized).toBe(false);
      expect(allowsAgentShellReads(sanitized)).toBe(false);
    }
  });
});

describe("commit models", () => {
  it("are kept and edited apart from the main models, and an empty choice removes the entry", () => {
    const base = { permission: {}, models: { claude: { model: "opus", advisor: "fable" } } };
    const withCommit = withModelChoice(base, "claude", { model: "sonnet" }, "commit_models");
    expect(withCommit.models).toEqual(base.models);
    expect(withCommit.commit_models).toEqual({ claude: { model: "sonnet" } });
    expect(modelChoiceOf(withCommit, "claude", "commit_models")).toEqual({ model: "sonnet" });
    expect(modelChoiceOf(withCommit, "claude")).toEqual(base.models.claude);

    const cleared = withModelChoice(withCommit, "claude", {}, "commit_models");
    expect("commit_models" in cleared).toBe(false);
    expect(cleared.models).toEqual(base.models);
  });

  it("are sanitized like the main models: unknown launchers and malformed entries are dropped alone", () => {
    const sanitized = sanitizeAgentDefaults({
      permission: {},
      models: { claude: { model: "opus" } },
      commit_models: { claude: { model: "sonnet" }, nonsense: { model: "x" }, agy: "text" },
    });
    expect(sanitized.models).toEqual({ claude: { model: "opus" } });
    expect(sanitized.commit_models).toEqual({ claude: { model: "sonnet" } });
    expect("commit_models" in sanitizeAgentDefaults({ permission: {}, commit_models: [1] })).toBe(false);
  });
});

describe("command_deny_rules", () => {
  it("trims, deduplicates, drops control characters, and stores empty lists as absence", () => {
    expect(
      canonicalCommandDenyRules(["  rm -rf *  ", "rm -rf *", "", "bad\nrule", "git push --force"]),
    ).toEqual(["rm -rf *", "git push --force"]);
    expect(canonicalCommandDenyRules(["  ", "\n"])).toBeUndefined();

    const withRules = withCommandDenyRules({ permission: {} }, ["rm -rf *", "curl *"]);
    expect(withRules.command_deny_rules).toEqual(["rm -rf *", "curl *"]);

    const cleared = withCommandDenyRules(withRules, []);
    expect("command_deny_rules" in cleared).toBe(false);

    const sanitized = sanitizeAgentDefaults({
      permission: {},
      command_deny_rules: [" rm -rf / ", "rm -rf /", 42, "ok\0bad"],
    });
    expect(sanitized.command_deny_rules).toEqual(["rm -rf /"]);
  });

  it("keeps the host's limits", () => {
    const rust = readFileSync(new URL("../../../src-tauri/src/tool_config.rs", import.meta.url), "utf8");
    expect(rust).toContain(`pub const MAX_COMMAND_DENY_RULES: usize = ${MAX_COMMAND_DENY_RULES};`);
    expect(rust).toContain(`pub const MAX_COMMAND_DENY_RULE_LEN: usize = ${MAX_COMMAND_DENY_RULE_LEN};`);
  });

  it("says why a rule cannot be added instead of dropping it", () => {
    expect(commandDenyRuleProblem(" git push --force ", ["rm -rf *"])).toBeNull();
    expect(commandDenyRuleProblem("  ", [])).toContain("Type a command");
    expect(commandDenyRuleProblem("rm -rf * ", ["rm -rf *"])).toContain("already");
    expect(commandDenyRuleProblem("a\tb", [])).toContain("control characters");
    expect(commandDenyRuleProblem("x".repeat(MAX_COMMAND_DENY_RULE_LEN), [])).toBeNull();
    // The host counts bytes, not characters.
    expect(commandDenyRuleProblem("\u00e9".repeat(MAX_COMMAND_DENY_RULE_LEN / 2 + 1), [])).toContain("bytes");
    const full = Array.from({ length: MAX_COMMAND_DENY_RULES }, (_, i) => `rule ${i}`);
    expect(commandDenyRuleProblem("one more", full)).toContain(`${MAX_COMMAND_DENY_RULES}`);
  });
});
