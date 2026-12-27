// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import EditorGroup from "./EditorGroup.svelte";
import EditorTabMenu from "./EditorTabMenu.svelte";
import { emptyEditorTabs, openDiffTab, openPinned, openPreview } from "../../files/editorTabs";
import { singleEditorGroup, splitEditorGroup, type EditorGroupActions, type EditorGroupsState } from "../../files/editorGroups";

const source = readFileSync(new URL("./EditorGroup.svelte", import.meta.url), "utf8");
const actions = new Proxy({}, { get: () => () => {} }) as EditorGroupActions;

function draw(groups: EditorGroupsState, id: string, extra: Record<string, unknown> = {}) {
  return render(EditorGroup, {
    props: {
      group: groups.groups.find((group) => group.id === id)!,
      groups,
      repoPath: "/r",
      isBrowseFolder: false,
      statusByPath: new Map(),
      diffRevision: null,
      canReopen: false,
      actions,
      ...extra,
    },
  }).body;
}
const tabsOf = (body: string) => body.match(/<button\b[^>]*role="tab"[^>]*>/g) ?? [];

describe("EditorGroup", () => {
  it("compiles without warnings, as does its menu", () => {
    for (const name of ["EditorGroup", "EditorTabMenu"]) {
      const text = readFileSync(new URL(`./${name}.svelte`, import.meta.url), "utf8");
      // Svelte 5.63 deprecated `{@const}` and `use:`, which the whole app uses, so those are not a fault of one file.
      expect(compile(text, { filename: `${name}.svelte` }).warnings.map((warning) => warning.code).filter((code) => !code.endsWith("_deprecated")), name).toEqual([]);
    }
  });

  it("draws one tab stop, the shown tab, and points every tab at this group's own panel", () => {
    const groups = splitEditorGroup(singleEditorGroup(openPreview(openPinned(emptyEditorTabs(), "src/a.ts"), "src/b.ts")), "1", "src/a.ts");
    const left = draw(groups, "1");
    expect(tabsOf(left)).toHaveLength(2);
    expect(tabsOf(left).filter((tab) => tab.includes('tabindex="0"'))).toHaveLength(1);
    expect(left).toContain('aria-label="Open files, group 1 of 2"');
    expect(left).toContain("src/b.ts (preview — double-click to pin)");
    expect(left).toContain('id="gitpulse-editor-pane-1"');
    const right = draw(groups, "2");
    expect(tabsOf(right)[0]).toContain('aria-controls="gitpulse-editor-pane-2"');
    expect(right).toContain('data-active-group="true"');
    expect(left).toContain('data-active-group="false"');
  });

  it("tells a diff tab from the file's own tab", () => {
    const groups = singleEditorGroup(openDiffTab(openPinned(emptyEditorTabs(), "a.ts"), "a.ts"));
    const body = draw(groups, "1");
    expect(tabsOf(body).map((tab) => /data-editor-tab-kind="(\w+)"/.exec(tab)?.[1])).toEqual(["file", "diff"]);
    expect(body).toContain('aria-label="Close a.ts"');
    expect(body).toContain('aria-label="Close a.ts changes"');
    expect(body).toContain('aria-label="Changes to a.ts"');
  });

  it("offers Open changes only for a changed file, and nothing of Git's for a browsed folder", () => {
    const groups = singleEditorGroup(openPinned(emptyEditorTabs(), "a.ts"));
    const changed = new Map([["a.ts", { path: "a.ts", status_code: " M", is_staged: false, is_unstaged: true }]]);
    expect(draw(groups, "1")).not.toContain("data-editor-open-changes");
    expect(draw(groups, "1", { statusByPath: changed })).toContain("data-editor-open-changes");
    const browsed = draw(groups, "1", { statusByPath: changed, isBrowseFolder: true });
    expect(browsed).toContain("file-viewer-readonly-badge");
    expect(browsed).not.toContain("data-blame-lens");
  });

  it("offers history for a file of a repository, and for neither a browsed folder nor a diff tab", () => {
    const file = singleEditorGroup(openPinned(emptyEditorTabs(), "a.ts"));
    expect(draw(file, "1")).toContain("data-file-history-toggle");
    expect(draw(file, "1", { isBrowseFolder: true })).not.toContain("data-file-history-toggle");
    expect(draw(singleEditorGroup(openDiffTab(emptyEditorTabs(), "a.ts")), "1")).not.toContain("data-file-history-toggle");
    expect(source).toContain("!isBrowseFolder && !showsDiff && repoPath && activePath ?");
  });

  it("says how many groups are out of sight and lets one click reach them", () => {
    const groups = splitEditorGroup(singleEditorGroup(openPinned(emptyEditorTabs(), "a.ts")), "1", "a.ts");
    expect(draw(groups, "2", { hiddenGroups: 1 })).toContain("Group 2 of 2. Show the next group");
    expect(draw(groups, "2")).not.toContain("data-editor-group-switch");
  });

  it("gives go-to-line requests to the active group alone, and blame too", () => {
    expect(source).toContain("isActiveGroup ? null : editorGroupHolder(group.id)");
    expect(source).toMatch(/showsBlame = \$derived\(isActiveGroup &&/);
  });

  it("puts Close beside a tab, never inside it, and names Delete as the tab's own way", () => {
    const body = draw(singleEditorGroup(openPinned(emptyEditorTabs(), "src/a.ts")), "1");
    const start = body.indexOf(tabsOf(body)[0] ?? "no tab");
    const tab = body.slice(start, body.indexOf("</button>", start));
    // A tab's children are presentational to assistive tech: no control inside it.
    expect(tab.match(/<button\b/g)).toHaveLength(1);
    expect(tab).toContain('aria-keyshortcuts="Delete"');
    const close = body.indexOf('aria-label="Close a.ts"');
    expect(close).toBeGreaterThan(start + tab.length);
    expect(body.slice(close - 400, close)).toContain("group-hover:opacity-100");
    const wrapper = source.slice(source.lastIndexOf('role="presentation"', source.lastIndexOf('role="tab"')), source.lastIndexOf('role="tab"'));
    expect(wrapper).toMatch(/onauxclick=\{\(e\) => \{\s*if \(e\.button !== 1\) return;\s*e\.preventDefault\(\);\s*actions\.run\(group\.id, "close", key\);/);
  });

  it("closes on a middle click and moves and closes tabs from the keyboard", () => {
    expect(source).toContain("onauxclick=");
    expect(source).toContain("if (e.button !== 1) return;");
    expect(source).toMatch(/event\.key === "Delete"[^{]*\{\s*event\.preventDefault\(\);\s*actions\.run\(group\.id, "close", key\);/);
    expect(source).toContain('event.altKey && event.shiftKey && (event.key === "ArrowLeft" || event.key === "ArrowRight")');
  });
});

describe("EditorTabMenu", () => {
  it("draws items, choices, hints and separators", () => {
    const { body } = render(EditorTabMenu, {
      props: {
        items: [
          { id: "close", label: "Close" },
          { id: "pin", label: "Pin", disabled: true, separatorBefore: true, hint: "why" },
          { id: "x", label: "a.ts", checked: true },
        ],
        anchor: { kind: "point", x: 0, y: 0 },
        label: "Tab actions",
        onAction: () => {},
        onClose: () => {},
      },
    });
    expect(body.match(/role="menuitem"/g)).toHaveLength(2);
    expect(body).toMatch(/role="menuitemradio" aria-checked="true"/);
    expect(body.match(/role="separator"/g)).toHaveLength(1);
    expect(body).toMatch(/data-editor-tab-action="pin"[^>]*disabled/);
    expect(body).toContain("why");
  });
});
