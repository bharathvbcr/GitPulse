// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import TrustedFoldersSetting from "./TrustedFoldersSetting.svelte";
import { folderRemovedMessage, folderSource } from "../repos/trustedFolders";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "TrustedFoldersSetting.svelte"),
  "utf8",
);

describe("TrustedFoldersSetting", () => {
  it("does not claim there are no trusted folders before the list has loaded", () => {
    // Server rendering never runs the load effect, which is exactly the
    // state before the first answer (and the state after a failed one).
    const { body } = render(TrustedFoldersSetting, { props: { active: true } });
    expect(body).toContain("trusted-folders-loading");
    expect(body).not.toContain("trusted-folders-empty");
    expect(body).not.toContain("No trusted folders.");
  });

  it("keeps a failed load apart from the add and remove message, and never as an empty list", () => {
    expect(source).toContain('loadState = "failed"');
    expect(source).toContain("trusted-folders-load-error");
    expect(source).toContain('loadState = "loaded"');
    // The empty state is reachable only inside the loaded branch.
    expect(source).toMatch(/\{:else\}[\s\S]*\{#if folders\.length === 0\}/);
  });

  it("treats a closed confirmation as an answer, not a red error", () => {
    expect(source).toContain('invoke<boolean>("cmd_grant_trusted_folder"');
    expect(source).toContain("FOLDER_NOT_CONFIRMED");
    // failed stays false on that path, so the message renders as role=status.
    expect(source).toContain('role={failed ? "alert" : "status"}');
  });

  it("states a refused folder once, as the backend wrote it", () => {
    expect(source).toContain("refusedFolderMessage(preview.path, preview.refused)");
    expect(source).not.toContain("cannot be a trusted folder");
  });

  it("names the row action for a screen reader and says what a replaced folder needs", () => {
    expect(source).toContain("aria-label={`Remove ${folder.folder}`}");
    expect(source).not.toContain("Stop trusting");
    expect(source).toContain("FOLDER_NOT_LIVE_NOTE");
  });
});

describe("trusted folder copy", () => {
  it("names the consequence of removal as the backend defines it", () => {
    const text = folderRemovedMessage("/work");
    expect(text).toContain("/work");
    expect(text).toContain("something else admits them");
  });

  it("gives each way a folder was trusted its own words", () => {
    const words = new Set(["desktop", "cli", "cli_scripted", "unknown"].map(folderSource));
    expect(words.size).toBe(4);
  });
});
