// Behaviour checks for HealthPanel's remediation, agent launch, GitHub
// separation, scan lifecycle and honesty states.
//
// These replaced a test file that read HealthPanel.svelte and asserted
// `toContain` on its text. Each check drives the mounted panel through the
// fixture IPC and reads what a person (or the backend) would see: the copied
// report, the argv that reached `cmd_manvi_run_action`, the journal, the
// launch channel, the IPC log, and the rendered sections.
//
// Expected sentences and counts come from the owning modules
// (`formatSectionCount`, `formatDeadCodeStatus`, `coverageGap`, ...), so these
// checks pin that the panel *uses* the owner and prints what it says; the
// owners' own wording is asserted in their unit tests.
import { get } from "svelte/store";
import { repoStore } from "../src/lib/stores/repoStore";
import { harnessStore } from "../src/lib/stores/harnessStore";
import { interfaceStore } from "../src/lib/stores/interfaceStore";
import { resetScanFailuresForTest } from "../src/lib/runtime/autoScan";
import { terminalLaunchRequests } from "../src/lib/terminal/launchRequests";
import { PROVIDER_LABELS } from "../src/lib/workbench/taskHandoff";
import { formatSectionCount } from "../src/lib/health/counts";
import { formatDeadCodeStatus, coverageGap } from "../src/lib/health/report";
import { hostLoadStatusFixture, idleReportFixture, leaseStatusFixture, previousBootFixture, procViewFixture } from "./hostLoadFixture.ts";
import { refreshHostLoad } from "../src/lib/stores/hostLoadStore";
import { refreshHostRelief, resetHostReliefActionForTests } from "../src/lib/health/hostRelief";
import { refreshTerminalIncidents, resetTerminalIncidentsForTests } from "../src/lib/health/terminalIncidents";
import { refreshSessionLedger } from "../src/lib/terminal/sessionLedger";
import { DEFAULT_MANVI_STEWARD_SETTINGS, EMPTY_MANVI_STEWARD_STATUS, refreshManviSteward, resolveEffectiveStewardPolicy } from "../src/lib/stores/stewardStore";
import { manviFocusRequest, takeManviFocus } from "../src/lib/ui/manviFocus";
import { formatAuditCoverage, dependabotBadgeClass } from "../src/lib/health/format";

const REPO = "/fixture/GitPulse";

export async function runHealthChecks(ctx) {
  const { check, root, section, has, flat, wait, until, button, header, agentBar, rescan, ipcLog, aiCalls, runs, knobs, tick, healthReport, secretsReport, remount, detach, attach, setAutoScanSettleMsForTest, AUTO_SCAN_SETTLE_MS, setMode, setGithub } = ctx;

  const copied = [];
  const setClipboard = writeText => window.__gpStubs.set("clipboard", { writeText });
  setClipboard(async text => { copied.push(text); });
  const journal = kind => {
    harnessStore.activateRepository(REPO);
    return get(harnessStore).actions.filter(action => action.kind === kind);
  };
  const calls = (from, prefix) => ipcLog.slice(from).filter(entry => entry.cmd.startsWith(prefix));
  const scanCalls = path => ipcLog.filter(entry => entry.cmd === "cmd_scan_deps_health" && entry.args.repoPath === path).length;
  // What the app does on a repository switch: its views are keyed on the open
  // repository, so the old panel is destroyed and a new one mounted.
  const switchTo = async path => { await detach(); await repoStore.openRepo(path); await attach(); await wait(); await wait(); };
  const settled = () => !button("Scan local").disabled && !button("Check GitHub alerts").disabled;
  const settle = async () => { await until(settled); await wait(120); };
  const aiResult = text => ({
    text, reasoning: "", model: "fixture-model", base_url: "http://fixture", context_window: 0, context_source: "fixture", prompt_tokens: 1, completion_tokens: 1,
    truncated: false, diff_truncated: false, diff_used_bytes: 0, diff_total_bytes: 0, elapsed_ms: 1,
    budget: { planned_by_harness: false, before_tokens: 0, threshold_tokens: 0, insufficient: false, calibration_samples: 0 }, warnings: [],
  });
  const done = result => ({ command: "", gated: true, policy: null, timed_out: false, truncated: false, truncation_reason: null, duration_ms: 5, exit_code: 0, stdout_tail: "", stderr_tail: "", ...result });
  const reset = () => {
    Object.assign(knobs, { scanDelay: 0, deps: null, dead: null, secrets: null, fixHandler: null, runHandler: null, runDelay: 0, openFail: false, severity: "HIGH" });
    runs.length = 0;
    aiCalls.length = 0;
  };
  const noScans = () => ipcLog.filter(entry => ["cmd_scan_coverage", "cmd_storage_scan"].includes(entry.cmd)).length === 0;
  const secretsScans = path => ipcLog.filter(entry => entry.cmd === "cmd_scan_secrets" && entry.args.repoPath === path).length;
  const finding = i => ({
    rule_id: "betterleaks.github-pat", rule_name: "github-pat", path: `src/secret-${i}.env`, line: i + 1,
    confidence: "high", location: "tracked", secret_group: i + 1,
  });
  const runButton = () => agentBar().querySelector('button[aria-label^="Run "]');
  // Run asks for repository trust (cmd_repository_trust, terminal/launchRequests.ts
  // `ensureTrusted`) before it files its request on the launch channel (d6ee10745),
  // so the request lands after that round trip, not on the click's own tick. Wait
  // for it (bounded); a launch that never arrives leaves the check after it to fail
  // and say so, rather than ending the page.
  const startLaunch = async () => { runButton().click(); await until(() => get(terminalLaunchRequests) !== null).catch(() => {}); };

  try {
    // The page leaves the GitPulse tab active in its last findings state.
    await switchTo(REPO);
    reset();
    setMode("findings");
    setGithub("alerts");
    await rescan("findings");
    button("Check GitHub alerts").click();
    await until(() => !!section("dependabot")?.querySelector("table"));
    await settle();

    // ---- The copied report, and the report the model is sent -------------------
    button("Copy report").click();
    await until(() => copied.length > 0);
    const copiedReport = copied.at(-1);
    check("the copied report carries both GitHub check times", () =>
      copiedReport.includes("Dependabot checked at:") && copiedReport.includes("Code scanning checked at:"));
    check("the copied report carries the dead-code table the panel shows", () =>
      copiedReport.includes("unused_0") && copiedReport.includes("unused_1"));
    check("the copied report is the one for this repository", () => copiedReport.includes(REPO));

    // ---- Remediation plan --------------------------------------------------------
    knobs.fixHandler = () => aiResult("1. Audit: `npm audit`\n2. Update: `npm update`");
    button("Fix with Manvi").click();
    await until(() => !!section("plan") && has(section("plan"), "Run all steps"));
    check("the model is sent exactly the report that Copy report copies", () => aiCalls.length === 1 && aiCalls[0].report === copiedReport && aiCalls[0].repoPath === REPO);
    knobs.runHandler = (argv) => done({
      command: argv.join(" "),
      ...(argv[1] === "audit" ? { exit_code: 1, stderr_tail: "ERR-LINE", stdout_tail: "OUT-LINE" } : { stdout_tail: "updated" }),
    });
    const stepJournal = journal("remediation-step").length;
    button("Run all steps").click();
    await until(() => has(section("plan"), "Try again"));
    await wait(120);
    check("run all stops at the first failing step", () => runs.length === 1 && runs[0].args.join(" ") === "npm audit");
    check("a remediation step reaches the backend under the health kind with its own argv", () =>
      runs[0].actionKind === "health" && runs[0].repoPath === REPO);
    check("a remediation step is journaled as a failure", () =>
      journal("remediation-step").length === stepJournal + 1 && journal("remediation-step").at(-1).ok === false);
    check("a failed step keeps both streams, labelled", () =>
      ["stderr:", "ERR-LINE", "stdout:", "OUT-LINE"].every(part => has(section("plan"), part)));
    runs.length = 0;
    knobs.runHandler = (argv) => done({ command: argv.join(" "), stdout_tail: "fine" });
    button("Run all steps").click();
    await until(() => runs.length === 2 && !button("Run all steps")?.disabled);
    await wait(120);
    check("run all runs every step in order when they pass", () => runs.map(run => run.args.join(" ")).join("|") === "npm audit|npm update");
    // A step that settles after the user left is still journaled, and a batch
    // does not go on to run its remaining steps against the next repository.
    knobs.runDelay = 300;
    runs.length = 0;
    const staleJournal = journal("remediation-step").length;
    button("Run all steps").click(); await tick(); await wait();
    await switchTo("/fixture/Other");
    await new Promise(resolve => setTimeout(resolve, 900));
    await switchTo(REPO);
    knobs.runDelay = 0;
    check(`a batch abandoned by a repository switch stops after the step in flight (ran ${runs.map(run => run.args.join(" "))})`, () => runs.length === 1);
    check("the step that settled after the switch is still journaled", () => journal("remediation-step").length === staleJournal + 1);
    await rescan("findings");

    button("Fix with Manvi").click();
    await until(() => !!section("plan") && has(section("plan"), "Rescan health"));
    repoStore.setTerminalOpen(false);
    [...section("plan").querySelectorAll("button")].find(node => node.textContent.trim() === "Terminal").click(); await tick();
    check("the plan opens the terminal beside it, not instead of it", () =>
      get(repoStore).terminalOpen === true && !!section("plan") && has(section("plan"), "Run all steps"));
    const scansBeforeRescan = scanCalls(REPO);
    button("Rescan health").click();
    await settle();
    check("the plan's Rescan health rescans", () => scanCalls(REPO) === scansBeforeRescan + 1);
    check("a rescan supersedes the plan it was written against", () => !section("plan"));

    // ---- Coding-agent launch: the shared channel, the dock, and cancellation ---
    repoStore.setTerminalOpen(false);
    await startLaunch();
    check("Run files one request on the shared launch channel for this checkout", () => {
      const request = get(terminalLaunchRequests);
      return !!request && request.repoPath === REPO && request.launcher === "claude" && request.prompt.includes(REPO);
    });
    check("the terminal dock opens before the launch is awaited", () => get(repoStore).terminalOpen === true && has(agentBar(), "Opening agent terminal…"));
    terminalLaunchRequests.take(REPO).complete(); await wait();
    check("a claimed launch reports the session as opened", () =>
      has(agentBar(), `${PROVIDER_LABELS.claude} session opened in the terminal. Rescan health after it finishes.`));
    await startLaunch();
    terminalLaunchRequests.take(REPO).complete("Fixture launch refused"); await wait();
    check("a refused launch says why", () => has(agentBar().querySelector('[role="alert"]'), "Fixture launch refused"));
    await startLaunch();
    check("a launch is pending before the repository changes", () => get(terminalLaunchRequests) !== null);
    await switchTo("/fixture/Other");
    check("a repository switch aborts the pending launch", () => get(terminalLaunchRequests) === null && !has(root, "Opening agent terminal…"));
    await switchTo(REPO);
    // A host that keeps the panel mounted: the panel itself aborts on a switch.
    await startLaunch();
    await repoStore.openRepo("/fixture/Other"); await wait();
    check("an unkeyed panel aborts the pending launch itself on a repository switch", () => get(terminalLaunchRequests) === null && !has(root, "Opening agent terminal…"));
    await switchTo(REPO);
    await startLaunch();
    check("the channel is free for the next launch after an aborted one", () => get(terminalLaunchRequests) !== null);
    terminalLaunchRequests.take(REPO).complete(); await wait();
    button("Copy health agent prompt").click(); await wait();
    check("Copy prompt copies the prompt for this repository", () => copied.at(-1).includes(REPO));
    await until(() => !!button("Copy health agent prompt"));
    const execBefore = document.execCommand;
    setClipboard(async () => { throw new Error("fixture denied"); });
    document.execCommand = () => false;
    button("Copy health agent prompt").click(); await wait();
    check("a refused prompt copy says so and opens the preview to copy from", () =>
      has(agentBar(), "Couldn't copy the prompt. Open Preview prompt and copy it from there.") && !!agentBar().querySelector('button[aria-expanded="true"]'));
    document.execCommand = execBefore;
    setClipboard(async text => { copied.push(text); });

    // ---- Local scans stay local; GitHub checks are the only credentialed path ---
    let mark = ipcLog.length;
    button("Scan local").click();
    await settle();
    check("a local scan never touches the GitHub CLI", () => calls(mark, "cmd_github").length === 0 && calls(mark, "cmd_scan_deps_health").length === 1);
    mark = ipcLog.length;
    button("Check GitHub alerts").click();
    await settle();
    check("the explicit check asks for both feeds", () =>
      calls(mark, "cmd_github_dependabot_alerts").length === 1 && calls(mark, "cmd_github_code_scanning_alerts").length === 1);
    check("the check button's permission note exists and says what the check uses", () => {
      const note = root.querySelector(`#${CSS.escape(button("Check GitHub alerts").getAttribute("aria-describedby"))}`);
      return !!note && has(note, "uses the GitHub CLI, its credentials, and the network");
    });
    check("the freshness is a machine timestamp on the always-visible summary line", () => {
      const summaryLine = root.querySelector("[data-health-github-freshness] summary");
      const time = summaryLine?.querySelector("time");
      return !!time && new Date(time.getAttribute("datetime")).toISOString() === time.getAttribute("datetime")
        && has(summaryLine, "last checked") && has(summaryLine, "may be cached")
        && !!summaryLine.querySelector('[role="status"]');
    });
    interfaceStore.setAutoScanGithubAlerts(false);
    mark = ipcLog.length;
    await switchTo("/fixture/NoAuto");
    await wait(300);
    check("with the preference off a new repository makes no GitHub request and says nothing was checked", () =>
      calls(mark, "cmd_github").length === 0 && has(section("dependabot"), "Not checked") && has(section("code-scanning"), "Not checked"));
    interfaceStore.setAutoScanGithubAlerts(true);
    mark = ipcLog.length;
    await switchTo("/fixture/Auto");
    await wait(300);
    check("with the preference on, opening a repository checks its alerts once", () =>
      calls(mark, "cmd_github_dependabot_alerts").length === 1 && calls(mark, "cmd_github_code_scanning_alerts").length === 1);
    await switchTo(REPO);
    // A request that failed and a CLI that is missing are different facts, and
    // both alert sections say so.
    for (const id of ["dependabot", "code-scanning"]) {
      setGithub("throws");
      button("Check GitHub alerts").click();
      await until(() => has(section(id), "Couldn't fetch"));
      check(`${id}: a failed request is not told to install the CLI`, () => has(section(id), "Fixture IPC failure") && !has(section(id), "Install the gh CLI"));
      setGithub("unavailable");
      button("Check GitHub alerts").click();
      await until(() => has(section(id), "gh: command not found"));
      check(`${id}: a refusal from a missing CLI is told to install it`, () => has(section(id), "Install the gh CLI"));
      setGithub("no-cli");
      button("Check GitHub alerts").click();
      await until(() => has(section(id), "to fetch") && !has(section(id), "Couldn't fetch"));
      check(`${id}: a missing CLI without an error says so for this slug`, () => has(section(id), "Install the gh CLI") && has(section(id), "owner/repo"));
    }
    setGithub("alerts");
    button("Check GitHub alerts").click();
    await until(() => !!section("dependabot")?.querySelector("table"));
    await settle();

    // ---- Scan lifecycle: one scan per visit, cache, no foreign data -------------
    // Earlier checks failed scans on purpose, some on repositories used below. A
    // failure holds automatic scans off (checked in the last block), so start
    // from none rather than let those leak into these checks.
    resetScanFailuresForTest();
    const visits = scanCalls("/fixture/Visit");
    const secretVisits = secretsScans("/fixture/Visit");
    await switchTo("/fixture/Visit");
    await wait(400);
    check("opening a repository scans it exactly once", () => scanCalls("/fixture/Visit") === visits + 1, () => scanCalls("/fixture/Visit") - visits);
    // The palette's "Scan dependencies and secrets" replaced two commands by
    // opening this panel (palette/catalog.test.ts pins that it does), so opening
    // the panel has to be what starts BOTH scans.
    check("opening Health starts the secrets scan together with the dependency scan, once each", () =>
      secretsScans("/fixture/Visit") === secretVisits + 1 && scanCalls("/fixture/Visit") === visits + 1,
      () => `secrets ${secretsScans("/fixture/Visit") - secretVisits}, dependencies ${scanCalls("/fixture/Visit") - visits}`);
    knobs.scanDelay = 700;
    const beforeRevisit = scanCalls(REPO);
    await switchTo("/fixture/Other");
    await switchTo(REPO);
    // The dependency audit of a repository scanned a moment ago is still the
    // answer (runtime/autoScan.ts owns "a moment"): a revisit shows it and runs
    // no second audit. The rule's other side, a stale cache, is checked below.
    await wait(300);
    check("a revisit inside the freshness window shows the cached report and runs no new audit", () =>
      !!section("summary") && scanCalls(REPO) === beforeRevisit, () => scanCalls(REPO) - beforeRevisit);
    await settle();
    await switchTo("/fixture/Fresh");
    check("a repository with nothing cached shows none of the previous repository's findings", () =>
      !section("summary") && !section("vulnerabilities") && !has(root, "unused_0"));
    await settle();
    check("and shows its own report once its scan lands", () => !!section("summary"));
    // The same switch without a remount, for a host that keeps the panel mounted:
    // the panel clears the previous repository's data itself.
    knobs.scanDelay = 700;
    await repoStore.openRepo("/fixture/Fresh3"); await wait(100);
    check("an unkeyed panel clears the previous repository's data while the new one scans", () =>
      !section("summary") && !has(root, "unused_0"));
    await settle();
    knobs.scanDelay = 0;
    await switchTo(REPO);
    await settle();
    knobs.scanDelay = 700;
    button("Scan local").click(); await tick(); await wait();
    check("a rescan keeps the report on screen while it runs", () => !!section("summary") && button("Scan local").disabled);
    await settle();
    knobs.scanDelay = 0;

    // ---- Failure separation -----------------------------------------------------
    knobs.openFail = true;
    button("Open the advisory for pkg-1").click();
    await until(() => has(root, "Fixture opener refused"));
    check("a link that fails to open is reported without replacing the report", () => !!section("summary") && !!section("vulnerabilities"));
    knobs.openFail = false;
    button("Scan local").click();
    await settle();
    check("a new scan clears the stale action error", () => !has(root, "Fixture opener refused"));
    check("Dependabot severities of any casing tint the header badge by the shared normalizer", () => {
      const badge = [...header().querySelectorAll("span")].find(node => node.textContent.includes("Dependabot"));
      return !!badge && badge.className.includes(dependabotBadgeClass([{ severity: "high" }]));
    });
    knobs.severity = "Critical";
    button("Check GitHub alerts").click(); await settle();
    check("a mixed-case critical alert tints like critical", () => {
      const badge = [...header().querySelectorAll("span")].find(node => node.textContent.includes("Dependabot"));
      return !!badge && badge.className.includes(dependabotBadgeClass([{ severity: "critical" }]));
    });
    knobs.severity = "MODERATE";
    button("Check GitHub alerts").click(); await settle();
    check("a moderate alert tints differently from a high one", () => {
      const badge = [...header().querySelectorAll("span")].find(node => node.textContent.includes("Dependabot"));
      return !!badge && badge.className.includes(dependabotBadgeClass([{ severity: "moderate" }])) && dependabotBadgeClass([{ severity: "moderate" }]) !== dependabotBadgeClass([{ severity: "high" }]);
    });
    knobs.severity = "HIGH";
    button("Check GitHub alerts").click(); await settle();
    setMode("malformed");
    button("Scan local").click(); await settle();
    check("a payload the parser refuses is reported, and the panel is usable again", () => has(root, "omitted scanner presence") && !button("Scan local").disabled);
    await rescan("findings");

    // ---- Dead code: each answer is told apart -----------------------------------
    const deadAnswer = over => () => ({ source_freshness: { fresh: true, generation_id: 12 }, available: true, reason: null, items: [], total: 0, shown: 0, truncated: false, rungs: { deterministic: 0, high: 0, speculative: 0, filtered_out: 0 }, ...over });
    knobs.dead = deadAnswer({ available: false, reason: "index is stale" });
    await rescan("findings");
    check("a dead-code check that could not run is not read as finding nothing", () =>
      has(section("dead-code"), "Dead-code check couldn't run: index is stale") && has(section("dead-code"), "not the same as finding no unreferenced symbols"));
    knobs.dead = deadAnswer({});
    await rescan("findings");
    check("an answered, empty graph says there are no candidates", () => has(section("dead-code"), "No dead-code candidates in the indexed graph."));
    knobs.dead = deadAnswer({ truncated: true, total: 5 });
    await rescan("findings");
    check("an empty answer from a truncated query is not an all-clear", () => has(section("dead-code"), "stopped at its token budget before returning anything; this is not an all-clear."));
    knobs.dead = null;
    await rescan("findings");
    check("the dead-code heading counts the observed total with the truncation marker", () =>
      has(section("dead-code").querySelector("h3"), formatSectionCount({ shown: 2, total: 14, atLeast: true })));
    check("exempt rows carry their reason and the others the shared status wording", () => {
      const cells = [...section("dead-code").querySelectorAll("tbody tr td:last-child")].map(flat);
      return cells.includes(formatDeadCodeStatus({ is_exempt: true, exemption_reason: "public API" }))
        && cells.includes(formatDeadCodeStatus({ is_exempt: false, exemption_reason: null }));
    });

    // ---- Counts: observed totals, never the surviving rows ------------------------
    await rescan("huge");
    const heading = id => flat(section(id).querySelector("h3"));
    check("the vulnerability heading carries the observed total and what it shows", () =>
      heading("vulnerabilities").includes(formatSectionCount({ shown: 400, total: 1200 })));
    root.querySelector('[aria-label="Vulnerability scope"] button:nth-child(2)').click(); await tick();
    check("a capped scan's direct count is a floor, never a total", () =>
      heading("vulnerabilities").includes(formatSectionCount({ shown: 134, total: 134, atLeast: true, qualifier: "direct" })), () => heading("vulnerabilities"));
    root.querySelector('[aria-label="Vulnerability scope"] button:nth-child(1)').click(); await tick();
    check("the outdated heading counts the observed total", () => heading("outdated").includes(formatSectionCount({ shown: 400, total: 1200 })));
    await rescan("hostile");
    button("Copy report").click(); await until(() => copied.at(-1)?.includes("Repository: "));
    check("the copied report carries an incomplete dead-code walk", () => copied.at(-1).includes("170746 of 331397"));
    await rescan("findings");
    check("the outdated section is headed as npm-only", () => has(section("outdated").querySelector("h3"), "Outdated npm packages"));
    check("the target census is worded by its owner in the vulnerabilities section", () =>
      flat(section("vulnerabilities").querySelector('[data-testid="audit-coverage"]')) === `${formatAuditCoverage({ found: 2, audited: 1, unaudited: ["cargo:Cargo.lock"] })}.`);
    check("an ecosystem is a definition list that says how many artifacts it is not showing", () => {
      const entries = [...section("packages").querySelectorAll("dl dd ul li")].map(flat);
      return flat(section("packages").querySelector("dl dt")) === "cargo" && entries.length === 5 && entries[4] === "+32 more" && entries.every(entry => !entry.includes(","));
    });
    const failing = () => {
      const report = healthReport();
      return { ...report, scanners_ran: ["npm"], audit_complete: false, vulnerabilities: [], audit: { info: 0, low: 0, moderate: 0, high: 0, critical: 0, unknown: 0, total: 0 },
        issues: [{ severity: "error", code: "audit_failed", message: "npm audit exited 1", path: "package.json" }] };
    };
    knobs.deps = failing;
    await rescan("findings");
    check("a scanner that ran and failed is named, not only one that is missing", () =>
      has(section("vulnerabilities"), `Local audit incomplete (${coverageGap(failing())}); no all-clear is available.`) && coverageGap(failing()).includes("failed: npm audit"));
    knobs.deps = null;
    await rescan("findings");
    check("Health never scans coverage or storage itself", noScans);

    // ---- Secrets: a section of Health, with Health's agent bar -------------------
    check("Health scans secrets once per repository, never again on a local rescan or a remount", () =>
      secretsScans(REPO) === 1 && secretsScans("/fixture/Other") === 1);
    check("a clean secrets scan reads as clear in the summary", () =>
      has(section("summary"), "Secrets none") && has(section("secrets"), "No secrets reported"));
    // The in-process engine found nothing and Kingfisher never ran: no finding,
    // and nothing corroborated, so the facet is not clear either.
    knobs.secrets = () => secretsReport([], { state: "not_run" });
    button("Rescan secrets").click();
    await until(() => !button("Rescan secrets").disabled && has(section("secrets"), "No known secret shapes matched"));
    await wait();
    check("an uncorroborated clean secrets scan reads as none matched, never clear", () =>
      has(section("summary"), "Secrets none matched") && !has(section("secrets"), "No secrets reported"));
    knobs.secrets = () => {
      const findings = Array.from({ length: 12 }, (_, i) => finding(i));
      return { ...secretsReport(findings) };
    };
    button("Rescan secrets").click();
    await until(() => !button("Rescan secrets").disabled && section("secrets").querySelectorAll("tbody tr").length > 0);
    await wait();
    check("secret findings raise the Health verdict and name the facet", () =>
      has(section("summary"), "Secrets 12 found"));
    check("secret findings open on the first 5 rows", () =>
      section("secrets").querySelectorAll("tbody tr").length === 5 && has(section("secrets"), "Show all 12 findings"));
    section("secrets").querySelector("[data-list-preview-toggle]").click(); await tick();
    check("Show all reveals every finding", () => section("secrets").querySelectorAll("tbody tr").length === 12);
    button("Fix with agent").click(); await wait();
    check("Fix with agent selects the secrets task and opens its prompt for review", () =>
      agentBar().querySelector('select[aria-label="Health agent task"]').value === "secrets"
        && agentBar().querySelector("textarea").value.includes("SECRETS SCAN")
        && has(agentBar(), "Attaches the secrets scan shown below")
        && document.activeElement === runButton());
    check("Fix with agent launches nothing on its own", () => get(terminalLaunchRequests) === null);
    await startLaunch();
    check("Run sends the secrets scan on screen, by rule, path and line", () => {
      const request = get(terminalLaunchRequests);
      return !!request && request.repoPath === REPO
        && request.prompt.includes("- [Tracked] src/secret-11.env:12 — github-pat (betterleaks.github-pat), high confidence")
        && request.prompt.includes("Never print, echo, log, paste or commit a secret value");
    });
    terminalLaunchRequests.take(REPO).complete(); await wait();
    knobs.secrets = null;
    button("Rescan secrets").click();
    await until(() => !button("Rescan secrets").disabled);
    await wait();

    // ---- Automatic scans wait for the pane to settle (runtime/autoScan.ts) -------
    // The checks above run with no settle so they can stay about their own
    // subject; these run with the real one. A scan nobody looked at is work thrown
    // away, so a visit shorter than the settle must start neither scan, a fresh
    // result must start neither, and a click is never made to wait.
    setAutoScanSettleMsForTest(null);
    const pastSettle = () => wait(AUTO_SCAN_SETTLE_MS + 400);
    const both = path => `secrets ${secretsScans(path)}, dependencies ${scanCalls(path)}`;
    const counts = path => [secretsScans(path), scanCalls(path)].join("/");
    try {
      // A visit of ~170 ms (switchTo's own waits), left before the settle.
      await switchTo("/fixture/Brief");
      await detach();
      await pastSettle();
      check("a visit shorter than the settle starts no scan at all", () => counts("/fixture/Brief") === "0/0", () => both("/fixture/Brief"));

      // The same repository again, and this time it stays.
      await attach(); await wait();
      check("a pane that has just mounted has not started a scan yet", () => counts("/fixture/Brief") === "0/0", () => both("/fixture/Brief"));
      await pastSettle();
      check("staying past the settle starts each scan exactly once, not once per visit", () => counts("/fixture/Brief") === "1/1", () => both("/fixture/Brief"));

      // A valid result starts nothing, on any number of returns.
      await remount(); await wait();
      await remount(); await pastSettle();
      check("returning to a repository with a fresh result starts no scan", () => counts("/fixture/Brief") === "1/1", () => both("/fixture/Brief"));
      check("and shows that result at once", () => !!section("summary") && !!section("secrets"));

      // Rapid A, B, A while the panel stays mounted: only the last survives.
      await repoStore.openRepo("/fixture/SwitchA"); await wait(200);
      await repoStore.openRepo("/fixture/SwitchB"); await wait(200);
      await repoStore.openRepo("/fixture/SwitchA");
      await pastSettle();
      check("rapid A to B to A scans A once and B never", () =>
        counts("/fixture/SwitchA") === "1/1" && counts("/fixture/SwitchB") === "0/0",
        () => `A ${both("/fixture/SwitchA")}; B ${both("/fixture/SwitchB")}`);

      // A click is immediate, and the wait it ended does not scan a second time.
      await switchTo("/fixture/Clicked");
      button("Scan local").click();
      button("Rescan secrets").click();
      await tick(); await wait(120);
      check("a click scans at once, without waiting for the settle", () => counts("/fixture/Clicked") === "1/1", () => both("/fixture/Clicked"));
      await pastSettle();
      check("and the settle it cut short does not scan again", () => counts("/fixture/Clicked") === "1/1", () => both("/fixture/Clicked"));

      // Leaving mid-scan keeps the result: the work that started is not thrown away.
      knobs.scanDelay = 600;
      knobs.secrets = () => new Promise(resolve => setTimeout(() => resolve(secretsReport()), 600));
      await switchTo("/fixture/Leaver");
      await wait(AUTO_SCAN_SETTLE_MS + 250);
      check("both scans start once the pane has stayed", () => counts("/fixture/Leaver") === "1/1", () => both("/fixture/Leaver"));
      await detach();
      await wait(1000);
      await attach(); await pastSettle();
      knobs.scanDelay = 0;
      knobs.secrets = null;
      check("a scan finished after leaving is cached, so the return starts none", () => counts("/fixture/Leaver") === "1/1", () => both("/fixture/Leaver"));

      // Back while the first scans are still running: they are joined, not repeated.
      knobs.scanDelay = 2500;
      knobs.secrets = () => new Promise(resolve => setTimeout(() => resolve(secretsReport()), 2500));
      await switchTo("/fixture/Rejoin");
      await wait(AUTO_SCAN_SETTLE_MS + 250);
      check("the long scans are running", () => counts("/fixture/Rejoin") === "1/1", () => both("/fixture/Rejoin"));
      await detach();
      await wait(300);
      await attach(); await wait(400);
      check("a return while they run joins them and starts neither again", () => counts("/fixture/Rejoin") === "1/1", () => both("/fixture/Rejoin"));
      await until(() => !!section("summary") && !!section("secrets")?.querySelector('[data-testid="secrets-verdict"]'));
      await pastSettle();
      knobs.scanDelay = 0;
      knobs.secrets = null;
      check("and shows their results, with no later second scan", () => counts("/fixture/Rejoin") === "1/1", () => both("/fixture/Rejoin"));

      // A failed scan is not a scanned repository.
      setMode("failed");
      await switchTo("/fixture/Failing");
      await pastSettle();
      check("a failed audit is reported", () => has(root, "Fixture health scan failed"));
      check("the failure says automatic scanning is paused and that a click retries", () =>
        has(root, "Automatic scanning is paused after this failure") && has(root, "Rescan tries now."));
      const failedOnce = scanCalls("/fixture/Failing");
      const realNow = Date.now;
      await remount(); await pastSettle();
      // The visit that follows a failure is not another scan into the same failure.
      check("a failed audit is not retried automatically on the next visit", () =>
        scanCalls("/fixture/Failing") === failedOnce, () => both("/fixture/Failing"));
      check("and the next visit still says the audit failed, never a clean report or 'not scanned yet'", () =>
        has(root, "Fixture health scan failed") && has(root, "Automatic scanning is paused") && !section("summary"));
      button("Scan local").click(); await tick(); await wait(150);
      check("a click retries at once", () => scanCalls("/fixture/Failing") === failedOnce + 1, () => both("/fixture/Failing"));
      setMode("findings");
      Date.now = () => realNow() + 6 * 60_000;
      try {
        await remount(); await wait(300);
        check("once the interval has passed the next visit waits for the settle, not for a click", () =>
          scanCalls("/fixture/Failing") === failedOnce + 1, () => both("/fixture/Failing"));
        await pastSettle();
        check("and then scans again", () => scanCalls("/fixture/Failing") === failedOnce + 2 && !!section("summary"), () => both("/fixture/Failing"));
      } finally {
        Date.now = realNow;
      }

      // A result older than the freshness window is stale: it stays on screen
      // through the wait and through the scan, and is then scanned again.
      await switchTo("/fixture/Aged");
      await pastSettle();
      const agedScans = counts("/fixture/Aged");
      Date.now = () => realNow() + 6 * 60_000;
      try {
        await remount(); await wait(300);
        check("a stale result still waits for the settle", () => counts("/fixture/Aged") === agedScans, () => both("/fixture/Aged"));
        check("and the stale report stays on screen during the wait", () => !!section("summary") && !button("Scan local").disabled);
        knobs.scanDelay = 900;
        await wait(AUTO_SCAN_SETTLE_MS - 300 + 250);
        check("and stays on screen while the fresh scan runs", () =>
          !!section("summary") && button("Scan local").disabled && scanCalls("/fixture/Aged") === 2);
        await settle();
        knobs.scanDelay = 0;
        check("and is then scanned again", () => counts("/fixture/Aged") === "2/2", () => both("/fixture/Aged"));
      } finally {
        Date.now = realNow;
      }
    } finally {
      setAutoScanSettleMsForTest(0);
      knobs.scanDelay = 0;
      knobs.secrets = null;
      setMode("findings");
    }
  } finally {
    window.__gpStubs.clear("clipboard");
    reset();
  }
}

/**
 * Health > Host load: "Before the last restart", rendered. The status is the
 * typed fixture from hostLoadFixture.ts; `refreshHostLoad` is the same read the
 * card's own timer makes, called here so a scenario does not wait four seconds.
 */
export async function runHostLoadChecks(ctx) {
  const { check, root, section, has, flat, wait, until, tick, knobs, remount } = ctx;
  const DROP_TEXT = "dropped while the trace write was blocked or failing, so this history has gaps";
  const previous = () => root.querySelector('[data-testid="host-load-previous-boot"]');
  const card = () => section("host-load");
  const show = async status => {
    knobs.hostLoad = () => status;
    knobs.hostLoadLeases = () => leaseStatusFixture();
    knobs.hostLoadIdle = () => idleReportFixture();
    await refreshHostLoad();
    await tick();
    await wait(120);
  };
  const overflows = node => node.scrollWidth > node.clientWidth + 1;
  try {
    await until(() => !!card());
    // A calm host with no previous boot: nothing about a restart at all.
    await show({ ...hostLoadStatusFixture(), previous_boot: null, problems: [] });
    check("with no previous boot there is no 'Before the last restart' block", () =>
      !previous() && !has(card(), "Before the last restart"));
    check("with no previous boot and no drops the card shows no problem line", () =>
      !has(card(), "dropped while the trace write"));

    // The previous boot, three readings, seven dropped, and the sampler saying drops are happening.
    const problem = "trace: 4 reading(s) dropped while the trace write was blocked or failing (last 2 s ago); the ring has a gap";
    await show({ ...hostLoadStatusFixture(), previous_boot: previousBootFixture(7), problems: [problem] });
    check("a previous boot renders under its heading", () =>
      !!previous() && previous().querySelector("h4")?.textContent.trim() === "Before the last restart");
    check("the dropped count is stated, with the gap it leaves", () =>
      has(previous(), `7 readings were ${DROP_TEXT}`));
    check("the dropped line is the first line of the block", () =>
      previous().querySelector("p")?.textContent.includes("7 readings were dropped"));
    check("the block states when the boot ended and how long its last readings span", () =>
      has(previous(), "its last 3 readings span 2 s") && /Ended .+; its last 3 readings/.test(flat(previous())));
    check("the block names the highest memory pressure", () =>
      has(previous(), "Highest memory pressure: critical."));
    check("the block says launches were refused", () =>
      has(previous(), "Governor: severe, launches were refused"));
    check("the block reports swap, load, disk and heat peaks as numbers", () =>
      has(previous(), "Swap used, at most 16.0 GB")
        && has(previous(), "at most 0.91 of the limit")
        && has(previous(), "1-minute load, at most 16.5")
        && has(previous(), "Free disk, at least 42.0 GB")
        && has(previous(), "Thermal state, worst fair"));
    check("the last readings table has the three records, with the refused one marked", () => {
      const rows = [...previous().querySelectorAll("tbody tr")];
      return rows.length === 3 && rows[2].textContent.includes("severe: swap") && rows[2].textContent.includes("(refusing)") && !rows[0].textContent.includes("(refusing)");
    });
    check("the table's last readings show swap and load per row", () => {
      const cells = [...previous().querySelectorAll("tbody tr")[0].querySelectorAll("td")].map(td => td.textContent.trim());
      return cells.length === 7 && cells[3] === "10.0 GB" && cells[4] === "14.5" && cells[5] === "42.0 GB";
    });
    check("the sampler's own 'readings dropped' problem line is shown while drops are happening", () =>
      has(card(), problem) && [...card().querySelectorAll("p.text-warn")].some(p => p.textContent.includes("the ring has a gap")));
    check("the previous-boot block does not widen the card", () =>
      !overflows(card()) && previous().getBoundingClientRect().right <= card().getBoundingClientRect().right + 1);

    // Zero dropped: the block is there and the dropped line is not.
    await show({ ...hostLoadStatusFixture(), previous_boot: previousBootFixture(0), problems: [] });
    check("with nothing dropped the block renders without a dropped line", () =>
      !!previous() && !has(previous(), "dropped while the trace write") && has(previous(), "Ended "));
    check("with nothing dropped the card shows no problem line", () =>
      card().querySelectorAll("p.text-warn").length === 0);
    // One dropped reading is singular.
    await show({ ...hostLoadStatusFixture(), previous_boot: previousBootFixture(1), problems: [] });
    check("one dropped reading reads as singular", () =>
      has(previous(), "1 reading was dropped") && !has(previous(), "1 readings"));

    // The boot's trace couldn't be read: the reason, in the warning colour, and no table.
    await show({ ...hostLoadStatusFixture(), previous_boot: { ...previousBootFixture(0), error: "the ring file is truncated", records: [] }, problems: [] });
    check("an unreadable previous boot says why and shows no table or peaks", () =>
      has(previous(), "The last boot's trace couldn't be read: the ring file is truncated.")
        && previous().querySelector("tbody") === null && !has(previous(), "Swap used, at most")
        && previous().querySelector("p.text-warn") !== null);

    // Build slots and idle sessions read their own commands, and a count
    // that was read says so.
    await show({ ...hostLoadStatusFixture(), previous_boot: null, problems: [] });
    await until(() => !!root.querySelector('[data-testid="host-load-lease-capacity"]'));
    check("the Build slots block states the effective slot count", () =>
      has(root.querySelector('[data-testid="host-load-lease-capacity"]'), "4 of 4 build slots may run."));
    check("a clean lease read says no build ran unleased and none holds no slot", () =>
      has(root.querySelector('[data-testid="host-load-lease-misses"]'), "No build ran without a lease")
      && has(root.querySelector('[data-testid="host-load-lease-unleased"]'), "Every running heavy build holds a slot"));
    check("the Idle sessions summary says how many sessions are not known either way", () =>
      has(root.querySelector('[data-testid="host-load-idle-summary"]'), "0 idle for 15 min or more, 0 not known either way"));
    // And back to none: the block goes.
    await show({ ...hostLoadStatusFixture(), previous_boot: null, problems: [] });
    check("returning to no previous boot removes the block", () => !previous());

    // Which session is writing to disk fastest. The rate is a floor and names
    // a session, never a folder.
    const fastest = () => root.querySelector('[data-testid="host-load-fastest-writer"]');
    const rate = v => ({ status: "value", value: v });
    const notYet = { status: "unavailable", value: "not_yet" };
    const withProcs = (rates, truncated = false) =>
      ({ ...hostLoadStatusFixture(), previous_boot: null, problems: [], procs: procViewFixture(rates, truncated) });
    await show(withProcs([rate(2 * 2 ** 20), rate(85 * 2 ** 20), rate(0)]));
    check("the session writing fastest is named with its pid, folder and a floor", () =>
      !!fastest() && /^Writing fastest: Claude session 1202 in \/Users\/fixture\/code\/beta, at least 8\d(\.\d)? MB\/s$/.test(flat(fastest())));
    check("the line says it is about a session, not a folder, and that the rate is a floor", () =>
      has(card(), "not the folder that grew") && has(card(), "so the rate is a floor"));
    check("each session row shows its own write rate as a floor", () => {
      const rows = [...card().querySelectorAll("tbody tr")].filter(tr => /120[123]/.test(tr.textContent));
      return rows.length === 3 && rows.filter(tr => tr.textContent.includes("at least")).length === 3 && !/NaN|undefined/.test(card().textContent);
    });
    await show(withProcs([rate(2 * 2 ** 20), rate(85 * 2 ** 20), rate(0)], true));
    check("on a truncated session list the claim is only about the sessions shown", () =>
      flat(fastest()).startsWith("Writing fastest of the sessions shown: Claude session 1202"));
    await show(withProcs([rate(0), rate(0), rate(90 * 2 ** 20)]));
    check("a session whose folder is unknown says so", () =>
      has(fastest(), "Claude session 1203 in an unknown directory"));
    await show(withProcs([notYet, notYet, notYet]));
    check("with no baseline yet there is no fastest-writer line and no invented rate", () =>
      !fastest() && !has(card(), "at least") && !/NaN|undefined/.test(card().textContent));
    await show(withProcs([rate(0), rate(4096), rate(0)]));
    check("when nobody writes above the threshold no session is named", () => !fastest());

    // Manvi system steward block inside Health > Host load: live critical slowdown,
    // latest directive/reclaimed bytes, Run check action, and Open Settings deep link.
    let stewardRunCalls = 0;
    const stewardFixture = () => ({
      settings: { ...DEFAULT_MANVI_STEWARD_SETTINGS },
      effective: resolveEffectiveStewardPolicy(DEFAULT_MANVI_STEWARD_SETTINGS, null, null),
      repo_common_dir: null,
      env_override: null,
      env_forced: null,
      manvi_state: "ready",
      manvi_mode: "cloud",
      manvi_model: "claude-sonnet-4-6",
      manvi_detail: "Claude API via Manvi",
      running: false,
      critical_throttle_active: true,
      throttled_count: 2,
      last_check_ms: 1_763_550_000_000,
      next_check_ms: 1_763_550_180_000,
      history: [{
        id: "steward-live-check",
        trigger: stewardRunCalls > 0 ? "manual" : "critical_wake",
        ran_at_ms: 1_763_550_000_000,
        outcome: "acted",
        tier: "severe",
        binding: "low_disk",
        manvi_mode: "cloud",
        manvi_model: "claude-sonnet-4-6",
        model_generated: true,
        summary: "Host severe (free disk space); reclaimed eligible caches and messaged sessions.",
        directive: "Pause heavy builds until free disk recovers above the configured floor.",
        messaged_sessions: 2,
        messaged_repositories: 1,
        skipped_untrusted_repositories: 0,
        throttled_processes: 2,
        restored_processes: 0,
        reclaimed_bytes: 2 * 1024 * 1024 * 1024,
        cleaned_items: [],
        warnings: [],
      }],
    });
    knobs.manviSteward = cmd => {
      if (cmd === "cmd_manvi_steward_run_now") stewardRunCalls += 1;
      return stewardFixture();
    };
    await refreshManviSteward(null);
    await tick();
    await wait(80);
    const stewardBlock = () => root.querySelector('[data-testid="host-load-steward"]');
    check("Health > Host load renders the Manvi system steward status block", () =>
      !!stewardBlock()
        && has(stewardBlock(), "Active (cloud · claude-sonnet-4-6) · checks every 3 min")
        && has(stewardBlock(), "Critical slowdown active · 2 agent worker processes throttled")
        && has(stewardBlock(), "Pause heavy builds until free disk recovers"));
    const runBtn = root.querySelector('[data-testid="host-load-steward-run"]');
    await until(() => !!runBtn && !runBtn.disabled);
    runBtn.click();
    await until(() => stewardRunCalls === 1 && !runBtn.disabled);
    check("Run check on Health > Host load invokes cmd_manvi_steward_run_now", () => stewardRunCalls === 1);
    takeManviFocus();
    let settingsEvents = 0;
    const onSettings = () => { settingsEvents += 1; };
    window.addEventListener("gitpulse:settings", onSettings);
    root.querySelector('[data-testid="host-load-steward-configure"]').click();
    await tick();
    window.removeEventListener("gitpulse:settings", onSettings);
    check("Open Settings on the steward block deep-links to Settings → Agents → Manvi system steward", () =>
      get(manviFocusRequest) === "steward" && settingsEvents === 1);
    takeManviFocus();

    // A slow read must not stack: the mounted card's own adaptive timer keeps
    // ticking while one status read is pending, and none of those ticks may
    // issue a second cmd_host_load_status or blank the card. The card's
    // 4 s cadence is shortened to 100 ms for this remount only, so several ticks
    // fit in well under a second. Cost: about 1.5 s. The shim rewrites every arm
    // in [CARD_REFRESH_MS, 8 x CARD_REFRESH_MS): the adaptive timer stretches its
    // delay under event-loop lag (default ceiling 8 x base, loadCadence.ts), so a
    // loaded host arms 4800 ms, not 4000 ms, and an exact match would see too few
    // arms. Unrelated short timers (under 4 s) are untouched; the card's lease
    // block, whose own timer has a 10 s base, falls in the range and is shortened
    // too, which only makes it read its own endpoint more often.
    // CARD_REFRESH_MS mirrors REFRESH_MS in HostLoadSection.svelte, which is a
    // private constant of the component and is not exported.
    const calm = { ...hostLoadStatusFixture(), previous_boot: null, problems: [] };
    await show(calm);
    let started = 0;
    let inFlight = 0;
    let peak = 0;
    const pending = [];
    knobs.hostLoad = () => {
      started += 1;
      inFlight += 1;
      peak = Math.max(peak, inFlight);
      return new Promise(resolve => pending.push(() => { inFlight -= 1; resolve(calm); }));
    };
    const CARD_REFRESH_MS = 4000;
    const realSetTimeout = window.setTimeout;
    let timerArms = 0;
    window.setTimeout = (handler, ms, ...rest) => {
      if (typeof ms === "number" && ms >= CARD_REFRESH_MS && ms < CARD_REFRESH_MS * 8) { timerArms += 1; return realSetTimeout(handler, 100, ...rest); }
      return realSetTimeout(handler, ms, ...rest);
    };
    // The timer pauses while the document is not focused, and headless WebKit
    // never reports focus; record it as focused for this scenario only.
    const { noteForegroundFocus, resetForegroundFocus } = await import("../src/lib/runtime/foreground.ts");
    noteForegroundFocus(true);
    try {
      await remount();
      await until(() => !!card() && started >= 1 && has(card(), "Memory pressure"));
      // Taken after the remount, which starts clean on the store's snapshot. The
      // lease and idle blocks arrive later, so the card may only grow from here.
      const shown = flat(card());
      await until(() => timerArms >= 4);
      await wait(150);
      check(`while a read is pending the card's timer ticked (${timerArms} arms) and still only one read is in flight (started ${started}, peak ${peak})`, () =>
        timerArms >= 4 && started === 1 && peak === 1);
      check("and the card keeps showing the previous snapshot, with no blank, no read error and no alert", () =>
        !!card() && has(card(), "Memory pressure") && flat(card()).length >= shown.length && !has(card(), "Couldn't read")
        && !card().querySelector('[role="alert"]'));
      pending.splice(0).forEach(release => release());
      await until(() => started >= 2);
      check("once the slow read settles the next tick reads again", () => started === 2 && peak === 1);
    } finally {
      window.setTimeout = realSetTimeout;
      resetForegroundFocus();
      knobs.hostLoad = () => calm;
      pending.splice(0).forEach(release => release());
    }
  } finally {
    knobs.hostLoad = null;
    knobs.hostLoadLeases = null;
    knobs.hostLoadIdle = null;
    knobs.manviSteward = null;
  }
}

export async function runRuntimeEscalationChecks(ctx) {
  const { check, root, section, has, wait, until, tick, knobs, scroller, ipcLog, rescan, setMode, setGithub } = ctx;
  const banner = () => root.querySelector('[data-testid="runtime-escalation-banner"]');
  const calmLoad = () => ({ ...hostLoadStatusFixture(), previous_boot: null, problems: [] });

  try {
    // 1. Calm baseline: no escalation banner, clean repository claims all-clear.
    knobs.hostLoad = calmLoad;
    knobs.hostRelief = () => ({ state: "absent" });
    knobs.manviSteward = () => EMPTY_MANVI_STEWARD_STATUS;
    knobs.terminalIncidents = () => [];
    knobs.sessionLedger = () => ({ offers: [], reopenable_count: 0, unreadable_count: 0 });
    resetTerminalIncidentsForTests();
    resetHostReliefActionForTests();
    await Promise.all([refreshHostLoad(), refreshHostRelief(), refreshManviSteward(null), refreshTerminalIncidents(), refreshSessionLedger()]);
    setGithub("clear");
    setMode("empty");
    await rescan("empty");
    await tick();
    await wait(80);
    check("calm runtime renders no escalation banner above the fold", () => !banner());

    // 2. Active memory protection pause blocks all-clear, renders compact banner
    //    directly below HealthSummaryCard (<72px), keeps Vulnerabilities above 800px,
    //    and shares Resume all state with the bottom HostReliefSection.
    knobs.hostRelief = () => ({
      state: "fresh",
      status: {
        version: 1,
        written_at_ms: Date.now(),
        writer_pid: 999,
        writer_start_us: 100,
        mode: "act",
        rung: "freeze",
        binding: "memory_pressure",
        slowed: 0,
        would_slow: 0,
        frozen: [{
          pid: 4242,
          start_us: 1000,
          agent_root_pid: 4200,
          terminal_session_id: null,
          repo_path: REPO,
          command: "cargo test",
          footprint_bytes: 1_500_000_000,
          since_ms: Date.now() - 5000,
          advised_only: false,
        }],
        last_action: null,
        failures: [],
        cap_hits: 0,
      },
    });
    await refreshHostRelief();
    await tick();
    await wait(80);

    check("active memory protection pause blocks all-clear in HealthSummaryCard", () =>
      has(section("summary"), "Action needed") && has(section("summary"), "Host load"));
    check("runtime escalation banner renders directly below HealthSummaryCard inside summary", () => {
      const node = banner();
      const cardNode = section("summary")?.querySelector(".gp-notice");
      return !!node && !!cardNode && section("summary").contains(node)
        && node.getBoundingClientRect().top >= cardNode.getBoundingClientRect().bottom - 1;
    });
    check("runtime escalation banner stays compact (<72px tall) when active", () => {
      const rect = banner()?.getBoundingClientRect();
      return !!rect && rect.height > 0 && rect.height < 72;
    });
    check("Vulnerabilities still starts above the 800px fold when escalation banner is active", () => {
      const box = scroller().getBoundingClientRect();
      const vulnTop = section("vulnerabilities").getBoundingClientRect().top - box.top;
      return vulnTop < 800;
    });

    const resumeBefore = ipcLog.filter(entry => entry.cmd === "cmd_host_relief_request_resume").length;
    root.querySelector('[data-testid="runtime-escalation-resume-all"]')?.click();
    await until(() => ipcLog.filter(entry => entry.cmd === "cmd_host_relief_request_resume").length > resumeBefore);
    await tick();
    await wait(80);
    check("Resume all in escalation banner invokes cmd_host_relief_request_resume and syncs with bottom panel", () =>
      !!root.querySelector('[data-testid="runtime-escalation-requested"]')
        && !!root.querySelector('[data-testid="host-relief-requested"]'));

    // Jump to Host load moves scroll and keyboard focus to the host-load section.
    root.querySelector('[data-testid="runtime-escalation-jump"]')?.click();
    await tick();
    await wait(80);
    check("Inspect Host load moves keyboard focus to the host-load section", () =>
      document.activeElement === section("host-load"));

    // 3. Active externally killed terminal session + reopenable ledger offer.
    scroller().scrollTop = 0;
    knobs.hostRelief = () => ({ state: "absent" });
    resetHostReliefActionForTests();
    knobs.terminalIncidents = () => [{
      id: "inc-escalation-1",
      signal: "SIGKILL",
      at_ms: Date.now() - 2000,
      session_ids: ["term-1"],
      sender: { pid: 1, name: "kernel" },
      sender_note: "",
    }];
    knobs.sessionLedger = () => ({
      offers: [{
        row_id: "row-escalation-1",
        terminal_id: "term-1",
        launcher: "claude",
        native_id: "sess-escalation-1",
        repo_path: REPO,
        start_dir: REPO,
        cwd: REPO,
        mode: "default",
        started_at: Date.now() - 60_000,
        ended_at: Date.now() - 2000,
        end_state: "exited_signal",
        signal: "SIGKILL",
        resumable: true,
        reason: "Killed by SIGKILL",
        last_error: null,
        title: "Claude session",
      }],
      reopenable_count: 1,
      unreadable_count: 0,
    });
    await Promise.all([refreshHostRelief(), refreshTerminalIncidents(), refreshSessionLedger()]);
    await tick();
    await wait(80);

    check("externally killed session shows terminal escalation banner with Reopen all", () =>
      !!banner()
        && has(banner(), "1 terminal session killed")
        && !!root.querySelector('[data-testid="runtime-escalation-reopen-all"]'));
    check("terminal escalation banner stays compact (<72px tall)", () => {
      const rect = banner()?.getBoundingClientRect();
      return !!rect && rect.height > 0 && rect.height < 72;
    });

    root.querySelector('[data-testid="runtime-escalation-jump"]')?.click();
    await tick();
    await wait(80);
    check("Jump to Terminal incidents moves keyboard focus to terminal-incidents section", () =>
      document.activeElement === section("terminal-incidents"));
  } finally {
    knobs.hostLoad = null;
    knobs.hostRelief = null;
    knobs.manviSteward = () => EMPTY_MANVI_STEWARD_STATUS;
    knobs.terminalIncidents = null;
    knobs.sessionLedger = null;
    resetTerminalIncidentsForTests();
    resetHostReliefActionForTests();
    await Promise.all([refreshHostLoad(), refreshHostRelief(), refreshManviSteward(null), refreshTerminalIncidents(), refreshSessionLedger()]);
    knobs.manviSteward = null;
    scroller().scrollTop = 0;
  }
}
