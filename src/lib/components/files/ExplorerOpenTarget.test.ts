import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import ExplorerOpenTarget from "@waylode/ui/components/files/ExplorerOpenTarget.svelte";
import type { SidebarFileOpenTarget } from "../../sidebar/layoutStore";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "../../../../packages/waylode-ui/src/components/files/ExplorerOpenTarget.svelte"), "utf8");
const read = (rel: string) => readFileSync(join(here, rel.endsWith(".svelte") ? (rel.startsWith("../") ? `../../../../packages/waylode-ui/src/components/${rel.slice(3)}` : `../../../../packages/waylode-ui/src/components/files/${rel}`) : rel), "utf8");

function html(props: { testidPrefix: string; targets: SidebarFileOpenTarget[] }): string {
  return render(ExplorerOpenTarget, { props }).body;
}

describe("ExplorerOpenTarget", () => {
  it("draws every target as a house segmented button, Auto included, with each host's testids", () => {
    const body = html({ testidPrefix: "sidebar-explorer", targets: ["auto", "code", "tab", "split"] });
    expect(body).toMatch(/class="gp-segmented[^"]*"[^>]*data-size="sm"[^>]*role="group"[^>]*aria-label="Open clicked files in"/);
    expect(body.match(/class="gp-seg-btn/g)?.length).toBe(4);
    for (const target of ["auto", "code", "tab", "split"]) {
      expect(body).toContain(`data-testid="sidebar-explorer-target-${target}"`);
    }
    // The dock without a Code view offers three.
    const dock = html({ testidPrefix: "terminal-explorer", targets: ["auto", "tab", "split"] });
    expect(dock.match(/class="gp-seg-btn/g)?.length).toBe(3);
    expect(dock).toContain('data-testid="terminal-explorer-target-split"');
    expect(dock).not.toContain("terminal-explorer-target-code");
  });

  it("presses exactly the stored target", () => {
    const body = html({ testidPrefix: "x", targets: ["auto", "code", "tab", "split"] });
    expect(body.match(/aria-pressed="true"/g)?.length).toBe(1);
    expect(body.match(/data-active="true"/g)?.length).toBe(1);
  });

  it("shares the row equally and gives labels way to icons only when the row is too narrow, never clipping one into its neighbour", () => {
    // Segments share the row; a label truncates as a backstop and goes
    // screen-reader-only on a narrow row, so the icon keeps an accessible name.
    expect(source).toContain('class="gp-seg-btn flex-1 min-w-0 justify-center');
    expect(source).toContain('<span class="truncate @max-[12rem]:sr-only">{LABELS[target]}</span>');
    expect(source).toContain("@min-[12rem]:@max-[19rem]:hidden");
    expect(source).toContain("@container");
    // One stored setting for every host.
    expect(source).toContain("sidebarNavStore.setOpenTarget(target)");
  });

  it("is the one open-target control: neither host hand-rolls its own", () => {
    const sidebarPane = read("../SidebarExplorerPane.svelte");
    const dock = read("../TerminalPanel.svelte");
    for (const host of [sidebarPane, dock]) {
      expect(host).not.toContain('aria-label="Open files in"');
      expect(host).not.toContain("setOpenTarget(");
      expect(host).toContain("openTarget={{");
    }
    expect(sidebarPane).toContain('testidPrefix: "sidebar-explorer"');
    expect(dock).toContain('testidPrefix: "terminal-explorer"');
  });
});
