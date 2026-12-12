import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";

const triggerSource = readFileSync(new URL("./PaneResizeMenu.svelte", import.meta.url), "utf8");
const popoverSource = readFileSync(new URL("./PaneResizePopover.svelte", import.meta.url), "utf8");

describe("PaneResizeMenu", () => {
  it("compiles trigger and popover cleanly with zero warnings", () => {
    const trigger = compile(triggerSource, { generate: "client", filename: "PaneResizeMenu.svelte" });
    expect(trigger.warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
    const popover = compile(popoverSource, { generate: "client", filename: "PaneResizePopover.svelte" });
    expect(popover.warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
  });

  it("exposes accessible menu semantics, portal/popover exit contract, and >= 24px targets", () => {
    expect(triggerSource).toContain('aria-haspopup="menu"');
    expect(triggerSource).toContain("aria-expanded={open}");
    expect(triggerSource).toContain("gp-icon-btn");
    expect(triggerSource).toContain("restoreFocusTo");

    expect(popoverSource).toContain('role="menu"');
    expect(popoverSource).toContain('role="menuitem"');
    expect(popoverSource).toContain('use:portal={"body"}');
    expect(popoverSource).toContain("use:popover={menuPopover}");
    expect(popoverSource).toContain("out:popoverExit");
    expect(popoverSource).toContain("gp-menu-item min-h-6");
    expect(popoverSource).toContain("Smaller");
    expect(popoverSource).toContain("Larger");
  });

  it("is mounted in all nine resizable pane components while keeping existing separators intact", () => {
    const nineComponents = [
      "./Sidebar.svelte",
      "./TerminalDock.svelte",
      "./TerminalPanel.svelte",
      "./CommitDetails.svelte",
      "./DiffFileRail.svelte",
      "./files/FileTreeColumn.svelte",
      "./files/HtmlPreviewViewer.svelte",
      "./files/SvgPreviewViewer.svelte",
      "./mavi/MaviView.svelte",
    ];
    for (const rel of nineComponents) {
      const content = readFileSync(new URL(rel, import.meta.url), "utf8");
      expect(content, `${rel} should mount PaneResizeMenu`).toContain("<PaneResizeMenu");
      // The two previews share one split pane, which owns their separator.
      const separatorOwner = content.includes("<PreviewSplitPane")
        ? readFileSync(new URL("./files/PreviewSplitPane.svelte", import.meta.url), "utf8")
        : content;
      expect(separatorOwner, `${rel} should preserve role="separator"`).toContain('role="separator"');
    }
  });
});
