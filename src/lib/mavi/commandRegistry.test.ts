import { beforeEach, describe, expect, it, vi } from "vitest";
import type { MaviCommandEntry } from "./types";

const listCommandsMock = vi.fn();

vi.mock("./client", () => ({
  maviClient: {
    listCommands: (...args: unknown[]) => listCommandsMock(...args),
  },
}));

import {
  invalidateMaviCommands,
  loadMaviCommands,
  mergeLiveSessionCommands,
  peekMaviCommands,
} from "./commandRegistry";

describe("mergeLiveSessionCommands", () => {
  it("merges live slash_commands, skills, and agents while deduplicating by command", () => {
    const base: MaviCommandEntry[] = [
      {
        id: "builtin:compact",
        command: "/compact",
        label: "Compact",
        description: "Compact conversation history",
        category: "agent",
        source: "Agent",
        kind: "native",
      },
      {
        id: "waylode:audit",
        command: "/audit",
        label: "Audit",
        description: "Bundled Waylode audit skill",
        category: "skills",
        source: "Waylode",
        argumentHint: "<target>",
        kind: "native",
      },
    ];

    const merged = mergeLiveSessionCommands(base, {
      slashCommands: ["/compact", "cost", "/custom-cmd"],
      skills: ["audit", "deploy"],
      agents: ["reviewer"],
    });

    const byCmd = new Map(merged.map((c) => [c.command, c]));
    expect(byCmd.get("/audit")?.source).toBe("Waylode");
    expect(byCmd.get("/compact")?.source).toBe("Agent");
    expect(byCmd.get("/cost")?.source).toBe("Session");
    expect(byCmd.get("/cost")?.category).toBe("agent");
    expect(byCmd.get("/custom-cmd")?.source).toBe("Session");
    expect(byCmd.get("/deploy")?.category).toBe("skills");
    expect(byCmd.get("/deploy")?.source).toBe("Session");
    expect(byCmd.get("/reviewer")?.category).toBe("agent");
    expect(byCmd.get("/reviewer")?.source).toBe("Session");
    // Built-in Mavi UI actions are preserved as well
    expect(byCmd.get("/clear")?.kind).toBe("action");
  });
});

describe("loadMaviCommands", () => {
  beforeEach(() => {
    listCommandsMock.mockReset();
    invalidateMaviCommands();
  });

  it("caches per-target results and refreshes after invalidation", async () => {
    listCommandsMock.mockResolvedValue([
      {
        id: "workspace:inspect-ssh",
        command: "/inspect-ssh",
        label: "Inspect Ssh",
        description: "Inspect remote SSH environment",
        category: "skills",
        source: "Workspace",
        argumentHint: "[host]",
        kind: "native",
      },
    ]);

    const target = { kind: "local" as const, root: "/repo/a" };
    const first = await loadMaviCommands(target);
    const second = await loadMaviCommands(target);
    expect(first).toHaveLength(1);
    expect(second).toBe(first);
    expect(listCommandsMock).toHaveBeenCalledTimes(1);
    expect(listCommandsMock).toHaveBeenCalledWith({ repoPath: "/repo/a" });
    expect(peekMaviCommands(target)).toBe(first);

    invalidateMaviCommands(target);
    expect(peekMaviCommands(target)).toBeNull();
    await loadMaviCommands(target);
    expect(listCommandsMock).toHaveBeenCalledTimes(2);
  });

  it("falls back to static built-in commands if the backend call fails", async () => {
    listCommandsMock.mockRejectedValueOnce(new Error("ipc unavailable"));
    const fallback = await loadMaviCommands({ kind: "ssh", host: "gpu", dir: "~/app" });
    expect(listCommandsMock).toHaveBeenCalledWith({ host: "gpu", dir: "~/app" });
    expect(fallback.some((c) => c.command === "/compact" && c.kind === "native")).toBe(true);
    expect(fallback.some((c) => c.command === "/clear" && c.kind === "action")).toBe(true);
  });
});
