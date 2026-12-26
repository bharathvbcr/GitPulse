// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import FileHistoryMenu from "./FileHistoryMenu.svelte";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "FileHistoryMenu.svelte"),
  "utf8",
);

describe("FileHistoryMenu", () => {
  it("renders the history toggle button for a file", () => {
    const { body } = render(FileHistoryMenu, {
      props: { repoPath: "/r/a", path: "src/app.ts" },
    });
    expect(body).toContain("data-file-history-toggle");
    expect(body).toContain("History");
  });

  it("exposes a per-commit restore action wired through restoreFileFromCommitAction", () => {
    expect(source).toContain('import { restoreFileFromCommitAction } from "../../branches/commitActions"');
    expect(source).toContain("function restoreAt(commitId: string)");
    expect(source).toContain("restoreFileFromCommitAction(commitId, path, false)");
    expect(source).toContain("data-file-history-restore={c.id}");
    expect(source).toContain('title="Restore file at this commit"');
    expect(source).toContain('aria-label="Restore {name} at {c.id.slice(0, 7)}"');
  });

  it("opens a commit at the name the file had in it, and restores only under the present name", () => {
    expect(source).toContain("onclick={() => openChange(c.id, c.path)}");
    expect(source).toContain("Renamed from {c.renamedFrom}");
    const restore = source.indexOf("data-file-history-restore=");
    expect(source.lastIndexOf("{#if c.path === path}", restore)).toBeGreaterThan(source.indexOf("Renamed from {c.renamedFrom}"));
  });

  it("preserves keyboard arrow navigation across commit rows", () => {
    expect(source).toContain('button[data-file-history-commit]');
    expect(source).toContain("group-hover/row:opacity-100 group-focus-within/row:opacity-100");
  });
});
