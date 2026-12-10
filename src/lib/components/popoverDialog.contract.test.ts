import { readdirSync, readFileSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const SRC = join(dirname(fileURLToPath(import.meta.url)), "..", "..");

function svelteFiles(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) return svelteFiles(path);
    return path.endsWith(".svelte") ? [path] : [];
  });
}

/** Opening tags that carry `use:portal` and `role="dialog"` on the same element. */
function portaledDialogTags(markup: string): string[] {
  const source = markup.replace(/<!--[\s\S]*?-->/g, (comment) => " ".repeat(comment.length));
  const tags: string[] = [];
  for (let at = source.indexOf("use:portal"); at >= 0; at = source.indexOf("use:portal", at + 1)) {
    const start = source.lastIndexOf("<", at);
    let depth = 0;
    let quote = "";
    let end = at;
    for (; end < source.length; end += 1) {
      const ch = source[end];
      if (quote) {
        if (ch === quote) quote = "";
        continue;
      }
      if (depth === 0 && (ch === '"' || ch === "'")) {
        quote = ch;
        continue;
      }
      if (ch === "{") depth += 1;
      else if (ch === "}") depth -= 1;
      else if (ch === ">" && depth === 0) break;
    }
    const tag = source.slice(start, end + 1);
    if (/\brole="dialog"/.test(tag)) tags.push(tag);
  }
  return tags;
}

describe("portaled role=dialog surfaces go through Dialog or PopoverDialog", () => {
  /** Shared dialog shells allowed to render raw portaled `role="dialog"` elements. */
  const SHELLS = new Set([
    "lib/components/Dialog.svelte",
    "lib/components/PopoverDialog.svelte",
  ]);

  /**
   * Pre-existing portaled `role="dialog"` elements outside the 9 migrated popovers.
   * No new entry should be added here; new dialog popovers must use `<PopoverDialog>`.
   */
  const GRANDFATHERED: Record<string, { tag: RegExp; why: string }> = {
    "lib/components/CrashReportDialog.svelte": {
      tag: /aria-modal="true"/,
      why: "modal crash report dialog (not a non-modal popover)",
    },
    "lib/components/MergeBranchDialog.svelte": {
      tag: /aria-modal="true"/,
      why: "modal merge branch dialog (not a non-modal popover)",
    },
    "lib/components/AgentCommitMenu.svelte": {
      tag: /data-agent-commit-panel/,
      why: "pre-existing portaled agent commit panel pinned by AgentCommitMenu.test.ts",
    },
    "lib/components/HostLoadSegment.svelte": {
      tag: /data-host-load-panel/,
      why: "pre-existing portaled host load panel with custom focus and HostLoadSegment.test.ts",
    },
    "lib/components/TerminalPanel.svelte": {
      tag: /id="terminal-launcher-menu"/,
      why: "search+listbox session type launcher with custom keyboard navigation",
    },
  };

  const found = svelteFiles(SRC).flatMap((file) => {
    const rel = relative(SRC, file).replaceAll("\\", "/");
    return portaledDialogTags(readFileSync(file, "utf8")).map((tag) => ({ rel, tag }));
  });

  it("sees PopoverDialog.svelte as the shared portaled non-modal dialog shell", () => {
    expect(found.some(({ rel }) => rel === "lib/components/PopoverDialog.svelte")).toBe(true);
  });

  it("forbids any raw portaled role=dialog outside Dialog.svelte, PopoverDialog.svelte, and grandfathered surfaces", () => {
    const violations = found
      .filter(({ rel, tag }) => !SHELLS.has(rel) && !GRANDFATHERED[rel]?.tag.test(tag))
      .map(({ rel, tag }) => `${rel}: ${tag.slice(0, 120).replace(/\s+/g, " ")}`);
    expect(violations).toEqual([]);
  });

  it("keeps the grandfathered list tight so removed entries are pruned", () => {
    for (const [rel, rule] of Object.entries(GRANDFATHERED)) {
      const matched = found.some((entry) => entry.rel === rel && rule.tag.test(entry.tag));
      expect(matched, `${rel} (${rule.why}) no longer needs an exception`).toBe(true);
    }
  });
});
