import { describe, expect, it } from "vitest";
import {
  findMainCheckoutAgentOccupant,
  generateIsolatedWorktreeSlug,
  isAgentDockLauncher,
  siblingWorktreeSpec,
} from "./worktreeLaunchGuard";
import { sanitizeWorktreeSlug, type TerminalTab } from "./tabs";

function makeTab(overrides: Partial<TerminalTab> & { id: string; launcher: TerminalTab["launcher"] }): TerminalTab {
  return {
    title: null,
    ...overrides,
  };
}

describe("worktreeLaunchGuard", () => {
  describe("isAgentDockLauncher", () => {
    it("identifies coding agent launchers and excludes shell, browser, and file", () => {
      expect(isAgentDockLauncher("claude")).toBe(true);
      expect(isAgentDockLauncher("codex")).toBe(true);
      expect(isAgentDockLauncher("grok")).toBe(true);
      expect(isAgentDockLauncher("agy")).toBe(true);
      expect(isAgentDockLauncher("manvi")).toBe(true);

      expect(isAgentDockLauncher("shell")).toBe(false);
      expect(isAgentDockLauncher("browser")).toBe(false);
      expect(isAgentDockLauncher("file")).toBe(false);
    });
  });

  describe("findMainCheckoutAgentOccupant", () => {
    it("returns null when only shells, browsers, files, or isolated worktree agents are open", () => {
      const tabs: TerminalTab[] = [
        makeTab({ id: "t-shell", launcher: "shell" }),
        makeTab({ id: "t-browser", launcher: "browser" }),
        makeTab({ id: "t-file", launcher: "file" }),
        makeTab({ id: "t-wt", launcher: "claude", checkout: "/repos/app.wt-claude-1234" }),
      ];
      expect(findMainCheckoutAgentOccupant(tabs, { "t-shell": "running", "t-wt": "running" })).toBeNull();
    });

    it("ignores exited and errored agents in the main checkout", () => {
      const tabs: TerminalTab[] = [
        makeTab({ id: "t-exited", launcher: "claude" }),
        makeTab({ id: "t-error", launcher: "codex" }),
      ];
      expect(
        findMainCheckoutAgentOccupant(tabs, { "t-exited": "exited", "t-error": "error" }),
      ).toBeNull();
    });

    it("returns the live agent tab occupying the main checkout (including starting/unreported status)", () => {
      const liveClaude = makeTab({ id: "t-claude", launcher: "claude" });
      const tabs: TerminalTab[] = [
        makeTab({ id: "t-shell", launcher: "shell" }),
        makeTab({ id: "t-ended", launcher: "codex" }),
        liveClaude,
      ];
      expect(findMainCheckoutAgentOccupant(tabs, { "t-ended": "exited" })).toBe(liveClaude);
      expect(findMainCheckoutAgentOccupant(tabs, { "t-ended": "exited", "t-claude": "running" })).toBe(liveClaude);
    });
  });

  describe("siblingWorktreeSpec", () => {
    it("resolves POSIX sibling worktree path and branch", () => {
      expect(siblingWorktreeSpec("/Users/dev/acme-web", "claude-ab12")).toEqual({
        targetPath: "/Users/dev/acme-web.wt-claude-ab12",
        newBranch: "wt/claude-ab12",
      });
      expect(siblingWorktreeSpec("/Users/dev/acme-web/", "agent-1")).toEqual({
        targetPath: "/Users/dev/acme-web.wt-agent-1",
        newBranch: "wt/agent-1",
      });
    });

    it("resolves Windows sibling worktree path and branch", () => {
      expect(siblingWorktreeSpec("C:\\work\\acme-web\\", "codex-9z1k")).toEqual({
        targetPath: "C:\\work\\acme-web.wt-codex-9z1k",
        newBranch: "wt/codex-9z1k",
      });
    });

    it("returns null for root paths or unsafe slugs", () => {
      expect(siblingWorktreeSpec("/", "agent-1")).toBeNull();
      expect(siblingWorktreeSpec("/Users/dev/acme-web", "..")).toBeNull();
      expect(siblingWorktreeSpec("/Users/dev/acme-web", "   ")).toBeNull();
    });
  });

  describe("generateIsolatedWorktreeSlug", () => {
    it("produces a valid sanitized slug prefixed by agent kind", () => {
      const slug = generateIsolatedWorktreeSlug("codex", [], 1_700_000_000_000);
      expect(slug.startsWith("codex-")).toBe(true);
      expect(sanitizeWorktreeSlug(slug)).toBe(slug);
    });

    it("avoids colliding with existing worktree tabs", () => {
      const now = 1_700_000_000_000;
      const first = generateIsolatedWorktreeSlug("claude", [], now);
      const second = generateIsolatedWorktreeSlug(
        "claude",
        [makeTab({ id: "t1", launcher: "claude", checkout: `/repos/app.wt-${first}` })],
        now,
      );
      expect(second).not.toBe(first);
      expect(second).toBe(`${first}-2`);
      expect(sanitizeWorktreeSlug(second)).toBe(second);
    });
  });
});
