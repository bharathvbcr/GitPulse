import { describe, expect, it } from "vitest";
import {
  activeTrustedWorkspaceFolder,
  coveringTrustedFolder,
  isNotAGitRepositoryError,
  isPathInsideFolder,
  previewCloneDestination,
  repoNameFromUrl,
  resolveDefaultWorkspaceFolder,
} from "./workspaceFolder";
import type { FolderListing } from "./trustedFolders";

describe("repoNameFromUrl", () => {
  it("extracts repository names matching GitWriter::clone_repo_with", () => {
    expect(repoNameFromUrl("https://github.com/waylode/starter-kit.git")).toBe("starter-kit");
    expect(repoNameFromUrl("https://github.com/waylode/starter-kit/")).toBe("starter-kit");
    expect(repoNameFromUrl("git@github.com:waylode/starter-kit.git")).toBe("starter-kit");
    expect(repoNameFromUrl("git@host:repo.git")).toBe("repo");
    expect(repoNameFromUrl("C:\\src\\my-repo\\")).toBe("my-repo");
    expect(repoNameFromUrl("\\\\server\\share\\gitpulse")).toBe("gitpulse");
    expect(repoNameFromUrl("")).toBe("repo");
    expect(repoNameFromUrl("   ")).toBe("repo");
  });
});

describe("previewCloneDestination", () => {
  it("appends the derived repository folder to the destination directory", () => {
    expect(
      previewCloneDestination("/Users/alex/Projects", "https://github.com/waylode/starter-kit.git"),
    ).toBe("/Users/alex/Projects/starter-kit");
    expect(
      previewCloneDestination("/Users/alex/Projects/", "git@github.com:waylode/app.git"),
    ).toBe("/Users/alex/Projects/app");
  });

  it("preserves Windows backslash separators", () => {
    expect(
      previewCloneDestination("C:\\Users\\alex\\Projects\\", "https://github.com/waylode/app.git"),
    ).toBe("C:\\Users\\alex\\Projects\\app");
  });

  it("returns base directory when URL is empty and null when targetDir is empty", () => {
    expect(previewCloneDestination("/Users/alex/Projects", "")).toBe("/Users/alex/Projects");
    expect(previewCloneDestination("", "https://github.com/waylode/app.git")).toBeNull();
  });
});

describe("isPathInsideFolder and coveringTrustedFolder", () => {
  it("matches component-wise without false prefix collisions", () => {
    expect(isPathInsideFolder("/Users/alex/Projects", "/Users/alex/Projects")).toBe(true);
    expect(isPathInsideFolder("/Users/alex/Projects/app", "/Users/alex/Projects")).toBe(true);
    expect(isPathInsideFolder("/Users/alex/Projects2/app", "/Users/alex/Projects")).toBe(false);
    expect(isPathInsideFolder("c:\\Users\\Alex\\Projects\\app", "C:\\Users\\Alex\\Projects")).toBe(
      true,
    );
  });

  it("ignores non-live trusted folders and picks the most specific live match", () => {
    const folders: FolderListing[] = [
      { folder: "/Users/alex/Projects", granted_by: "desktop", live: true },
      { folder: "/Users/alex/Projects/work", granted_by: "desktop", live: true },
      { folder: "/Users/alex/Dead", granted_by: "desktop", live: false },
    ];
    expect(coveringTrustedFolder("/Users/alex/Projects/work/app", folders)?.folder).toBe(
      "/Users/alex/Projects/work",
    );
    expect(coveringTrustedFolder("/Users/alex/Projects/other", folders)?.folder).toBe(
      "/Users/alex/Projects",
    );
    expect(coveringTrustedFolder("/Users/alex/Dead/app", folders)).toBeNull();
    expect(coveringTrustedFolder("/Users/alex/Other", folders)).toBeNull();
  });
});

describe("resolveDefaultWorkspaceFolder and activeTrustedWorkspaceFolder", () => {
  const liveFolders: FolderListing[] = [
    { folder: "/Users/alex/Dead", granted_by: "desktop", live: false },
    { folder: "/Users/alex/Projects", granted_by: "desktop", live: true },
  ];

  it("prefers stored preference when set, else falls back to first live trusted folder", () => {
    expect(resolveDefaultWorkspaceFolder("/Users/alex/Custom", liveFolders)).toBe(
      "/Users/alex/Custom",
    );
    expect(resolveDefaultWorkspaceFolder(null, liveFolders)).toBe("/Users/alex/Projects");
    expect(resolveDefaultWorkspaceFolder("", [])).toBeNull();
  });

  it("highlights stored preference in trusted banner only when covered by a live trusted folder", () => {
    expect(activeTrustedWorkspaceFolder("/Users/alex/Projects/team", liveFolders)).toBe(
      "/Users/alex/Projects/team",
    );
    expect(activeTrustedWorkspaceFolder("/Users/alex/Untrusted", liveFolders)).toBe(
      "/Users/alex/Projects",
    );
    expect(activeTrustedWorkspaceFolder("/Users/alex/Untrusted", [])).toBeNull();
  });
});

describe("isNotAGitRepositoryError", () => {
  it("matches exact backend validate_repo_path non-Git directory errors", () => {
    expect(isNotAGitRepositoryError(new Error("Not a Git repository: /Users/alex/Projects/new"))).toBe(
      true,
    );
    expect(isNotAGitRepositoryError("Not a Git repository: C:\\work\\scratch")).toBe(true);
    expect(isNotAGitRepositoryError({ kind: "unclassified", message: "Not a Git repository: /tmp/x" })).toBe(
      true,
    );
    expect(isNotAGitRepositoryError(new Error("not a git repository: /r/a"))).toBe(false);
    expect(isNotAGitRepositoryError(new Error("Cannot access path '/missing': No such file"))).toBe(
      false,
    );
  });
});
