import { describe, expect, it } from "vitest";
import {
  issueTone,
  severityTone,
  summarizeHealth,
  worstTone,
  type HealthSummaryInput,
  type HealthTone,
  type TerminalIncidentsSummaryInput,
} from "./summary";
import type {
  CodeScanningReport,
  DependabotReport,
  DepsHealthReport,
} from "./types";
import type { CodeintelStatus } from "../codeintel/types";
import type { SecretsReport } from "../secrets/types";
import type { ReliefOutcome, ReliefStatus } from "./hostRelief";
import type { ManviStewardStatus } from "../steward/types";
import type { HostLoadStatus } from "../stores/hostLoadStore";
import type { SessionLedgerStoreState } from "../terminal/sessionLedger";
import { hostLoadStatusFixture } from "../../../harness/hostLoadFixture";
import { EMPTY_MANVI_STEWARD_STATUS } from "../stores/stewardStore";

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

function cleanTerminalIncidents(
  overrides: Partial<TerminalIncidentsSummaryInput> = {},
): TerminalIncidentsSummaryInput {
  return {
    incidents: [],
    loaded: true,
    error: null,
    ...overrides,
  };
}

function cleanSessionLedger(
  overrides: Partial<SessionLedgerStoreState> = {},
): SessionLedgerStoreState {
  return {
    offers: [],
    reopenable_count: 0,
    unreadable_count: 0,
    reconcile_pending: false,
    error: null,
    ...overrides,
  };
}

function cleanHostLoad(overrides: Partial<HostLoadStatus> = {}): HostLoadStatus {
  return {
    ...hostLoadStatusFixture(),
    ...overrides,
  };
}

function cleanReliefStatus(overrides: Partial<ReliefStatus> = {}): ReliefStatus {
  return {
    version: 1,
    written_at_ms: 1_760_000_000_000,
    writer_pid: 4321,
    writer_start_us: 1_760_000_000_000_000,
    mode: "act",
    rung: "none",
    binding: null,
    slowed: 0,
    would_slow: 0,
    frozen: [],
    last_action: null,
    failures: [],
    cap_hits: 0,
    ...overrides,
  };
}

function cleanSteward(overrides: Partial<ManviStewardStatus> = {}): ManviStewardStatus {
  return {
    ...EMPTY_MANVI_STEWARD_STATUS,
    ...overrides,
  };
}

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
    terminalIncidents: cleanTerminalIncidents(),
    sessionLedger: cleanSessionLedger(),
    hostLoad: cleanHostLoad(),
    steward: cleanSteward(),
    hostRelief: { state: "fresh", status: cleanReliefStatus() },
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
    ["terminal incidents have not loaded yet", { terminalIncidents: cleanTerminalIncidents({ loaded: false }) }],
    ["terminal incidents failed to load", { terminalIncidents: cleanTerminalIncidents({ error: "Couldn't read terminal incidents." }) }],
    ["the session ledger has not finished reconciling", { sessionLedger: cleanSessionLedger({ reconcile_pending: true }) }],
    ["host load has not been read yet", { hostLoad: null }],
    ["the host-load sensor is stale", { hostLoad: cleanHostLoad({ sensor: { state: "stale_old", age_ms: 90_000, level: null, enabled: true, reason: null } }) }],
    ["memory protection status has not been read yet", { hostRelief: null }],
    ["memory protection status is stale", { hostRelief: { state: "stale", status: cleanReliefStatus(), age_ms: 45_000, cause: "age" } }],
    ["memory protection status is unreadable", { hostRelief: { state: "unreadable", reason: "invalid JSON" } }],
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

describe("summarizeHealth — terminal-incidents runtime facet", () => {
  it("reports clear when incidents are loaded, empty, and ledger is reconciled with no rows", () => {
    const f = facet(cleanInput(), "terminal-incidents");
    expect(f).toMatchObject({
      id: "terminal-incidents",
      label: "Terminal incidents",
      value: "none",
      tone: "clear",
      group: "runtime",
    });
    expect(f.caveat).toBeUndefined();
  });

  it("scores killed terminal sessions as critical and blocks all-clear", () => {
    const summary = summarizeHealth(
      cleanInput({
        terminalIncidents: cleanTerminalIncidents({
          incidents: [
            {
              id: "inc-1",
              signal: "Terminated: 15",
              at_ms: 1_760_000_000_000,
              session_ids: ["t1", "t2"],
              sender: { pid: 991, name: "pkill" },
              sender_note: "sent by pkill",
            },
          ],
        }),
      }),
    );
    const f = summary.facets.find((item) => item.id === "terminal-incidents")!;
    expect(f.tone).toBe("critical");
    expect(f.value).toBe("1 incident");
    expect(f.caveat).toContain("2 sessions ended from outside Waylode");
    expect(summary.tone).toBe("critical");
    expect(summary.clearClaimable).toBe(false);
    expect(summary.headline).toContain("Action needed:");
  });

  it("scores corrupt unreadable ledger rows and pending recovery offers as warn", () => {
    const unreadable = summarizeHealth(
      cleanInput({
        sessionLedger: cleanSessionLedger({
          offers: [
            {
              row_id: "corrupt-1",
              terminal_id: null,
              launcher: "unreadable",
              native_id: null,
              repo_path: "",
              start_dir: null,
              cwd: "",
              mode: null,
              started_at: 0,
              ended_at: null,
              end_state: "unreadable",
              signal: null,
              resumable: false,
              reason: "unreadable",
              last_error: null,
            },
          ],
          unreadable_count: 1,
        }),
      }),
    );
    const fUnreadable = unreadable.facets.find((item) => item.id === "terminal-incidents")!;
    expect(fUnreadable.tone).toBe("warn");
    expect(fUnreadable.value).toBe("1 unreadable");
    expect(unreadable.tone).toBe("warn");
    expect(unreadable.clearClaimable).toBe(false);

    const reopenable = summarizeHealth(
      cleanInput({
        sessionLedger: cleanSessionLedger({
          offers: [
            {
              row_id: "row-1",
              terminal_id: "t1",
              launcher: "claude",
              native_id: "abc",
              repo_path: "/work/repo",
              start_dir: null,
              cwd: "/work/repo",
              mode: "edit",
              started_at: 1000,
              ended_at: 2000,
              end_state: "lost",
              signal: null,
              resumable: true,
              reason: null,
              last_error: null,
            },
          ],
          reopenable_count: 1,
        }),
      }),
    );
    const fReopen = reopenable.facets.find((item) => item.id === "terminal-incidents")!;
    expect(fReopen.tone).toBe("warn");
    expect(fReopen.value).toBe("1 to reopen");
    expect(reopenable.clearClaimable).toBe(false);
  });

  it("scores loading, load errors, and unreconciled ledgers as unknown", () => {
    expect(
      facet(cleanInput({ terminalIncidents: cleanTerminalIncidents({ loaded: false }) }), "terminal-incidents"),
    ).toMatchObject({ tone: "unknown", value: "loading" });

    const errored = facet(
      cleanInput({ terminalIncidents: cleanTerminalIncidents({ error: "IPC failed" }) }),
      "terminal-incidents",
    );
    expect(errored.tone).toBe("unknown");
    expect(errored.value).toBe("unavailable");
    expect(errored.caveat).toContain("IPC failed");

    const unreconciled = facet(
      cleanInput({ sessionLedger: cleanSessionLedger({ reconcile_pending: true }) }),
      "terminal-incidents",
    );
    expect(unreconciled.tone).toBe("unknown");
    expect(unreconciled.value).toBe("reconciling");
  });
});

describe("summarizeHealth — host-load runtime facet", () => {
  it("reports clear when host load, steward, and memory protection are calm", () => {
    const f = facet(cleanInput(), "host-load");
    expect(f).toMatchObject({
      id: "host-load",
      label: "Host & agents",
      value: "calm",
      tone: "clear",
      group: "runtime",
    });
    expect(f.caveat).toBeUndefined();

    // Absent relief status (supervisor off/unpublished) is also calm when host load is healthy.
    const absentRelief = summarizeHealth(cleanInput({ hostRelief: { state: "absent" } }));
    expect(absentRelief.clearClaimable).toBe(true);
    expect(absentRelief.facets.find((item) => item.id === "host-load")?.tone).toBe("clear");
  });

  it("scores critical runtime failures (governor refusals, steward throttling, paused builds, severe disk fill, critical pressure) as critical", () => {
    const baseHost = cleanHostLoad();
    const refusing = summarizeHealth(
      cleanInput({
        hostLoad: {
          ...baseHost,
          governor: {
            ...baseHost.governor,
            verdict: {
              ...baseHost.governor.verdict,
              admit: false,
              tier: "severe",
              reason: "pressure",
              binding: "swap",
              message: "swap is nearly full",
            },
          },
        },
      }),
    );
    expect(refusing.tone).toBe("critical");
    expect(refusing.clearClaimable).toBe(false);
    expect(refusing.facets.find((item) => item.id === "host-load")).toMatchObject({
      tone: "critical",
      value: "refusing launches",
    });

    const throttled = summarizeHealth(
      cleanInput({
        steward: cleanSteward({ critical_throttle_active: true, throttled_count: 3 }),
      }),
    );
    expect(throttled.tone).toBe("critical");
    expect(throttled.clearClaimable).toBe(false);
    expect(throttled.facets.find((item) => item.id === "host-load")).toMatchObject({
      tone: "critical",
      value: "3 throttled",
    });

    const paused: ReliefOutcome = {
      state: "fresh",
      status: cleanReliefStatus({
        rung: "freeze",
        binding: "memory_pressure",
        frozen: [
          {
            pid: 555,
            start_us: 1000,
            agent_root_pid: 400,
            terminal_session_id: "term-1",
            repo_path: "/work/repo",
            command: "cargo test",
            footprint_bytes: 2_000_000_000,
            since_ms: 1_760_000_000_000,
            advised_only: false,
          },
        ],
      }),
    };
    const pausedSummary = summarizeHealth(cleanInput({ hostRelief: paused }));
    expect(pausedSummary.tone).toBe("critical");
    expect(pausedSummary.clearClaimable).toBe(false);
    expect(pausedSummary.facets.find((item) => item.id === "host-load")).toMatchObject({
      tone: "critical",
      value: "1 paused",
    });

    const diskFill = summarizeHealth(
      cleanInput({
        hostLoad: {
          ...baseHost,
          governor: {
            ...baseHost.governor,
            disk_fill: {
              rate_bytes_per_min: 3 * 2 ** 30,
              eta_min: 4,
              free_bytes: 18 * 2 ** 30,
              floor_bytes: 10 * 2 ** 30,
              tier: "severe",
            },
          },
        },
      }),
    );
    expect(diskFill.tone).toBe("critical");
    expect(diskFill.facets.find((item) => item.id === "host-load")?.value).toBe("disk filling");
  });

  it("scores warning runtime states (memory warning, memguard warnings, orphans, relief failures) as warn", () => {
    const baseHost = cleanHostLoad();
    const memWarn = facet(
      cleanInput({
        hostLoad: {
          ...baseHost,
          pressure: "warn",
          sensor: { ...baseHost.sensor, level: "warn" },
        },
      }),
      "host-load",
    );
    expect(memWarn).toMatchObject({ tone: "warn", value: "memory warning" });

    const memguardWarn = facet(
      cleanInput({
        hostLoad: {
          ...baseHost,
          snapshot: baseHost.snapshot ? { ...baseHost.snapshot, memguard_warn: true } : null,
        },
      }),
      "host-load",
    );
    expect(memguardWarn).toMatchObject({ tone: "warn", value: "memguard warning" });

    const orphans = facet(
      cleanInput({
        hostLoad: {
          ...baseHost,
          snapshot: baseHost.snapshot ? { ...baseHost.snapshot, orphans: 2 } : null,
        },
      }),
      "host-load",
    );
    expect(orphans).toMatchObject({ tone: "warn", value: "2 orphans" });

    const reliefFail = facet(
      cleanInput({
        hostRelief: {
          state: "fresh",
          status: cleanReliefStatus({
            failures: [{ at_ms: 1_760_000_000_000, pid: 900, what: "EPERM" }],
          }),
        },
      }),
      "host-load",
    );
    expect(reliefFail).toMatchObject({ tone: "warn", value: "relief failure" });
    expect(reliefFail.caveat).toContain("Couldn't pause or resume".toLowerCase().replace("couldn't", "couldn't"));
  });

  it("scores missing/stale/unreadable sensors and process table errors as unknown", () => {
    const baseHost = cleanHostLoad();
    const procErr = facet(
      cleanInput({
        hostLoad: {
          ...baseHost,
          procs: {
            ok: false,
            error: "sysctl denied",
            processes: 0,
            other_users: 0,
            unreadable: 0,
            claude: { launched: 0, observed: 0 },
            codex: { launched: 0, observed: 0 },
            other: { launched: 0, observed: 0 },
            sessions: [],
            sessions_truncated: false,
            trees: [],
            launched_footprint: { status: "unavailable", value: "failed" },
            observed_footprint: { status: "unavailable", value: "failed" },
            foreign_top: [],
            largest_foreign: { status: "unavailable", value: "failed" },
            launched_write_rate: { status: "unavailable", value: "failed" },
            max_tree_write_rate: { status: "unavailable", value: "failed" },
            memguard: {
              present: false,
              pid: null,
              start_us: null,
              exec: null,
              flags: [],
              log_path: { status: "unavailable", value: "failed" },
              heartbeat_age_s: { status: "unavailable", value: "failed" },
              heartbeat_interval_s: null,
              warn: false,
              warnings: [],
            },
            orphans: [],
          },
        },
      }),
      "host-load",
    );
    expect(procErr.tone).toBe("unknown");
    expect(procErr.value).toBe("process table error");
    expect(procErr.caveat).toContain("sysctl denied");

    const staleRelief = facet(
      cleanInput({
        hostRelief: {
          state: "stale",
          status: cleanReliefStatus(),
          age_ms: 60_000,
          cause: "writer_gone",
        },
      }),
      "host-load",
    );
    expect(staleRelief.tone).toBe("unknown");
    expect(staleRelief.value).toBe("relief stale");

    const unreadableRelief = facet(
      cleanInput({
        hostRelief: { state: "unreadable", reason: "truncated file" },
      }),
      "host-load",
    );
    expect(unreadableRelief.tone).toBe("unknown");
    expect(unreadableRelief.value).toBe("relief unreadable");
    expect(unreadableRelief.caveat).toContain("truncated file");
  });
});
