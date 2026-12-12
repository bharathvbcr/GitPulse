import { describe, expect, it } from "vitest";
import { IpcError } from "../ipc/invoke";
import { classifyMaviLaunchError } from "./launchErrors";

describe("classifyMaviLaunchError", () => {
  it("classifies repository_trust_required from an IpcError instance and extracts detail.path", () => {
    const err = new IpcError("repository_trust_required", "Repository is not trusted.", {
      path: "/code/untrusted-repo",
    });
    expect(classifyMaviLaunchError(err, "/code/fallback")).toEqual({
      kind: "repository_trust_required",
      path: "/code/untrusted-repo",
      message: "Repository is not trusted.",
    });
  });

  it("classifies repository_trust_required from a wire payload and falls back to repoPath", () => {
    const wire = { kind: "repository_trust_required", message: "Trust required." };
    expect(classifyMaviLaunchError(wire, "/code/fallback")).toEqual({
      kind: "repository_trust_required",
      path: "/code/fallback",
      message: "Trust required.",
    });
  });

  it("classifies missing CLI errors from backend resolve() and ACP launch messages", () => {
    expect(
      classifyMaviLaunchError(new Error("Claude Code is not installed, or not on the PATH Waylode sees.")),
    ).toEqual({
      kind: "missing_cli",
      message: "Claude Code is not installed, or not on the PATH Waylode sees.",
    });

    expect(classifyMaviLaunchError("codex is not installed.")).toEqual({
      kind: "missing_cli",
      message: "codex is not installed.",
    });

    expect(classifyMaviLaunchError("Unknown custom launcher 'missing-acp'.")).toEqual({
      kind: "missing_cli",
      message: "Unknown custom launcher 'missing-acp'.",
    });
  });

  it("keeps other launch failures as plain errors", () => {
    expect(classifyMaviLaunchError(new Error("12 Mavi threads are already running. Stop one first."))).toEqual({
      kind: "plain",
      message: "12 Mavi threads are already running. Stop one first.",
    });
  });
});
