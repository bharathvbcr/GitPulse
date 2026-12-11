import { describe, expect, it } from "vitest";
import {
  collisionKindLabel,
  computeChangeFingerprint,
  detectCollisionInsights,
  formatContendedLines,
  normalizeRelativePath,
  severityForKind,
  type FingerprintAgentInput,
  type LiveModifiedFile,
} from "./changeFingerprint";
import { snapshot as makeSnapshot } from "./__tests__/fixtures";
import type { PlaneProbe } from "./plane";

const PATH_OPTS = { caseInsensitive: false };

function file(path: string, overrides: Partial<LiveModifiedFile> = {}): LiveModifiedFile {
  return {
    path,
    status: "M",
    added: null,
    removed: null,
    artifact: false,
    source: "hook",
    touchCount: 1,
    lastTouchedAt: 1000,
    ...overrides,
  };
}

function agent(overrides: Partial<FingerprintAgentInput> & { id: string; files?: LiveModifiedFile[] }): FingerprintAgentInput {
  const files = overrides.files ?? [];
  return {
    id: overrides.id,
    label: overrides.label ?? overrides.id,
    repoPath: overrides.repoPath ?? "/repo/app",
    repoLabel: overrides.repoLabel ?? "app",
    worktreePath: overrides.worktreePath ?? `/repo/app/.claude/worktrees/${overrides.id}`,
    branch: overrides.branch ?? `agent/${overrides.id}`,
    kind: overrides.kind ?? "claude",
    files,
    fingerprint: overrides.fingerprint ?? computeChangeFingerprint(files),
  };
}

describe("computeChangeFingerprint", () => {
  it("returns fp-empty when no code files exist or only plan artifacts are present", () => {
    const empty = computeChangeFingerprint([]);
    expect(empty.digest).toBe("fp-empty");
    expect(empty.delta).toBe("empty");
    expect(empty.fileCount).toBe(0);

    const artifactOnly = computeChangeFingerprint([file(".claude/plans/plan.md", { artifact: true })]);
    expect(artifactOnly.digest).toBe("fp-empty");
    expect(artifactOnly.fileCount).toBe(0);
  });

  it("is deterministic and order-invariant across path order and path separators", () => {
    const a = computeChangeFingerprint([
      file("src/b.ts", { added: 10, removed: 2 }),
      file("./src\\a.ts", { added: 4, removed: 1 }),
    ]);
    const b = computeChangeFingerprint([
      file("src/a.ts", { added: 4, removed: 1 }),
      file("src/b.ts", { added: 10, removed: 2 }),
    ]);

    expect(a.digest).toMatch(/^fp-[0-9a-f]{8}$/);
    expect(a.digest).toBe(b.digest);
    expect(a.pathDigest).toBe(b.pathDigest);
    expect(a.paths).toEqual(["src/a.ts", "src/b.ts"]);
    expect(a.totalAdded).toBe(14);
    expect(a.totalRemoved).toBe(3);
  });

  it("changes digest when churn or symbols change while preserving pathDigest", () => {
    const first = computeChangeFingerprint([file("src/auth.ts", { added: 5, removed: 1 })]);
    const second = computeChangeFingerprint([file("src/auth.ts", { added: 12, removed: 1 })], first.digest);

    expect(second.pathDigest).toBe(first.pathDigest);
    expect(second.digest).not.toBe(first.digest);
    expect(second.delta).toBe("changed");

    const steady = computeChangeFingerprint([file("src/auth.ts", { added: 12, removed: 1 })], second.digest);
    expect(steady.delta).toBe("steady");
  });

  it("normalizes relative paths consistently", () => {
    expect(normalizeRelativePath("  ./src\\lib//a.ts ")).toBe("src/lib/a.ts");
  });
});

describe("detectCollisionInsights", () => {
  it("surfaces real-time cross-worktree overlaps from agent fingerprints before a git snapshot runs", () => {
    const a = agent({
      id: "alpha",
      label: "Claude Alpha",
      worktreePath: "/repo/app/.claude/worktrees/alpha",
      files: [file("src/router.ts"), file("src/a-only.ts")],
    });
    const b = agent({
      id: "beta",
      label: "Codex Beta",
      kind: "codex",
      worktreePath: "/repo/app/.codex/worktrees/beta",
      files: [file("src/router.ts"), file("src/b-only.ts")],
    });

    const { collisions, coverage } = detectCollisionInsights([a, b], [], PATH_OPTS);
    expect(coverage.scanComplete).toBe(true);
    expect(collisions).toHaveLength(1);
    expect(collisions[0].path).toBe("src/router.ts");
    expect(collisions[0].kind).toBe("live_overlap");
    expect(collisions[0].severity).toBe("high");
    expect(collisions[0].source).toBe("fingerprint");
    expect(collisions[0].parties).toHaveLength(2);
    expect(collisions[0].parties.map((p) => p.label)).toEqual(["Claude Alpha", "Codex Beta"]);
  });

  it("classifies two live agents editing the same file in the same worktree as shared_worktree", () => {
    const sharedWt = "/repo/app/.claude/worktrees/shared";
    const a = agent({ id: "a", worktreePath: sharedWt, files: [file("src/index.ts")] });
    const b = agent({ id: "b", worktreePath: sharedWt, files: [file("src/index.ts")] });

    const { collisions } = detectCollisionInsights([a, b], [], PATH_OPTS);
    expect(collisions).toHaveLength(1);
    expect(collisions[0].kind).toBe("shared_worktree");
    expect(collisions[0].severity).toBe("high");
  });

  it("merges authoritative snapshot EntityCollisionVerdict with live fingerprint overlaps and ranks critical first", () => {
    const wtAlpha = "/repo/app/.claude/worktrees/alpha";
    const wtBeta = "/repo/app/.claude/worktrees/beta";
    const a = agent({
      id: "alpha",
      label: "Alpha",
      worktreePath: wtAlpha,
      files: [file("src/core.ts"), file("src/utils.ts")],
    });
    const b = agent({
      id: "beta",
      label: "Beta",
      worktreePath: wtBeta,
      files: [file("src/core.ts"), file("src/utils.ts")],
    });

    const snap = makeSnapshot({
      repo_path: "/repo/app",
      collisions: {
        ok: true,
        error: "",
        overlapping_files: 2,
        worktrees_involved: 2,
        scanned_worktrees: 3,
        unscanned_worktrees: 0,
        failed_worktrees: 0,
        truncated: false,
        shared_worktree_files: 0,
        shared_worktrees: [],
        sessions_ok: true,
        sessions_error: "",
        items: [
          {
            path: "src/utils.ts",
            worktrees: [
              { path: wtAlpha, branch: "agent/alpha", agent_kind: "claude" },
              { path: wtBeta, branch: "agent/beta", agent_kind: "claude" },
            ],
            entity: {
              path: "src/utils.ts",
              kind: "disjoint_symbols",
              reason: "Edits touch different helper functions.",
              shared_symbols: [],
            },
          },
          {
            path: "src/core.ts",
            worktrees: [
              { path: wtAlpha, branch: "agent/alpha", agent_kind: "claude" },
              { path: wtBeta, branch: "agent/beta", agent_kind: "claude" },
            ],
            entity: {
              path: "src/core.ts",
              kind: "shared_symbol",
              reason: "Both worktrees edit dispatchEvent.",
              shared_symbols: ["dispatchEvent"],
              contended_lines: [[42, 58]],
            },
          },
        ],
      },
    });

    const probe: PlaneProbe = {
      path: "/repo/app",
      label: "app",
      snapshot: snap,
      error: "",
      skipped: false,
      skipReason: "",
    };

    const { collisions, coverage } = detectCollisionInsights([a, b], [probe], PATH_OPTS);
    expect(coverage.scanComplete).toBe(true);
    expect(collisions).toHaveLength(2);
    // Critical shared_symbol sorts ahead of high/low
    expect(collisions[0].path).toBe("src/core.ts");
    expect(collisions[0].kind).toBe("shared_symbol");
    expect(collisions[0].severity).toBe("critical");
    expect(collisions[0].source).toBe("both");
    expect(collisions[0].sharedSymbols).toEqual(["dispatchEvent"]);
    expect(collisions[0].contendedLines).toEqual([[42, 58]]);
    expect(collisions[0].parties[0].fingerprint).toBe(a.fingerprint.digest);
  });

  it("reports incomplete scan coverage honestly when worktrees are unscanned or failed", () => {
    const snap = makeSnapshot({
      repo_path: "/repo/app",
      collisions: {
        ok: true,
        error: "",
        overlapping_files: 0,
        worktrees_involved: 0,
        scanned_worktrees: 2,
        unscanned_worktrees: 3,
        failed_worktrees: 1,
        truncated: true,
        shared_worktree_files: 0,
        shared_worktrees: [],
        sessions_ok: true,
        sessions_error: "",
        items: [],
      },
    });
    const probe: PlaneProbe = {
      path: "/repo/app",
      label: "app",
      snapshot: snap,
      error: "",
      skipped: false,
      skipReason: "",
    };

    const { collisions, coverage } = detectCollisionInsights([], [probe], PATH_OPTS);
    expect(collisions).toHaveLength(0);
    expect(coverage.scanComplete).toBe(false);
    expect(coverage.unscannedWorktrees).toBe(3);
    expect(coverage.failedWorktrees).toBe(1);
    expect(coverage.truncated).toBe(true);
  });

  it("exposes readable labels and line-range formatting", () => {
    expect(collisionKindLabel("shared_symbol")).toBe("Shared symbol");
    expect(collisionKindLabel("contended_line")).toBe("Contended lines");
    expect(collisionKindLabel("live_overlap")).toBe("Live edit overlap");
    expect(severityForKind("contended_line")).toBe("critical");
    expect(severityForKind("disjoint_symbols")).toBe("low");
    expect(formatContendedLines([[12, 12], [20, 28]])).toBe("L12, L20-28");
  });
});
