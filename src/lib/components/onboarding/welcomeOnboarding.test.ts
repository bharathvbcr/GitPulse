import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import WelcomeOnboardingCard from "./WelcomeOnboardingCard.svelte";
import {
  firstLiveTrustedFolder,
  groupDiscoveredReposByParent,
  isInsideTrustedFolder,
  parentDirectoryOf,
} from "./welcomeOnboarding";
import type { ImportedRepoEntry } from "../../settings/platformOps";
import type { FolderList } from "../../repos/trustedFolders";

const cardSource = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "WelcomeOnboardingCard.svelte"),
  "utf8",
);

describe("welcomeOnboarding helpers", () => {
  it("extracts parent directories for POSIX and Windows paths while rejecting roots", () => {
    expect(parentDirectoryOf("/Users/dev/code/waylode")).toBe("/Users/dev/code");
    expect(parentDirectoryOf("/Users/dev/code/waylode/")).toBe("/Users/dev/code");
    expect(parentDirectoryOf("C:\\Users\\dev\\code\\waylode")).toBe("C:\\Users\\dev\\code");
    expect(parentDirectoryOf("C:\\Users\\dev\\code\\waylode\\")).toBe("C:\\Users\\dev\\code");
    expect(parentDirectoryOf("/")).toBeNull();
    expect(parentDirectoryOf("/solo")).toBeNull();
    expect(parentDirectoryOf("C:\\solo")).toBeNull();
  });

  it("groups existing discovered repositories by shared parent directory and merges sources", () => {
    const entries: ImportedRepoEntry[] = [
      { path: "/Users/dev/code/alpha", name: "alpha", source: "vscode", group: null, exists: true },
      { path: "/Users/dev/code/alpha", name: "alpha", source: "cursor", group: "core", exists: true },
      { path: "/Users/dev/code/beta", name: "beta", source: "gitkraken", group: null, exists: true },
      { path: "/Users/dev/work/gamma", name: "gamma", source: "cursor", group: null, exists: true },
      { path: "/Users/dev/code/missing", name: "missing", source: "vscode", group: null, exists: false },
    ];

    const groups = groupDiscoveredReposByParent(entries);
    expect(groups).toHaveLength(2);
    expect(groups[0].parentDir).toBe("/Users/dev/code");
    expect(groups[0].parentLabel).toBe("code");
    expect(groups[0].repos).toEqual([
      { path: "/Users/dev/code/alpha", name: "alpha", sources: ["vscode", "cursor"], group: "core" },
      { path: "/Users/dev/code/beta", name: "beta", sources: ["gitkraken"], group: null },
    ]);
    expect(groups[1].parentDir).toBe("/Users/dev/work");
    expect(groups[1].repos.map((r) => r.name)).toEqual(["gamma"]);
  });

  it("deduplicates Windows paths case-insensitively across slashes", () => {
    const entries: ImportedRepoEntry[] = [
      { path: "C:\\Users\\Dev\\Code\\App", name: "App", source: "vscode", group: null, exists: true },
      { path: "c:\\users\\dev\\code\\app\\", name: "App", source: "cursor", group: null, exists: true },
    ];
    const groups = groupDiscoveredReposByParent(entries);
    expect(groups).toHaveLength(1);
    expect(groups[0].repos).toHaveLength(1);
    expect(groups[0].repos[0].sources).toEqual(["vscode", "cursor"]);
  });

  it("selects the first live trusted folder and detects paths inside it", () => {
    const list: FolderList = {
      folders: [
        { folder: "/Users/dev/stale", granted_by: "desktop", live: false },
        { folder: "/Users/dev/code", granted_by: "desktop", live: true },
        { folder: "C:\\Users\\dev\\repos", granted_by: "desktop", live: true },
      ],
      truncated: false,
      unreadable: 0,
    };

    expect(firstLiveTrustedFolder(list)).toBe("/Users/dev/code");
    expect(isInsideTrustedFolder("/Users/dev/code", list)).toBe(true);
    expect(isInsideTrustedFolder("/Users/dev/code/waylode", list)).toBe(true);
    expect(isInsideTrustedFolder("/Users/dev/code2/waylode", list)).toBe(false);
    expect(isInsideTrustedFolder("/Users/dev/stale/waylode", list)).toBe(false);
    expect(isInsideTrustedFolder("c:\\users\\dev\\repos\\my-app", list)).toBe(true);
    expect(firstLiveTrustedFolder({ folders: [], truncated: false, unreadable: 0 })).toBeNull();
  });
});

describe("WelcomeOnboardingCard", () => {
  it("renders step 1 with on-demand scan, manual open/clone actions, and one-click dismiss", () => {
    const { body } = render(WelcomeOnboardingCard, {
      props: {
        onOpenRepo: () => {},
        onPickRepo: () => {},
        onCloneRepo: () => {},
        onDismiss: () => {},
      },
    });
    expect(body).toContain("welcome-onboarding-card");
    expect(body).toContain("Welcome to Waylode");
    expect(body).toContain("onboarding-scan-btn");
    expect(body).toContain("onboarding-dismiss-btn");
    expect(body).toContain("Open repository");
    expect(body).toContain("Clone repository");
  });

  it("uses on-demand workspace import preview and Rust-confirmed trusted folder grants", () => {
    expect(cardSource).toContain("previewWorkspaceImport()");
    expect(cardSource).toContain('invoke<FolderPreview>("cmd_inspect_trusted_folder"');
    expect(cardSource).toContain('invoke<boolean>("cmd_grant_trusted_folder"');
    expect(cardSource).toContain("FOLDER_NOT_CONFIRMED");
  });
});
