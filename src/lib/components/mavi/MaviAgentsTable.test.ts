import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviAgentsTable from "./MaviAgentsTable.svelte";
import type { MaviAgentRow } from "../../mavi/agentsRows";

const source = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "MaviAgentsTable.svelte"), "utf8");

const sampleRow = (overrides: Partial<MaviAgentRow> = {}): MaviAgentRow => ({
  key: "thread-spend",
  title: "Refactor spend ledger aggregation",
  where: "GitPulse / feature-spend",
  root: "/code/GitPulse",
  ssh: false,
  live: true,
  presence: "Working",
  status: "working",
  attention: "",
  needsAction: false,
  edited: 4,
  costUsd: 7.4,
  budget: {
    gate_active: true,
    daily_spent_usd: 14.2,
    daily_cap_usd: 20.0,
    session_spent_usd: 7.4,
    session_cap_usd: 10.0,
    exhausted: false,
    hook_available: true,
  },
  overlaps: [
    {
      path: "src-tauri/src/insights/spend.rs",
      worktrees: [
        { path: "/code/GitPulse", branch: "feature-spend", agent_kind: "claude" },
        { path: "/code/GitPulse-wt", branch: "feature-collision", agent_kind: "codex" },
      ],
      verdict: {
        path: "src-tauri/src/insights/spend.rs",
        kind: "shared_symbol",
        reason: "Both edits touch evaluate_breakers",
        shared_symbols: ["evaluate_breakers"],
      },
    },
    {
      path: "src-tauri/src/mavi/session.rs",
      worktrees: [
        { path: "/code/GitPulse", branch: "feature-spend", agent_kind: "claude" },
        { path: "/code/GitPulse-wt", branch: "feature-collision", agent_kind: "codex" },
      ],
      verdict: {
        path: "src-tauri/src/mavi/session.rs",
        kind: "disjoint_symbols",
        reason: "Edits touch different functions",
        shared_symbols: [],
      },
    },
  ],
  lastActivityAt: 100,
  ...overrides,
});

describe("MaviAgentsTable supervision UI", () => {
  it("renders inline spend utilization bar and clickable overlap badge in collapsed state", () => {
    const html = render(MaviAgentsTable, {
      props: {
        rows: [sampleRow()],
        columnVisible: () => true,
      },
    }).body;

    expect(html).toContain('data-testid="mavi-spend-bar"');
    expect(html).toContain("$7.40 / $10.00 cap");
    expect(html).toContain('data-testid="mavi-overlap-toggle"');
    expect(html).toContain("2 overlapping ▸");
    expect(html).not.toContain('data-testid="mavi-supervision-drawer"');
  });

  it("renders the two-panel Collision Radar and Pre-flight budget broker drawer when expanded", () => {
    const html = render(MaviAgentsTable, {
      props: {
        rows: [sampleRow()],
        columnVisible: () => true,
        initialExpandedKeys: ["thread-spend"],
      },
    }).body;

    expect(html).toContain("2 overlapping ▾");
    expect(html).toContain('data-testid="mavi-supervision-drawer"');
    expect(html).toContain("Collision Radar · Cross-worktree overlap");
    expect(html).toContain("feature-spend ↔ feature-collision");
    expect(html).toContain("src-tauri/src/insights/spend.rs");
    expect(html).toContain("Shared symbol: evaluate_breakers");
    expect(html).toContain("src-tauri/src/mavi/session.rs");
    expect(html).toContain("Disjoint symbols");
    expect(html).toContain("Pre-flight budget broker");
    expect(html).toContain("Pre-flight gate active");
    expect(html).toContain("$14.20 / $20.00");
    expect(html).toContain("$7.40 / $10.00");
    expect(html).toContain('data-testid="mavi-pause-thread"');
    expect(html).toContain("Pause thread");
    expect(html).toContain("Open in Mavi");
  });

  it("shows fallback notice when waylode-hook is not on PATH and wires pause to maviStore.interrupt", () => {
    const html = render(MaviAgentsTable, {
      props: {
        rows: [
          sampleRow({
            budget: {
              gate_active: true,
              daily_spent_usd: 14.2,
              daily_cap_usd: 20.0,
              session_spent_usd: 7.4,
              session_cap_usd: 10.0,
              exhausted: true,
              hook_available: false,
            },
          }),
        ],
        columnVisible: () => true,
        initialExpandedKeys: ["thread-spend"],
      },
    }).body;

    expect(html).toContain("Budget exhausted");
    expect(html).toContain("waylode-hook is not on PATH");
    expect(source).toContain("await maviStore.interrupt(row.key)");
  });
});
