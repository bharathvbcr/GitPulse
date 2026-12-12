import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";

vi.mock("../ipc/invoke", () => ({
  invoke: vi.fn(async () => {
    throw new Error("not under test");
  }),
}));

import TrustedFoldersSetting from "./TrustedFoldersSetting.svelte";
import {
  FOLDER_NOT_CONFIRMED,
  FOLDER_NOT_LIVE_NOTE,
  folderListNotice,
  folderRemovedMessage,
  refusedFolderMessage,
} from "../repos/trustedFolders";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "TrustedFoldersSetting.svelte"),
  "utf8",
);

// `$effect` does not run under server rendering, so this is the panel before
// anything was read: the state a person sees while the first list is loading.
describe("trusted folders before the list has been read", () => {
  it("says it is loading and does not claim there are no trusted folders", () => {
    const { body } = render(TrustedFoldersSetting, { props: { active: true } });
    expect(body).toContain('data-testid="trusted-folders-loading"');
    expect(body).not.toContain('data-testid="trusted-folders-empty"');
    expect(body).not.toContain("No trusted folders.");
  });

  it("renders the empty answer only in the state that follows a successful read", () => {
    expect(source).toMatch(/loadState === "loading"/);
    expect(source).toMatch(/\{:else if loadState === "failed"\}[\s\S]*?trusted-folders-load-error/);
    // The empty line sits inside the loaded branch, and not when the list is incomplete.
    const loaded = source.slice(source.indexOf("{:else}\n    {#if listError}"));
    expect(loaded).toContain("trusted-folders-empty");
    expect(loaded).toMatch(/\{#if !notice\}[\s\S]*?trusted-folders-empty/);
  });

  it("keeps a list read earlier when a refresh fails, and marks it possibly out of date", () => {
    expect(source).toMatch(/if \(loadState !== "loaded"\) loadState = "failed"/);
    expect(source).toContain("This list may be out of date");
  });

  it("tracks the read error apart from the status of an add or a remove, so a success clears only its own", () => {
    expect(source).toMatch(/listError = null;\s*loadState = "loaded"/);
    expect(source).toMatch(/let listError/);
    const refresh = source.slice(
      source.indexOf("async function refresh()"),
      source.indexOf("$effect"),
    );
    expect(refresh).not.toMatch(/\bmessage =|\bfailed =/);
  });
});

describe("declining the native approval", () => {
  it("is a status line, not an alert, and leaves the list as it was", () => {
    expect(source).toContain('const granted = await invoke<boolean>("cmd_grant_trusted_folder"');
    expect(source).toMatch(
      /message = granted \? `Trusted \$\{preview\.path\}\.` : FOLDER_NOT_CONFIRMED;/,
    );
    // `failed` is what makes the line a role="alert"; the decline never sets it.
    const add = source.slice(
      source.indexOf("async function add()"),
      source.indexOf("async function remove"),
    );
    const afterGrant = add.slice(add.indexOf("const granted"));
    expect(afterGrant.slice(0, afterGrant.indexOf("catch"))).not.toContain("failed = true");
    expect(FOLDER_NOT_CONFIRMED).toBe("Not trusted: the approval was not confirmed.");
  });

  it("shows a refusal as the backend wrote it, with the clause once", () => {
    const refused =
      "the home folder, and every folder that contains it, cannot be a trusted folder";
    const text = refusedFolderMessage("/Users/x", refused);
    expect(text).toBe(`/Users/x: ${refused}.`);
    expect(text.match(/cannot be a trusted folder/g)).toHaveLength(1);
    expect(refusedFolderMessage("/Users/x", `${refused}.`)).toBe(text);
    expect(source).toContain("message = refusedFolderMessage(preview.path, preview.refused)");
  });
});

describe("a trusted-folder row", () => {
  it("explains a folder that trusts nothing, and says what to do", () => {
    expect(FOLDER_NOT_LIVE_NOTE).toMatch(/Missing or replaced: trusts nothing\./);
    expect(FOLDER_NOT_LIVE_NOTE).toMatch(/Remove it, and add the folder again/);
    expect(source).toContain(
      "folder.live ? folderSource(folder.granted_by) : FOLDER_NOT_LIVE_NOTE",
    );
    expect(source).not.toContain('replaced: trusts nothing"');
  });

  it("names its remove button with the words on it, so voice control and the accessible name agree", () => {
    expect(source).toContain("aria-label={`Remove ${folder.folder}`}");
    expect(source).not.toContain("Stop trusting ${folder.folder}`}");
  });

  it("says what removing a folder leaves", () => {
    expect(folderRemovedMessage("/code")).toBe(
      "Stopped trusting /code. Repositories inside it are trusted only if something else admits them.",
    );
  });
});

describe("a list that is not the whole store", () => {
  it("says so, and says nothing for a complete one", () => {
    expect(folderListNotice({ truncated: false, unreadable: 0 })).toBeNull();
    expect(folderListNotice({ truncated: false, unreadable: 1 })).toBe(
      "1 trusted-folder record is unreadable and trusts nothing.",
    );
    expect(folderListNotice({ truncated: false, unreadable: 3 })).toBe(
      "3 trusted-folder records are unreadable and trust nothing.",
    );
    expect(folderListNotice({ truncated: true, unreadable: 0 })).toBe(
      "List incomplete: more trust records exist than were read.",
    );
    expect(folderListNotice({ truncated: true, unreadable: 2 })).toContain("List incomplete");
    expect(source).toContain('data-testid="trusted-folders-incomplete"');
  });
});
