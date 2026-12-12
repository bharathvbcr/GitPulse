import { describe, expect, it } from "vitest";
import {
  MAX_UI_SCRIPT_LOG_LINES,
  WORKTREE_SCRIPT_TEMPLATES,
  appendScriptLogLine,
  cloneHooksConfig,
  emptyHooksConfig,
} from "./scriptTemplates";

describe("worktree script templates", () => {
  it("provides starter templates for Node, Rust, and Python", () => {
    const ids = WORKTREE_SCRIPT_TEMPLATES.map((t) => t.id);
    expect(ids).toEqual(["node", "rust", "python"]);
    for (const tpl of WORKTREE_SCRIPT_TEMPLATES) {
      expect(tpl.post_create.length).toBeGreaterThan(0);
      expect(tpl.run.length).toBeGreaterThan(0);
      expect(tpl.worktreeInclude.trim().length).toBeGreaterThan(0);
    }
  });

  it("clones hooks config without sharing array references", () => {
    const base = emptyHooksConfig();
    base.post_create.push("pnpm install");
    base.run.push("pnpm dev");
    base.pre_remove.push("rm -rf tmp");
    const cloned = cloneHooksConfig(base);
    expect(cloned).toEqual(base);
    cloned.post_create.push("echo extra");
    cloned.run.push("echo extra");
    expect(base.post_create).toEqual(["pnpm install"]);
    expect(base.run).toEqual(["pnpm dev"]);
  });

  it("caps UI script log lines at MAX_UI_SCRIPT_LOG_LINES", () => {
    let lines = [] as { worktree_path: string; stream: "stdout" | "stderr"; line: string }[];
    for (let i = 0; i < MAX_UI_SCRIPT_LOG_LINES + 25; i++) {
      lines = appendScriptLogLine(lines, {
        worktree_path: "/tmp/wt",
        stream: i % 2 === 0 ? "stdout" : "stderr",
        line: `line-${i}`,
      });
    }
    expect(lines.length).toBe(MAX_UI_SCRIPT_LOG_LINES);
    expect(lines[0]?.line).toBe("line-25");
    expect(lines[lines.length - 1]?.line).toBe(`line-${MAX_UI_SCRIPT_LOG_LINES + 24}`);
  });
});
