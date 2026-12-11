import { describe, expect, it } from "vitest";
import type { CollisionItem, EntityCollisionVerdict, FileClaim } from "../insights/types";
import {
  claimOwnersForItem,
  collisionVerdictBadge,
  formatCollisionBreakdown,
  formatContendedLines,
  summarizeCollisionVerdicts,
} from "./collisionPresentation";

function item(path: string, entity?: EntityCollisionVerdict): CollisionItem {
  return {
    path,
    worktrees: [
      { path: "/repo/.claude/worktrees/lane-a", branch: "feat/a", agent_kind: "claude-code" },
      { path: "/repo/.codex/worktrees/lane-b", branch: "feat/b", agent_kind: "codex" },
    ],
    ...(entity ? { entity } : {}),
  };
}

describe("collisionPresentation", () => {
  it("formats contended line intervals cleanly", () => {
    expect(formatContendedLines([[918, 934]])).toBe("918-934");
    expect(formatContendedLines([[42, 42], [50, 55]])).toBe("42, 50-55");
    expect(formatContendedLines([])).toBe("");
  });

  it("maps each EntityCollisionKind to its compact badge and tone", () => {
    expect(
      collisionVerdictBadge({
        path: "a.rs",
        kind: "shared_symbol",
        reason: "shares classify_parties",
        shared_symbols: ["classify_parties"],
      }),
    ).toEqual({
      label: "Shared symbol: classify_parties",
      tone: "danger",
      title: "shares classify_parties",
    });

    expect(
      collisionVerdictBadge({
        path: "WorkView.svelte",
        kind: "contended_line",
        reason: "edits touch at line 918",
        shared_symbols: [],
        contended_lines: [[918, 934]],
      }),
    ).toEqual({
      label: "Contended line: 918-934",
      tone: "warn",
      title: "edits touch at line 918",
    });

    expect(
      collisionVerdictBadge({
        path: "b.rs",
        kind: "disjoint_symbols",
        reason: "no shared symbol seen",
        shared_symbols: [],
      }),
    ).toEqual({
      label: "Disjoint symbols",
      tone: "neutral",
      title: "no shared symbol seen",
    });

    expect(
      collisionVerdictBadge({
        path: "c.rs",
        kind: "file_level",
        reason: "diverged HEAD across worktrees (abc1234 vs def5678)",
        shared_symbols: [],
      }),
    ).toEqual({
      label: "File level: diverged HEAD",
      tone: "neutral",
      title: "diverged HEAD across worktrees (abc1234 vs def5678)",
    });

    expect(
      collisionVerdictBadge({
        path: "d.rs",
        kind: "file_level",
        reason: "DevMap store unavailable",
        shared_symbols: [],
      }),
    ).toEqual({
      label: "File level",
      tone: "neutral",
      title: "DevMap store unavailable",
    });
  });

  it("matches and deduplicates active file_claims owners per item", () => {
    const claims: FileClaim[] = [
      { source: "observed", path: "a.rs", worktree: "/repo/.claude/worktrees/lane-a", session_id: "s1", ts_ms: 1 },
      { source: "declared", path: "a.rs", worktree: "/repo/.claude/worktrees/lane-a", run_id: "run-1", ts_ms: 2 },
      { source: "declared", path: "a.rs", worktree: "/repo/other", run_id: "run-2", ts_ms: 3 },
      { source: "observed", path: "unrelated.rs", worktree: "/repo/.codex/worktrees/lane-b", session_id: "s2", ts_ms: 4 },
    ];
    expect(claimOwnersForItem(item("a.rs"), claims)).toEqual(["claude-code", "run-2"]);
  });

  it("summarizes confirmed symbol conflicts vs file-level notices", () => {
    const items = [
      item("a.rs"),
      item("b.rs"),
      item("c.rs"),
      item("d.rs"),
    ];
    const verdicts: Record<string, EntityCollisionVerdict> = {
      "a.rs": { path: "a.rs", kind: "shared_symbol", reason: "shared", shared_symbols: ["foo"] },
      "b.rs": { path: "b.rs", kind: "contended_line", reason: "touch", shared_symbols: [], contended_lines: [[1, 3]] },
      "c.rs": { path: "c.rs", kind: "file_level", reason: "diverged HEAD", shared_symbols: [] },
    };
    const breakdown = summarizeCollisionVerdicts(items, verdicts);
    expect(breakdown).toEqual({
      sharedSymbol: 1,
      contendedLine: 1,
      disjointSymbols: 0,
      fileLevel: 2,
    });
    expect(formatCollisionBreakdown(breakdown)).toBe(
      "1 shared symbol, 1 contended line, 2 file-level notices",
    );
  });
});
