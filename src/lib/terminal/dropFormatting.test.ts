// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  formatAgentReference,
  formatDroppedPathsForSession,
  posixShellQuote,
  relativeToRepo,
  shellQuoting,
  windowsShellQuote,
} from "./dropFormatting";

describe("dropFormatting", () => {
  it("quotes shell metacharacters, spaces, quotes, and leading dashes safely", () => {
    expect(posixShellQuote("src/lib/main.ts")).toBe("src/lib/main.ts");
    expect(posixShellQuote("/tmp/capture-1.png")).toBe("/tmp/capture-1.png");
    expect(posixShellQuote("my folder/file (1).ts")).toBe("'my folder/file (1).ts'");
    expect(posixShellQuote("it's/a$test.sh")).toBe("'it'\\''s/a$test.sh'");
    expect(posixShellQuote("-rf")).toBe("'-rf'");
    expect(posixShellQuote("")).toBe("''");
    expect(posixShellQuote("a\0b.txt")).toBe("ab.txt");
  });

  it("computes repository-relative paths only when inside the repository root", () => {
    expect(relativeToRepo("/repo/root/src/app.ts", "/repo/root")).toBe("src/app.ts");
    expect(relativeToRepo("/repo/root/src/app.ts", "/repo/root/")).toBe("src/app.ts");
    expect(relativeToRepo("/repo/root", "/repo/root")).toBe(".");
    expect(relativeToRepo("/repo/root-other/src/app.ts", "/repo/root")).toBeNull();
    expect(relativeToRepo("/tmp/screenshot.png", "/repo/root")).toBeNull();
    expect(relativeToRepo("src/nested/file.rs", "/repo/root")).toBe("src/nested/file.rs");
    expect(relativeToRepo("../outside.rs", "/repo/root")).toBeNull();
    expect(relativeToRepo("/repo/root/src/../../etc/passwd", "/repo/root")).toBeNull();
    expect(relativeToRepo("/repo/root/src/../lib/ok.ts", "/repo/root")).toBe("lib/ok.ts");
    expect(relativeToRepo("src/../../etc/passwd", "/repo/root")).toBeNull();
  });

  it("formats @path references with optional line spans for Claude Code and Antigravity", () => {
    expect(formatAgentReference("/repo/src/index.ts", "/repo")).toBe("@src/index.ts");
    expect(formatAgentReference("/tmp/shot.png", "/repo")).toBe("@/tmp/shot.png");
    expect(
      formatAgentReference("/repo/src/index.ts", "/repo", { startLine: 12, endLine: 28 }),
    ).toBe("@src/index.ts#L12-L28");
    expect(formatAgentReference("/repo/src/index.ts", "/repo", { startLine: 7, endLine: 7 })).toBe(
      "@src/index.ts#L7",
    );
    expect(formatAgentReference("/repo/docs/My Plan.md", "/repo")).toBe('@"docs/My Plan.md"');
  });

  it("formats dropped file lists differently for coding agents vs interactive shells", () => {
    const files = ["/repo/src/a.ts", "/repo/docs/Read Me.md", "/tmp/ext's.png"];
    expect(formatDroppedPathsForSession(files, { launcher: "claude", repoPath: "/repo" })).toBe(
      '@src/a.ts @"docs/Read Me.md" @"/tmp/ext\'s.png" ',
    );
    expect(formatDroppedPathsForSession(files, { launcher: "agy", repoPath: "/repo" })).toBe(
      '@src/a.ts @"docs/Read Me.md" @"/tmp/ext\'s.png" ',
    );
    expect(formatDroppedPathsForSession(files, { launcher: "shell", repoPath: "/repo" })).toBe(
      "src/a.ts 'docs/Read Me.md' '/tmp/ext'\\''s.png' ",
    );
    expect(formatDroppedPathsForSession([], { launcher: "claude", repoPath: "/repo" })).toBe("");
  });

  it("shortens a path against the folder the session is in, and leaves the rest absolute", () => {
    const at = (cwd: string) =>
      formatDroppedPathsForSession(["/repo/src/a.ts"], { launcher: "shell", repoPath: "/repo", cwd });
    expect(at("/repo/src")).toBe("a.ts ");
    // A shell that never says where it is may be anywhere.
    expect(formatDroppedPathsForSession(["/repo/src/a.ts"], { launcher: "shell", repoPath: "/repo", cwd: null })).toBe("/repo/src/a.ts ");
    // `src/a.ts` typed in /repo/docs named a file that is not there.
    expect(at("/repo/docs")).toBe("/repo/src/a.ts ");
    expect(formatDroppedPathsForSession(["/repo/src/a.ts"], { launcher: "claude", repoPath: "/repo", cwd: "/repo/docs" })).toBe(
      "@/repo/src/a.ts ",
    );
  });

  it("matches a Windows or composed-differently path to its repository", () => {
    expect(relativeToRepo("C:\\Work\\App\\src\\a.ts", "\\\\?\\c:\\work\\app", true)).toBe("src/a.ts");
    expect(relativeToRepo("\\\\srv\\share\\app\\a.ts", "\\\\?\\UNC\\srv\\share\\app", true)).toBe("a.ts");
    expect(relativeToRepo("/Users/x/cafe\u0301/A.ts", "/users/x/caf\u00e9", true)).toBe("A.ts");
    expect(relativeToRepo("/Repo/a.ts", "/repo", false)).toBeNull();
  });

  it("keeps a backslash and outer spaces that are part of a POSIX name", () => {
    expect(relativeToRepo("/repo/odd\\name.ts", "/repo")).toBe("odd\\name.ts");
    expect(formatDroppedPathsForSession(["/repo/end "], { launcher: "shell", repoPath: "/repo" })).toBe("'end ' ");
  });

  it("quotes for a Windows shell", () => {
    expect(windowsShellQuote("C:\\a\\b.ts", "cmd")).toBe("C:\\a\\b.ts");
    expect(windowsShellQuote("src/a.ts", "cmd")).toBe("src\\a.ts");
    expect(windowsShellQuote("C:\\My Files\\b.ts", "cmd")).toBe('"C:\\My Files\\b.ts"');
    // Single quotes are ordinary characters to cmd, which would run what follows the `&`.
    expect(windowsShellQuote("$x&calc&.txt", "cmd")).toBe('"$x&calc&.txt"');
    expect(windowsShellQuote("C:\\$x's.ts", "powershell")).toBe("'C:\\$x''s.ts'");
    // PowerShell ends a quoted string at a curly quote as well.
    expect(windowsShellQuote("a\u201d;calc;\u201cb.txt", "powershell")).toBe("'a\u201d;calc;\u201cb.txt'");
    expect(windowsShellQuote("a\u2019;calc.txt", "powershell")).toBe("'a\u2019\u2019;calc.txt'");
    expect(windowsShellQuote("@splat.ps1", "powershell")).toBe("'@splat.ps1'");
    // cmd puts a variable's value there, which names another file.
    expect(windowsShellQuote("%USERNAME%.txt", "cmd")).toBeNull();
    expect(windowsShellQuote("100%.txt", "cmd")).toBe('"100%.txt"');
    expect(windowsShellQuote("%USERNAME%.txt", "powershell")).toBe("'%USERNAME%.txt'");
    const typed = (path: string) =>
      formatDroppedPathsForSession([path], { launcher: "shell", repoPath: "C:\\repo", cwd: null, windows: true, shell: "cmd.exe" });
    expect(typed("\\\\?\\C:\\repo\\a.ts")).toBe("C:\\repo\\a.ts ");
    expect(typed("\\\\?\\UNC\\srv\\share\\a.ts")).toBe("\\\\srv\\share\\a.ts ");
    // Not known which shell: what no quoting serves in both is refused.
    expect(windowsShellQuote("a b.txt", "windows-unknown")).toBe('"a b.txt"');
    expect(windowsShellQuote("$x&calc&.txt", "windows-unknown")).toBeNull();
    expect(shellQuoting("C:\\Windows\\system32\\cmd.exe", true)).toBe("cmd");
    expect(shellQuoting("pwsh", true)).toBe("powershell");
    expect(shellQuoting("C:\\Program Files\\Git\\bin\\bash.exe", true)).toBe("posix");
    expect(shellQuoting(null, true)).toBe("windows-unknown");
    expect(shellQuoting(null, false)).toBe("posix");
  });
});
