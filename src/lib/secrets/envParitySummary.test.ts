import { describe, expect, it } from "vitest";
import { parseEnvParityReport, type EnvFileParity, type EnvParityReport } from "./envParityTypes";
import {
  applyEnvParityToVerdict,
  applyUpdatedEnvFile,
  buildDrawerRows,
  createEmptyDrawerMemory,
  drawerFilterCounts,
  filterDrawerRows,
  gitignoreBadge,
  hideRevealedValue,
  purgeDrawerMemory,
  setRevealedValue,
} from "./envParitySummary";
import { formatEnvParitySnapshot, formatSecretsAgentPrompt } from "./agentPrompt";

function sampleFile(overrides: Partial<EnvFileParity> = {}): EnvFileParity {
  return {
    worktree_path: "/repo/wt-feature",
    worktree_name: "wt-feature",
    is_main: false,
    relative_path: ".env",
    is_template: false,
    gitignore_status: "ignored",
    key_count: 2,
    missing_keys: ["API_KEY", "PORT"],
    extra_keys: ["LOCAL_DEBUG"],
    entries: [
      { key: "DB_URL", line: 1, is_empty: false, status: "matched" },
      { key: "LOCAL_DEBUG", line: 2, is_empty: false, status: "extra" },
    ],
    ...overrides,
  };
}

function sampleReport(files: EnvFileParity[] = [sampleFile()]): EnvParityReport {
  return {
    ok: true,
    error: null,
    baseline_source: ".env.example",
    baseline_key_count: 3,
    unignored_count: files.filter(
      (f) => !f.is_template && (f.gitignore_status === "unignored" || f.gitignore_status === "tracked"),
    ).length,
    drift_file_count: files.filter((f) => !f.is_template && f.missing_keys.length > 0).length,
    files,
    scanned_at_ms: 1_700_000_000_000,
  };
}

describe("parseEnvParityReport", () => {
  it("parses valid payloads and fails closed on missing files array", () => {
    const parsed = parseEnvParityReport(sampleReport());
    expect(parsed.ok).toBe(true);
    expect(parsed.files).toHaveLength(1);
    expect(parsed.files[0].missing_keys).toEqual(["API_KEY", "PORT"]);

    const broken = parseEnvParityReport({ ok: true });
    expect(broken.ok).toBe(false);
    expect(broken.files).toEqual([]);
  });
});

describe("gitignoreBadge and verdict escalation", () => {
  it("classifies template, ignored, unignored, and tracked files", () => {
    expect(gitignoreBadge(sampleFile({ is_template: true, gitignore_status: "tracked" })).label).toBe("Template");
    expect(gitignoreBadge(sampleFile({ gitignore_status: "ignored" })).tone).toBe("ok");
    expect(gitignoreBadge(sampleFile({ gitignore_status: "unignored" })).tone).toBe("warn");
    expect(gitignoreBadge(sampleFile({ gitignore_status: "tracked" })).tone).toBe("danger");
  });

  it("escalates ok/neutral verdicts to warn when unignored .env files exist", () => {
    const base = { tone: "ok" as const, title: "No secrets reported", detail: "All clear." };
    const report = sampleReport([sampleFile({ gitignore_status: "unignored" })]);
    const escalated = applyEnvParityToVerdict(base, report);
    expect(escalated.tone).toBe("warn");
    expect(escalated.title).toContain("unignored .env file");
    expect(escalated.detail).toContain("wt-feature/.env");
  });

  it("does not escalate for ignored files or template files", () => {
    const base = { tone: "ok" as const, title: "No secrets reported", detail: "All clear." };
    const report = sampleReport([
      sampleFile({ gitignore_status: "ignored" }),
      sampleFile({ relative_path: ".env.example", is_template: true, gitignore_status: "tracked" }),
    ]);
    expect(applyEnvParityToVerdict(base, report)).toEqual(base);
  });
});

describe("drawer rows and ephemeral plaintext memory cleanup", () => {
  it("builds and filters missing, extra, and matched rows", () => {
    const rows = buildDrawerRows(sampleFile());
    expect(drawerFilterCounts(rows)).toEqual({
      all: 4,
      missing: 2,
      extra: 1,
      matched: 1,
    });
    expect(filterDrawerRows(rows, "missing").map((r) => r.key)).toEqual(["API_KEY", "PORT"]);
    expect(filterDrawerRows(rows, "extra").map((r) => r.key)).toEqual(["LOCAL_DEBUG"]);
    expect(filterDrawerRows(rows, "matched").map((r) => r.key)).toEqual(["DB_URL"]);
  });

  it("purges all revealed values and edit drafts immediately on hide or close", () => {
    let mem = createEmptyDrawerMemory();
    mem = setRevealedValue(mem, "DB_URL", "postgres://super-secret");
    mem = setRevealedValue(mem, "API_KEY", "sk-live-12345");
    mem = { ...mem, editingKey: "DB_URL", drafts: { DB_URL: "postgres://edited" } };

    // Hiding a single key removes only that key and clears its draft.
    const afterHide = hideRevealedValue(mem, "DB_URL");
    expect("DB_URL" in afterHide.revealed).toBe(false);
    expect("DB_URL" in afterHide.drafts).toBe(false);
    expect(afterHide.editingKey).toBeNull();
    expect(afterHide.revealed.API_KEY).toBe("sk-live-12345");

    // Closing the drawer purges everything immediately.
    const afterPurge = purgeDrawerMemory(afterHide);
    expect(Object.keys(afterPurge.revealed)).toHaveLength(0);
    expect(Object.keys(afterPurge.drafts)).toHaveLength(0);
    expect(afterPurge.editingKey).toBeNull();
    // Original object's keys were also scrubbed in place.
    expect(Object.keys(afterHide.revealed)).toHaveLength(0);
  });

  it("updates a single file inside the parity report and recalculates drift counts", () => {
    const report = sampleReport();
    expect(report.drift_file_count).toBe(1);
    const updated = applyUpdatedEnvFile(report, sampleFile({ missing_keys: [] }));
    expect(updated?.drift_file_count).toBe(0);
    expect(updated?.files[0].missing_keys).toEqual([]);
  });
});

describe("agent prompt env parity sanitization", () => {
  it("includes worktree paths, gitignore status, and missing key names only", () => {
    const report = sampleReport([
      sampleFile({ gitignore_status: "unignored", missing_keys: ["STRIPE_SECRET"] }),
    ]);
    const snapshot = formatEnvParitySnapshot(report);
    expect(snapshot).toContain("wt-feature/.env");
    expect(snapshot).toContain("unignored");
    expect(snapshot).toContain("STRIPE_SECRET");

    const prompt = formatSecretsAgentPrompt("/repo", null, report);
    expect(prompt).toContain("ENVIRONMENT PARITY");
    expect(prompt).toContain("STRIPE_SECRET");
    expect(prompt).toContain("never values");
  });
});
