import { readFileSync } from "node:fs";
import { compile } from "svelte/compiler";
import { describe, expect, it } from "vitest";
import { discardConfirmCopy, gitignoreRulesForPath } from "./workingTreeActions";

describe("gitignoreRulesForPath", () => {
  it("returns exact file, extension, and folder rules for nested files with extensions", () => {
    expect(gitignoreRulesForPath("dist/assets/app.min.js")).toEqual([
      { kind: "file", label: "Ignore file", pattern: "dist/assets/app.min.js" },
      { kind: "extension", label: "Ignore extension (*.js)", pattern: "*.js" },
      { kind: "folder", label: "Ignore folder (dist/assets/)", pattern: "dist/assets/" },
    ]);
  });

  it("omits folder rule for top-level files and omits extension rule for plain dotfiles", () => {
    expect(gitignoreRulesForPath(".env")).toEqual([
      { kind: "file", label: "Ignore file", pattern: ".env" },
    ]);
    expect(gitignoreRulesForPath("debug.log")).toEqual([
      { kind: "file", label: "Ignore file", pattern: "debug.log" },
      { kind: "extension", label: "Ignore extension (*.log)", pattern: "*.log" },
    ]);
  });

  it("includes extension rule for dotfiles with secondary extensions", () => {
    expect(gitignoreRulesForPath("config/.env.local")).toEqual([
      { kind: "file", label: "Ignore file", pattern: "config/.env.local" },
      { kind: "extension", label: "Ignore extension (*.local)", pattern: "*.local" },
      { kind: "folder", label: "Ignore folder (config/)", pattern: "config/" },
    ]);
  });

  it("omits extension rule for extensionless nested files", () => {
    expect(gitignoreRulesForPath("scripts/Makefile")).toEqual([
      { kind: "file", label: "Ignore file", pattern: "scripts/Makefile" },
      { kind: "folder", label: "Ignore folder (scripts/)", pattern: "scripts/" },
    ]);
  });
});

describe("discardConfirmCopy", () => {
  it("names the file and states restore vs delete explicitly", () => {
    const tracked = discardConfirmCopy("src/app.ts", { isUntracked: false });
    expect(tracked.title).toBe("Discard changes");
    expect(tracked.message).toContain("src/app.ts");
    expect(tracked.message).toContain("restore");
    expect(tracked.message).toContain("undo");

    const untracked = discardConfirmCopy("tmp/out.log", { isUntracked: true });
    expect(untracked.title).toBe("Delete untracked file");
    expect(untracked.confirmLabel).toBe("Delete file");
    expect(untracked.message).toContain("tmp/out.log");
    expect(untracked.message).toContain("delete");
  });

  it("warns when undo is unavailable for oversized files", () => {
    const oversized = discardConfirmCopy("assets/huge.bin", {
      isUntracked: false,
      undoUnavailable: true,
    });
    expect(oversized.message).toContain("10 MiB");
    expect(oversized.message).toContain("Undo is unavailable");
  });
});

describe("SidebarFileContextMenu and DiffViewer discard wiring", () => {
  it("compiles SidebarFileContextMenu.svelte with zero warnings and required menu items", () => {
    const src = readFileSync(
      new URL("../components/SidebarFileContextMenu.svelte", import.meta.url),
      "utf8",
    );
    const { warnings } = compile(src, {
      generate: "client",
      filename: "SidebarFileContextMenu.svelte",
    });
    expect(warnings).toEqual([]);
    expect(src).toContain('data-testid="sidebar-ctx-discard"');
    expect(src).toContain('data-testid="sidebar-ctx-discard-disabled"');
    expect(src).toContain('data-testid="sidebar-ctx-gitignore-submenu"');
    expect(src).toContain("Delete untracked file…");
    expect(src).toContain("Discard changes…");
  });

  it("wires context menu keyboard triggers in Sidebar.svelte and whole-file discard in DiffViewer.svelte", () => {
    const sidebar = readFileSync(
      new URL("../components/Sidebar.svelte", import.meta.url),
      "utf8",
    );
    expect(sidebar).toContain('event.key === "ContextMenu"');
    expect(sidebar).toContain('event.key === "F10"');
    expect(sidebar).toContain("openFileContextMenu(f, true");
    expect(sidebar).toContain("openFileContextMenu(f, false");

    const diffViewer = readFileSync(
      new URL("../components/DiffViewer.svelte", import.meta.url),
      "utf8",
    );
    expect(diffViewer).toContain('data-testid="diff-discard-file-btn"');
    expect(diffViewer).toContain("confirmAndDiscardFile");
  });
});

