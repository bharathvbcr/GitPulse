// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import SidebarFileMenu from "./SidebarFileMenu.svelte";

const source = readFileSync(new URL("./SidebarFileMenu.svelte", import.meta.url), "utf8");
const sidebar = readFileSync(new URL("./Sidebar.svelte", import.meta.url), "utf8");

const labels = (props: { path: string; staged: boolean; untracked: boolean }) =>
  [...render(SidebarFileMenu, { props: { ...props, x: 1, y: 1, onClose: () => {} } }).body.matchAll(/role="menuitem"[\s\S]*?<span[^>]*>([^<]+)<\/span>/g)].map(
    (match) => match[1],
  );

describe("SidebarFileMenu", () => {
  it("compiles without warnings", () => {
    expect(compile(source, { generate: "client", filename: "SidebarFileMenu.svelte" }).warnings).toEqual([]);
  });

  it("offers what the row's list can do, and ignore rules only for a new file", () => {
    expect(labels({ path: "src/a.ts", staged: true, untracked: false })).toEqual([
      "Unstage file",
      "Make executable (+x)",
      "Remove executable (-x)",
    ]);
    expect(labels({ path: "src/a.ts", staged: false, untracked: false })).toEqual([
      "Stage file",
      "Discard changes…",
      "Make executable (+x)",
      "Remove executable (-x)",
    ]);
    expect(labels({ path: "tmp/a.log", staged: false, untracked: true })).toEqual([
      "Stage file",
      "Mark intent to add",
      "Delete new file…",
      "Ignore this file",
      "Ignore all .log files",
      "Ignore folder tmp/",
    ]);
  });

  it("discards through the one flow that can be undone", () => {
    expect(source).toContain("await runFileDiscard({ store: repoStore, ask: askConfirm, say: toastStore.add, path: file });");
    expect(source).not.toContain("discardChanges(");
  });

  it("opens from both change lists, by pointer and by keyboard, and closes on a repository switch", () => {
    for (const staged of ["true", "false"]) {
      expect(sidebar).toContain(`oncontextmenu={(e) => openFileMenu(f, ${staged}, e)}`);
    }
    expect(sidebar.match(/onkeydown=\{fileMenuKey\}/g)).toHaveLength(2);
    expect(sidebar).toContain('event.shiftKey && event.key === "F10"');
    const scope = sidebar.slice(sidebar.indexOf("repoScope(\n"));
    expect(scope.slice(0, scope.indexOf("\n  );"))).toContain("fileMenu = null;");
  });
});
