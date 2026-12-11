import { describe, expect, it } from "vitest";
import {
  issueTone,
  severityTone,
  summarizeHealth,
  worstTone,
  type HealthSummaryInput,
  type HealthTone,
} from "./summary";
import type {
  CodeScanningReport,
  DependabotReport,
  DepsHealthReport,
} from "./types";
import type { CodeintelStatus } from "../codeintel/types";
import type { SecretsReport } from "../secrets/types";

/** A complete in-process scan that Kingfisher corroborated with nothing: the only clear secrets input. */
function cleanSecrets(overrides: Partial<SecretsReport> = {}): SecretsReport {
  return {
    ok: true,
    error: null,
    diagnostic: null,
    kingfisher_present: true,
    kingfisher_version: "2.7.0",
    kingfisher_version_rejected: false,
    nested_repos_scanned: true,
    excluded_paths: [],
    completeness: "complete",
    findings: [],
    findings_total: 0,
    findings_unreadable: 0,
    findings_truncated: false,
    git_status_known: true,
    max_file_size_mb: 256,
    scanned_at_ms: 1_000_000,
    duration_ms: 10,
    engine: "dc-redact 0.2.5",
    second_opinion: { state: "ran", completeness: "complete", version: "2.7.0", findings_total: 0, confirmed: 0, added: 0 },
    skipped_total: 0,
    skipped: [],
    ...overrides,
  };
}

function report(overrides: Partial<DepsHealthReport> = {}): DepsHealthReport {
  return {
    node_version: "22.0.0",
    npm_version: "10.8.0",
    npm_cli_present: true,
    cargo_audit_present: false,
    manifests: [],
    ecosystems: [],
    issues: [],
    vulnerabilities: [],
    audit: { info: 0, low: 0, moderate: 0, high: 0, critical: 0, total: 0 },
    outdated: [],
    truncated: false,
    scanners_ran: ["npm"],
    audit_complete: true,
    ...overrides,
  };
}

function dependabot(overrides: Partial<DependabotReport> = {}): DependabotReport {
  return {
    available: true,
    cli_present: true,
    is_github_remote: true,
    slug: "owner/repo",
    alerts: [],
    truncated: false,
    ...overrides,
  };
}

function codeScanning(
  overrides: Partial<CodeScanningReport> = {},
): CodeScanningReport {
  return {
    available: true,
    cli_present: true,
    is_github_remote: true,
    slug: "owner/repo",
    alerts: [],
    truncated: false,
    ...overrides,
  };
}

const graph: CodeintelStatus = {
  available: true,
  db_path: "/fixture/devmap.sqlite",
  total_files: 10,
  total_symbols: 20,
  total_edges: 30,
};

/** Everything established and clean: the one input that may claim an all-clear. */
function cleanInput(overrides: Partial<HealthSummaryInput> = {}): HealthSummaryInput {
  return {
    report: report(),
    dependabot: dependabot(),
    codeScanning: codeScanning(),
    codegraph: graph,
    deadCode: {
      available: true,
      reason: null,
      total: 0,
      shown: 0,
      truncated: false,
      walkIncomplete: null,
    },
    secrets: cleanSecrets(),
    ...overrides,
  };
}

const facet = (input: HealthSummaryInput, id: string) =>
  summarizeHealth(input).facets.find((f) => f.id === id)!;

describe("summarizeHealth — the all-clear is earned, never assumed", () => {
  it("claims an all-clear only when every facet is established and clean", () => {
    const summary = summarizeHealth(cleanInput());
    expect(summary.tone).toBe("clear");
    expect(summary.clearClaimable).toBe(true);
    expect(summary.caveats).toEqual([]);
    expect(summary.headline).toBe("Every scan completed with no findings.");
  });

  /**
   * The honesty invariant, as a property rather than a list of cases: for
   * every way a single facet can be left unestablished, the whole verdict
   * must stop being claimable. This is the guard that a future facet cannot
   * be added in a way that sums away into a green tick.
   */
  it.each<[string, Partial<HealthSummaryInput>]>([
    ["the audit never ran", { report: report({ scanners_ran: [], audit_complete: false }) }],
    ["the audit was partial", { report: report({ audit_complete: false }) }],
    ["Dependabot was never fetched", { dependabot: null }],
    ["Dependabot could not be reached", { dependabot: dependabot({ available: false, error: "gh exited 1" }) }],
    ["Dependabot came back missing a severity tier", { dependabot: dependabot({ truncated: true, partial_tiers: ["critical"] }) }],
    ["code scanning was never fetched", { codeScanning: null }],
    ["code scanning could not be reached", { codeScanning: codeScanning({ available: false, error: "no access" }) }],
    ["npm is missing so nothing could be checked for updates", { report: report({ npm_cli_present: false }) }],
    ["there is no code graph", { codegraph: null }],
    ["the dead-code query did not run", { deadCode: { available: false, reason: "budget", total: 0, shown: 0, truncated: false, walkIncomplete: null } }],
    ["the dead-code walk was incomplete", { deadCode: { available: true, reason: null, total: 0, shown: 0, truncated: false, walkIncomplete: "3 unresolved sites" } }],
    ["the dead-code query stopped at its budget", { deadCode: { available: true, reason: null, total: 0, shown: 0, truncated: true, walkIncomplete: null } }],
    ["the working tree was never scanned for secrets", { secrets: null }],
    ["the secrets scan was partial", { secrets: cleanSecrets({ completeness: "partial" }) }],
    ["the secrets scan did not report its completeness", { secrets: cleanSecrets({ completeness: "unverified" }) }],
    ["the secrets scanner was unavailable", { secrets: cleanSecrets({ ok: false, error: "kingfisher not found", kingfisher_present: false }) }],
    ["the secrets scan lost rows it could not read", { secrets: cleanSecrets({ findings_unreadable: 2 }) }],
    ["the clean secrets scan was never corroborated by Kingfisher", { secrets: cleanSecrets({ second_opinion: { state: "not_run" } }) }],
    ["Kingfisher was not installed to corroborate a clean secrets scan", { secrets: cleanSecrets({ second_opinion: { state: "not_installed" } }) }],
    ["Kingfisher's second opinion was unavailable", { secrets: cleanSecrets({ second_opinion: { state: "unavailable", reason: "kingfisher output was truncated" } }) }],
  ])("refuses an all-clear when %s", (_why, override) => {
    const summary = summarizeHealth(cleanInput(override));
    expect(summary.clearClaimable).toBe(false);
    expect(summary.tone).not.toBe("clear");
    expect(summary.caveats.length).toBeGreaterThan(0);
    // Every caveat names a reason; none is an empty string standing in for one.
    for (const caveat of summary.caveats) expect(caveat.trim().length).toBeGreaterThan(0);
  });

  it("ranks any secret finding critical and states a floor as a floor", () => {
    const found = facet(
      cleanInput({ secrets: cleanSecrets({ findings: [{ rule_id: "betterleaks.github-pat", rule_name: "github-pat", path: "src/app.env", line: 3, confidence: "high", location: "tracked", secret_group: 1 }], findings_total: 3, findings_truncated: true }) }),
      "secrets",
    );
    expect(found.tone).toBe("critical");
    expect(found.value).toBe("3+ found");
    expect(found.caveat).toContain("More findings were found than are listed");
    const unscanned = facet(cleanInput({ secrets: null }), "secrets");
    expect(unscanned).toMatchObject({ tone: "unknown", value: "not scanned" });
    expect(facet(cleanInput(), "secrets")).toMatchObject({ tone: "clear", value: "none" });
  });

  it("never invents a cause it was not given", () => {
    const summary = summarizeHealth(
      cleanInput({ dependabot: dependabot({ available: false, error: null }) }),
    );
    const alerts = summary.facets.find((f) => f.id === "dependabot")!;
    expect(alerts.tone).toBe("unknown");
    expect(alerts.caveat).toContain("reason not reported");
  });

  it("does not let a finding outrank an unestablished check into an all-clear", () => {
    // A critical finding *and* an unfetched Dependabot: the headline names the
    // finding, but the caveats still carry the thing nobody checked.
    const summary = summarizeHealth(
      cleanInput({
        report: report({
          audit: { info: 0, low: 0, moderate: 0, high: 1, critical: 0, total: 1 },
        }),
        dependabot: null,
      }),
    );
    expect(summary.tone).toBe("critical");
    expect(summary.clearClaimable).toBe(false);
    expect(summary.caveats.join(" ")).toContain("Dependabot alerts have not been fetched");
  });
});

describe("summarizeHealth — GitHub alert states are all distinguishable", () => {
  /**
   * "Checked, nothing open" and "never checked" used to render as the same
   * empty space, so a clean local audit read as an all-clear for a repository
   * whose GitHub alerts nobody had looked at. These are the four states, and
   * no two of them may share a value *or* a tone.
   */
  it.each([
    ["dependabot", (v: DependabotReport | null) => cleanInput({ dependabot: v })],
    ["code-scanning", (v: DependabotReport | null) => cleanInput({ codeScanning: v as never })],
  ])("%s separates unchecked, unavailable, clear and open", (id, build) => {
    const unchecked = facet(build(null), id);
    const unavailable = facet(build(dependabot({ available: false, error: "gh missing" })), id);
    const clear = facet(build(dependabot()), id);
    const open = facet(
      build(
        dependabot({
          alerts: [{ severity: "high" } as never],
        }),
      ),
      id,
    );

    expect(unchecked.value).toBe("not checked");
    expect(unchecked.tone).toBe("unknown");
    expect(unavailable.value).toBe("unavailable");
    expect(unavailable.tone).toBe("unknown");
    expect(clear.value).toBe("0 open");
    expect(clear.tone).toBe("clear");
    expect(open.value).toBe("1 open");
    expect(open.tone).toBe("critical");

    const values = [unchecked, unavailable, clear, open].map((f) => f.value);
    expect(new Set(values).size).toBe(4);
  });

  it("marks a truncated alert list as a floor", () => {
    const f = facet(
      cleanInput({
        dependabot: dependabot({
          truncated: true,
          alerts: [{ severity: "low" } as never],
        }),
      }),
      "dependabot",
    );
    expect(f.value).toBe("1+ open");
    expect(f.caveat).toContain("more remain");
  });

  it("names the severity tiers a partial list could not read", () => {
    const f = facet(
      cleanInput({
        dependabot: dependabot({
          truncated: true,
          partial_tiers: ["critical", "high"],
          alerts: [{ severity: "low" } as never],
        }),
      }),
      "dependabot",
    );
    expect(f.value).toBe("1+ open");
    expect(f.caveat).toContain("critical, high");
    expect(f.caveat).toContain("more may be open");
  });

  it("does not report an empty partial list as '0 open'", () => {
    const f = facet(
      cleanInput({ dependabot: dependabot({ truncated: true, partial_tiers: ["critical"], alerts: [] }) }),
      "dependabot",
    );
    expect(f.value).toBe("incomplete");
    expect(f.tone).toBe("unknown");
  });

  it("reads GitHub severities whatever case they arrive in", () => {
    // `github/mod.rs` stores `security_vulnerability.severity` verbatim, so
    // "HIGH" and "Critical" are both live inputs.
    for (const severity of ["high", "HIGH", "Critical", " critical "]) {
      const f = facet(
        cleanInput({ dependabot: dependabot({ alerts: [{ severity } as never] }) }),
        "dependabot",
      );
      expect(f.tone, `severity ${JSON.stringify(severity)} was demoted`).toBe("critical");
    }
  });
});

describe("summarizeHealth — the local audit", () => {
  it("says an audit that never ran did not run, rather than reporting zero", () => {
    const f = facet(
      cleanInput({ report: report({ scanners_ran: [], audit_complete: false }) }),
      "vulnerabilities",
    );
    expect(f.value).toBe("did not run");
    expect(f.tone).toBe("unknown");
    expect(f.caveat).toContain("no finding count exists");
  });

  it("names the audit census on a partial audit and on one that never ran", () => {
    const audit_coverage = { found: 2, audited: 1, unaudited: ["cargo:Cargo.lock"] };
    const partial = facet(
      cleanInput({ report: report({ audit_complete: false, audit_coverage }) }),
      "vulnerabilities",
    );
    expect(partial.caveat).toContain("1 of 2 audited; not audited: cargo:Cargo.lock.");
    const none = facet(
      cleanInput({
        report: report({
          scanners_ran: [],
          audit_complete: false,
          audit_coverage: { found: 2, audited: 0, unaudited: ["npm:package-lock.json", "cargo:Cargo.lock"] },
        }),
      }),
      "vulnerabilities",
    );
    expect(none.caveat).toContain("0 of 2 audited; not audited: npm:package-lock.json, cargo:Cargo.lock.");
  });

  it("marks a partial audit's counts as a floor even when it found things", () => {
    const f = facet(
      cleanInput({
        report: report({
          audit_complete: false,
          audit: { info: 0, low: 0, moderate: 0, high: 1, critical: 0, total: 1 },
        }),
      }),
      "vulnerabilities",
    );
    expect(f.value).toContain("1 high");
    expect(f.value).toContain("partial");
    expect(f.caveat).toContain("a floor");
    // A partial scan that happens to have findings is still a partial scan.
    expect(f.tone).toBe("critical");
  });

  it("names the scanners behind a short coverage claim", () => {
    const f = facet(
      cleanInput({
        report: report({
          audit_complete: false,
          scanners_ran: [],
          cargo_audit_present: false,
          ecosystems: [
            { family: "cargo", manifests: ["Cargo.lock"], note: "checked with cargo audit" },
          ],
        }),
      }),
      "vulnerabilities",
    );
    expect(f.caveat).toContain("cargo");
  });

  it("counts a finding the severity buckets do not explain", () => {
    // pip-audit and govulncheck publish no severity; a total the buckets do
    // not account for must not fall through to `clear`.
    const f = facet(
      cleanInput({
        report: report({
          audit: { info: 0, low: 0, moderate: 0, high: 0, critical: 0, total: 4 },
        }),
      }),
      "vulnerabilities",
    );
    expect(f.tone).toBe("warn");
  });
});

describe("summarizeHealth — capped scans", () => {
  it("states the exact retained and observed counts for every notice", () => {
    const summary = summarizeHealth(
      cleanInput({
        report: report({
          truncated: true,
          limit_notices: [
            { resource: "cargo ecosystem artifacts", kept: 24, total: 36, inventory_only: true },
          ],
        }),
      }),
    );
    expect(summary.caveats).toContain("cargo ecosystem artifacts: retained 24 of 36");
  });

  it("separates a display cap from a coverage cap", () => {
    const inventory = summarizeHealth(
      cleanInput({
        report: report({
          truncated: true,
          limit_notices: [{ resource: "x", kept: 1, total: 2, inventory_only: true }],
        }),
      }),
    );
    const coverage = summarizeHealth(
      cleanInput({
        report: report({
          truncated: true,
          limit_notices: [{ resource: "x", kept: 1, total: 2 }],
        }),
      }),
    );
    expect(inventory.caveats.join(" ")).toContain("Inventory display was capped");
    expect(coverage.caveats.join(" ")).toContain("some findings may be omitted");
  });

  /**
   * The cross-reference this replaces said audit coverage was "reported
   * separately above" — and "above" was the header summary, which was being
   * truncated mid-word at the time. A pointer to something the reader cannot
   * see is worse than no pointer.
   */
  it("does not point at a place on screen for the coverage answer", () => {
    const summary = summarizeHealth(
      cleanInput({
        report: report({
          truncated: true,
          limit_notices: [{ resource: "x", kept: 1, total: 2, inventory_only: true }],
        }),
      }),
    );
    expect(summary.caveats.join(" ")).not.toMatch(/\babove\b/);
    expect(summary.caveats.join(" ")).toContain("Vulnerabilities facet");
  });
});

describe("tone algebra", () => {
  it("ranks an unestablished check above both clear and note", () => {
    expect(worstTone(["clear", "unknown"])).toBe("unknown");
    expect(worstTone(["note", "unknown"])).toBe("unknown");
    expect(worstTone(["unknown", "warn"])).toBe("warn");
    expect(worstTone(["warn", "critical"])).toBe("critical");
  });

  it("is clear only for an all-clear set", () => {
    expect(worstTone([])).toBe("clear");
    expect(worstTone(["clear", "clear"])).toBe("clear");
    expect(worstTone(["clear", "note"])).toBe("note");
  });

  it("maps advisory severities through the shared normalizer", () => {
    const expected: [string, HealthTone][] = [
      ["critical", "critical"],
      ["high", "critical"],
      ["error", "critical"],
      ["moderate", "warn"],
      ["medium", "warn"],
      ["warning", "warn"],
      ["low", "warn"],
      ["info", "note"],
      ["", "note"],
    ];
    for (const [severity, tone] of expected) {
      expect(severityTone(severity), `severity ${severity}`).toBe(tone);
    }
  });

  it("does not read a lint-level 'error' as a high-severity advisory", () => {
    // `normalizeSeverity` maps "error" to "high" because CodeQL writes it on
    // advisories. `HealthIssue.severity` is a different field with the same
    // words in it, so it gets its own mapping rather than that one.
    expect(issueTone("error")).toBe("critical");
    expect(issueTone("warning")).toBe("warn");
    expect(issueTone("info")).toBe("note");
    expect(issueTone("lifecycle_scripts")).toBe("note");
  });
});

describe("summarizeHealth — every facet has a jump target", () => {
  it("names only section ids the catalog carries", async () => {
    const { HEALTH_SECTION_IDS } = await import("./sections");
    const summary = summarizeHealth(cleanInput());
    for (const f of summary.facets) {
      expect(HEALTH_SECTION_IDS, `facet ${f.id} is not a section`).toContain(f.id);
    }
  });

  it("gives every non-clear facet a reason", () => {
    const summary = summarizeHealth(
      cleanInput({ dependabot: null, codeScanning: null, codegraph: null }),
    );
    for (const f of summary.facets) {
      if (f.tone === "clear") continue;
      expect(f.caveat, `facet ${f.id} is not clear and says nothing`).toBeTruthy();
    }
  });
});

describe("summarizeHealth — runtime telemetry facets (terminal-incidents and host-load)", () => {
  const calmHostStatus = () => ({
    platform: "governed" as const,
    role: "reader" as const,
    sensor: { state: "fresh" as const, age_ms: 500, level: "normal" as const, enabled: true, reason: null },
    pressure: "normal" as const,
    governor: {
      verdict: {
        admit: true,
        shed: { background: false, reactive: false, cause: null },
        reason: "healthy" as const,
        tier: "clear" as const,
        binding: null,
        sensor: "fresh" as const,
        age_ms: 500,
        message: "memory pressure normal",
        warnings: [],
      },
      refusing_for_s: null,
      notice: false,
      largest_foreign: null,
      override_remaining_s: null,
    },
    profile: {
      tier: "roomy" as const,
      basis: "memory" as const,
      memory_bytes: 36 * 2 ** 30,
      logical_cores: 12,
      budgets: { gpu_contexts: 8, gpu_hide_grace_ms: 300_000, graph_cache_repositories: 6 },
    },
    snapshot_path: null,
    writer: null,
    writer_is_self: false,
    snapshot: null,
    procs: null,
    tick: { ticks: 10, overruns: 0, missed: 0, last_us: 1000, max_us: 2000, cpu_ns: 1000 },
    problems: [],
    previous_boot: null,
  });

  const calmRuntime = () => ({
    terminalIncidents: {
      incidents: [],
      ledgerOffers: [],
      ledgerUnreconciled: false,
      loadError: null,
      ledgerError: null,
      loaded: true,
    },
    hostLoad: {
      status: calmHostStatus(),
      relief: { state: "absent" as const },
      steward: null,
    },
  });

  const sampleOffer = (over: Record<string, unknown> = {}) => ({
    row_id: "row-1",
    terminal_id: "term-1",
    launcher: "claude",
    native_id: "native-1",
    repo_path: "/work/repo",
    start_dir: null,
    cwd: "/work/repo",
    mode: "edit",
    started_at: 1000,
    ended_at: 2000,
    end_state: "exited_signal" as const,
    signal: "SIGKILL",
    resumable: true,
    reason: null,
    last_error: null,
    ...over,
  });

  const samplePausedTree = () => ({
    pid: 4242,
    start_us: 7,
    agent_root_pid: 4000,
    terminal_session_id: "term-4000",
    repo_path: "/work/repo",
    command: "cargo test --workspace",
    footprint_bytes: 4 * 1024 ** 3,
    since_ms: 900_000,
    advised_only: false,
  });

  const sampleReliefStatus = (over: Record<string, unknown> = {}) => ({
    version: 1,
    written_at_ms: 1_000_000,
    writer_pid: 321,
    writer_start_us: 100,
    mode: "act" as const,
    rung: "freeze" as const,
    binding: "memory_pressure" as const,
    slowed: 0,
    would_slow: 0,
    frozen: [samplePausedTree()],
    last_action: null,
    failures: [],
    cap_hits: 0,
    ...over,
  });

  it("includes both runtime facets and stays clear when runtime telemetry is calm", () => {
    const summary = summarizeHealth(cleanInput(calmRuntime()));
    expect(summary.facets).toHaveLength(9);
    expect(summary.clearClaimable).toBe(true);
    expect(summary.tone).toBe("clear");
    expect(facet(cleanInput(calmRuntime()), "terminal-incidents")).toMatchObject({
      tone: "clear",
      value: "none",
    });
    expect(facet(cleanInput(calmRuntime()), "host-load")).toMatchObject({
      tone: "clear",
      value: "calm",
    });
  });

  it.each<[string, Partial<HealthSummaryInput>, string, HealthTone]>([
    [
      "externally killed terminal sessions exist",
      {
        ...calmRuntime(),
        terminalIncidents: {
          ...calmRuntime().terminalIncidents,
          incidents: [
            {
              id: "inc-1",
              signal: "SIGKILL",
              at_ms: 1_000_000,
              session_ids: ["t1", "t2"],
              sender: null,
              sender_note: "unknown",
            },
          ],
        },
      },
      "terminal-incidents",
      "critical",
    ],
    [
      "reopenable session ledger offers exist",
      {
        ...calmRuntime(),
        terminalIncidents: {
          ...calmRuntime().terminalIncidents,
          ledgerOffers: [sampleOffer()],
        },
      },
      "terminal-incidents",
      "warn",
    ],
    [
      "corrupt unreadable ledger rows exist",
      {
        ...calmRuntime(),
        terminalIncidents: {
          ...calmRuntime().terminalIncidents,
          ledgerOffers: [sampleOffer({ end_state: "unreadable", resumable: false, native_id: null })],
        },
      },
      "terminal-incidents",
      "critical",
    ],
    [
      "session ledger is unreconciled",
      {
        ...calmRuntime(),
        terminalIncidents: {
          ...calmRuntime().terminalIncidents,
          ledgerUnreconciled: true,
        },
      },
      "terminal-incidents",
      "unknown",
    ],
    [
      "terminal incidents failed to load",
      {
        ...calmRuntime(),
        terminalIncidents: {
          ...calmRuntime().terminalIncidents,
          loadError: "IPC unavailable",
        },
      },
      "terminal-incidents",
      "unknown",
    ],
    [
      "memory protection paused a build",
      {
        ...calmRuntime(),
        hostLoad: {
          ...calmRuntime().hostLoad,
          relief: { state: "fresh", status: sampleReliefStatus() },
        },
      },
      "host-load",
      "critical",
    ],
    [
      "memory protection status is unreadable",
      {
        ...calmRuntime(),
        hostLoad: {
          ...calmRuntime().hostLoad,
          relief: { state: "unreadable", reason: "corrupt json" },
        },
      },
      "host-load",
      "unknown",
    ],
    [
      "memory protection status is stale",
      {
        ...calmRuntime(),
        hostLoad: {
          ...calmRuntime().hostLoad,
          relief: {
            state: "stale",
            status: sampleReliefStatus({ rung: "none", frozen: [] }),
            age_ms: 120_000,
            cause: "age",
          },
        },
      },
      "host-load",
      "unknown",
    ],
    [
      "Manvi system steward critical throttling is active",
      {
        ...calmRuntime(),
        hostLoad: {
          ...calmRuntime().hostLoad,
          steward: {
            critical_throttle_active: true,
            throttled_count: 3,
          } as never,
        },
      },
      "host-load",
      "critical",
    ],
    [
      "host load governor refuses new launches",
      {
        ...calmRuntime(),
        hostLoad: {
          ...calmRuntime().hostLoad,
          status: {
            ...calmHostStatus(),
            governor: {
              ...calmHostStatus().governor,
              verdict: {
                ...calmHostStatus().governor.verdict,
                admit: false,
                tier: "severe",
                binding: "swap",
                reason: "pressure",
                message: "swap is nearly full",
              },
            },
          },
        },
      },
      "host-load",
      "critical",
    ],
    [
      "host load status has not been read yet",
      {
        ...calmRuntime(),
        hostLoad: {
          ...calmRuntime().hostLoad,
          status: null,
        },
      },
      "host-load",
      "unknown",
    ],
    [
      "host load sampler reports problems",
      {
        ...calmRuntime(),
        hostLoad: {
          ...calmRuntime().hostLoad,
          status: {
            ...calmHostStatus(),
            problems: ["trace ring had a gap"],
          },
        },
      },
      "host-load",
      "warn",
    ],
    [
      "non-resumable interrupted terminal session exists",
      {
        ...calmRuntime(),
        terminalIncidents: {
          ...calmRuntime().terminalIncidents,
          ledgerOffers: [sampleOffer({ resumable: false, launcher: "shell", native_id: null })],
        },
      },
      "terminal-incidents",
      "warn",
    ],
    [
      "session recovery reported an error",
      {
        ...calmRuntime(),
        terminalIncidents: {
          ...calmRuntime().terminalIncidents,
          recoveryErrorCount: 1,
        },
      },
      "terminal-incidents",
      "warn",
    ],
    [
      "session ledger read failed",
      {
        ...calmRuntime(),
        terminalIncidents: {
          ...calmRuntime().terminalIncidents,
          ledgerError: "corrupt store",
        },
      },
      "terminal-incidents",
      "unknown",
    ],
    [
      "terminal incidents have not loaded yet",
      {
        ...calmRuntime(),
        terminalIncidents: {
          ...calmRuntime().terminalIncidents,
          loaded: false,
        },
      },
      "terminal-incidents",
      "unknown",
    ],
    [
      "stale memory protection still has paused builds",
      {
        ...calmRuntime(),
        hostLoad: {
          ...calmRuntime().hostLoad,
          relief: {
            state: "stale",
            status: sampleReliefStatus(),
            age_ms: 120_000,
            cause: "age",
          },
        },
      },
      "host-load",
      "critical",
    ],
    [
      "memory protection tried to act and failed",
      {
        ...calmRuntime(),
        hostLoad: {
          ...calmRuntime().hostLoad,
          relief: {
            state: "fresh",
            status: sampleReliefStatus({
              frozen: [],
              failures: [{ at_ms: 1_000_000, pid: 11, what: "EPERM" }],
            }),
          },
        },
      },
      "host-load",
      "critical",
    ],
    [
      "memory protection has slowed processes, ending trees, and pause cap hits",
      {
        ...calmRuntime(),
        hostLoad: {
          ...calmRuntime().hostLoad,
          relief: {
            state: "fresh",
            status: sampleReliefStatus({
              frozen: [],
              slowed: 2,
              ending: [samplePausedTree()],
              cap_hits: 1,
            }),
          },
        },
      },
      "host-load",
      "warn",
    ],
    [
      "memory protection is engaged in advise mode",
      {
        ...calmRuntime(),
        hostLoad: {
          ...calmRuntime().hostLoad,
          relief: {
            state: "fresh",
            status: sampleReliefStatus({
              mode: "advise",
              frozen: [],
              would_slow: 2,
            }),
          },
        },
      },
      "host-load",
      "warn",
    ],
    [
      "host load read failed with loadError",
      {
        ...calmRuntime(),
        hostLoad: {
          ...calmRuntime().hostLoad,
          loadError: "ipc error",
        },
      },
      "host-load",
      "unknown",
    ],
    [
      "kernel memory pressure is critical and disk fill is severe",
      {
        ...calmRuntime(),
        hostLoad: {
          ...calmRuntime().hostLoad,
          status: {
            ...calmHostStatus(),
            sensor: { ...calmHostStatus().sensor, level: "critical" },
            governor: {
              ...calmHostStatus().governor,
              verdict: { ...calmHostStatus().governor.verdict, tier: "severe" },
              disk_fill: { tier: "severe" } as never,
            },
          },
        },
      },
      "host-load",
      "critical",
    ],
    [
      "host load has warning memory, elevated load, disk fill, thrash, memguard, and orphans",
      {
        ...calmRuntime(),
        hostLoad: {
          ...calmRuntime().hostLoad,
          status: {
            ...calmHostStatus(),
            sensor: { ...calmHostStatus().sensor, level: "warn" },
            governor: {
              ...calmHostStatus().governor,
              verdict: { ...calmHostStatus().governor.verdict, tier: "elevated" },
              disk_fill: { tier: "elevated" } as never,
            },
            snapshot: { compressor_thrash: true } as never,
            procs: {
              ok: false,
              error: "ps failed",
              memguard: { warn: true, warnings: ["rss spike"] },
              orphans: [{ pid: 99, command: "cargo" }],
            } as never,
          },
        },
      },
      "host-load",
      "warn",
    ],
    [
      "host load sensor is stale or unavailable",
      {
        ...calmRuntime(),
        hostLoad: {
          ...calmRuntime().hostLoad,
          status: {
            ...calmHostStatus(),
            sensor: { ...calmHostStatus().sensor, state: "stale_old", reason: "no tick" },
          },
        },
      },
      "host-load",
      "unknown",
    ],
    [
      "host load governor reports sensor_unavailable",
      {
        ...calmRuntime(),
        hostLoad: {
          ...calmRuntime().hostLoad,
          status: {
            ...calmHostStatus(),
            governor: {
              ...calmHostStatus().governor,
              verdict: { ...calmHostStatus().governor.verdict, reason: "sensor_unavailable" },
            },
          },
        },
      },
      "host-load",
      "unknown",
    ],
    [
      "host load sensor carries a warning reason",
      {
        ...calmRuntime(),
        hostLoad: {
          ...calmRuntime().hostLoad,
          status: {
            ...calmHostStatus(),
            sensor: { ...calmHostStatus().sensor, reason: "partial metrics" },
          },
        },
      },
      "host-load",
      "unknown",
    ],
  ])("blocks clearClaimable when %s", (_label, override, facetId, expectedTone) => {
    const summary = summarizeHealth(cleanInput(override));
    expect(summary.clearClaimable).toBe(false);
    expect(summary.tone).toBe(expectedTone);
    const f = summary.facets.find((item) => item.id === facetId)!;
    expect(f.tone).toBe(expectedTone);
    expect(f.caveat).toBeTruthy();
    expect(summary.caveats.length).toBeGreaterThan(0);
  });
});
