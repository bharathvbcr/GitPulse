// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { routeAddRunnerHostKey } from "../../runners/client";
import RunnersPanel from "./RunnersPanel.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "RunnersPanel.svelte"), "utf8");

describe("RunnersPanel", () => {
  it("renders zero-sign-in Primary SSH Runners and BYOK Cloud VMs controls", () => {
    const { body } = render(RunnersPanel, { props: { active: false } });
    expect(body).toContain('data-testid="runners-panel"');
    expect(body).toContain("Your own hosts and your own AWS account. No Waylode account, no relay; host keys are pinned.");
    expect(body).not.toContain("zero sign-in");
    expect(body).toContain('data-testid="runner-alias-input"');
    expect(body).toContain('data-testid="runner-hostkey-input"');
    expect(body).toContain("no TOFU");
    expect(body).toContain('data-testid="cloud-profile-input"');
    expect(body).toContain('data-testid="provision-create-btn"');
  });

  it("says before the AWS forms that a VM needs a helper Waylode does not ship", () => {
    const { body } = render(RunnersPanel, { props: { active: false } });
    const note = body.indexOf('data-testid="cloud-helper-note"');
    expect(note).toBeGreaterThan(-1);
    expect(note).toBeLessThan(body.indexOf('data-testid="cloud-profile-input"'));
    expect(body.slice(note)).toMatch(/gitpulse-cloud<\/code>, a separate helper that does not come with Waylode/);
    expect(body).toContain('aria-describedby="cloud-helper-note"');
    expect(body).not.toContain("Cloud VMs (BYOK AWS)");
  });

  it("refuses a malformed pin, says there is no TOFU without one, and sends an @cert-authority line as the host CA rather than the host key", () => {
    const { body } = render(RunnersPanel, { props: { active: false } });
    expect(body).toContain("@cert-authority");
    expect(body).toContain("to check the fingerprint in a native dialog (no TOFU)");
    expect(source).toContain("pinInputError(newHostKey, newHostCa, isValidHostPublicKeyFormat)");
    expect(source).toContain("routed.hostCaLine ?? (newHostCa.trim() || null)");
    expect(source).toContain("routeAddRunnerHostKey(newHostKey)");
    expect(source).toContain("addRunner(newAlias, newLabel || null, hostPublicKey, hostCaLine)");
  });

  it("wires only safe permission modes (inspect/ask/edit) and all runner lifecycle actions", () => {
    expect(source).toContain("RUNNER_PERMISSION_MODES");
    expect(source).not.toContain('"bypass"');
    expect(source).toContain("addRunner");
    expect(source).toContain("probeRunner");
    expect(source).toContain("removeRunner");
    expect(source).toContain("startRunnerSession");
    expect(source).toContain("reconnectRunnerSession");
    expect(source).toContain("stopRunnerSession");
    expect(source).toContain("bringBackRunnerSession");
    expect(source).toContain("cleanupRunnerSession");
    expect(source).toContain("saveCloudVmsConfig");
    expect(source).toContain("createProvisionedVm");
    expect(source).toContain("teardownProvisionedVm");
  });

  it("lists the work waiting for review, and settles a review in the repository it is in", () => {
    expect(source).toContain("await listRunnerQuarantine(repo).catch(() => null)");
    // The open repository can change while a review is on screen.
    expect(source).toContain("repoPath={openReview.repoPath}");
    expect(source).toContain("repoPath: sessions.find((s) => s.id === sessionId)?.repo_path");
    // An unread list is said, never shown as an empty one.
    expect(source).toContain("{#if quarantine === null}");
  });

  it("reads approvals after the rest of the panel, and takes the hourly estimate from a number input", () => {
    // The approvals read asks ssh about each approved host; it must not hold the first render.
    const refresh = source.slice(source.indexOf("async function refreshAll"), source.indexOf("async function refreshApprovals"));
    expect(refresh).not.toContain("listRunnerApprovals()");
    expect(refresh).toContain("refreshApprovals()");
    // `<input type="number">` binds a number, or null once cleared: never call string methods on it.
    expect(source).toContain("parseHourlyEstimateCents(vmHourlyCents)");
    expect(source).not.toContain("vmHourlyCents.trim()");
  });

  it("shows the month's reservation and offers a maximum lifetime for each VM", () => {
    // `hourly_cost_usd` already ends in "/hr".
    expect(source).not.toContain("{vm.hourly_cost_usd}/hr");
    expect(source).toContain("{budget.period_ym}");
    expect(source).toContain("{formatCentsUsd(vm.reserved_cents)} reserved");
    expect(source).toContain("max_lifetime_s: vmMaxLifetimeHours ? Number(vmMaxLifetimeHours) * 3600 : null,");
    // The config form has no lifetime field; saving it must not drop the configured one.
    expect(source).toContain("max_lifetime_s: cloudConfig?.max_lifetime_s ?? null,");
    const { body } = render(RunnersPanel, { props: { active: false } });
    expect(body).toContain('data-testid="vm-max-lifetime-select"');
    expect(body).toContain("Launch reserves all 24h against the monthly cap");
  });

  it("hands a started or reconnected session's terminal to its host to show in a tab", () => {
    expect(source).toContain("await showTerminalTab(started.session, started.terminal, repo)) notice");
    expect(source).toContain("await showTerminalTab(session, term, $currentRepoPath ?? \"\")) notice");
    expect(source).toMatch(/await onOpenTerminalTab\(\{[\s\S]*?terminal,[\s\S]*?\}\);/);
    const read = (name: string) => readFileSync(join(here, "..", name), "utf8");
    // Fleet hosts the panel and passes the session to the repository's dock,
    const fleet = read("FleetView.svelte");
    expect(fleet).toContain("onOpenTerminalTab: openRunnerTerminalTab");
    expect(fleet).toMatch(/terminalLaunchRequests\.requestAttach\(at, \{ terminal: tab\.terminal/);
    // A refusal by the dock arrives after Fleet is hidden, so it is a toast,
    // and only a toast: nothing is passed back to the panel's error line.
    const handoff = fleet.slice(fleet.indexOf("async function openRunnerTerminalTab"), fleet.indexOf("The Fleet dashboard:"));
    expect(handoff.indexOf('interfaceStore.setGlobalSurface("repository")')).toBeLessThan(handoff.indexOf("await attached;"));
    expect(handoff).toMatch(/try \{\s*await attached;\s*return true;\s*\} catch \(err\) \{[\s\S]*?const what = tab\.launcher === "shell" \? "sign-in" : "runner session";\s*toastStore\.error\(`The \$\{what\} is running, but its terminal tab did not open: \$\{reason\}`\);\s*return false;\s*\}/);
    // whose panel opens a tab on it, and whose session adopts it without
    // asking the host for an attach it would refuse.
    const panel = read("TerminalPanel.svelte");
    expect(panel).toMatch(/if \(claimed\.attachTerminal\) \{[\s\S]*?const attached = openAttachedChildTab\(tabState, \{\s*sessionId: claimed\.attachTerminal\.id,\s*spawned: claimed\.attachTerminal,/);
    expect(panel).toContain("attachSpawned={tab.attachSpawned}");
    const session = read("TerminalSession.svelte");
    expect(session).toMatch(/if \(adopted\) \{[\s\S]*?return Promise\.resolve\(adopted\);\s*\}\s*if \(attachTo\) \{/);
  });

  it("names a terminal tab in its notice only once the tab has opened", () => {
    // Before the tab is known, the notice claims the session and nothing more.
    expect(source).toContain("notice = `${startedNotice}.`;");
    expect(source).toContain("notice = `Reconnected session ${sessionId}.`;");
    for (const claim of ["(tab ${started.terminal.id})", "in terminal tab ${term.id}"]) {
      const line = source.split("\n").find((entry) => entry.includes(claim));
      expect(line, claim).toMatch(/if \(await showTerminalTab\(/);
    }
    const fleet = readFileSync(join(here, "..", "FleetView.svelte"), "utf8");
    expect(fleet).toMatch(/await attached;\s*return true;/);
  });

  it("does not restart a runner's tab as a local session", () => {
    const session = readFileSync(join(here, "..", "TerminalSession.svelte"), "utf8");
    // Only a runner's session is handed over with its acknowledgement.
    expect(session).toContain("const runnerAdopted = untrack(() => Boolean(attachSpawned) || isRunnerSession(attachSessionId));");
    // Restart is disabled and says why,
    expect(session).toContain("onclick={restart} disabled={!!taskRunId || runnerAdopted}");
    expect(session).toContain(': runnerAdopted ? RUNNER_NO_RESTART : "Restart this terminal"');
    // and any second start (Try again, Resume, the exported restart) is
    // refused before the local spawn, while the first one still adopts.
    const refuse = session.indexOf("if (runnerAdopted && !attachTo) return Promise.reject(new Error(RUNNER_NO_RESTART));");
    expect(refuse).toBeGreaterThan(session.indexOf("const attachTo = attachPending;"));
    expect(refuse).toBeLessThan(session.indexOf("return Promise.resolve(adopted);"));
    expect(refuse).toBeLessThan(session.indexOf('invoke<TerminalSpawned>("cmd_terminal_spawn"'));
    // The exported restart and Resume refuse before the lifecycle closes the
    // live session, so a refusal never leaves the tab disconnected and blank.
    const early = "if (runnerAdopted && attachPending === null) { warning = RUNNER_NO_RESTART; return";
    expect(session.split(early).length - 1).toBe(2);
    const exported = session.indexOf("export function restart() {");
    expect(session.indexOf(early, exported)).toBeLessThan(session.indexOf("void lifecycle?.restart();", exported));
  });

  it("offers Reconnect on a runner's ended tab, beside a Restart that stays disabled", () => {
    const read = (name: string) => readFileSync(join(here, "..", name), "utf8");
    // The runner session's id travels with the terminal.
    expect(source).toContain("runnerSessionId: session?.id,");
    expect(read("FleetView.svelte")).toContain("runnerSessionId: tab.runnerSessionId });");
    const session = read("TerminalSession.svelte");
    const ended = session.slice(session.indexOf("{:else if exited}"), session.indexOf("{:else if hoveredLink}"));
    expect(ended).toMatch(/\{#if runnerSessionId\}\s*\{@render reconnectButton\(\)\}\s*\{\/if\}[\s\S]*disabled=\{!!taskRunId \|\| runnerAdopted\}/);
    // A lost connection ends in the error row, but so does a lost chunk of a live session, which is not offered it.
    expect(session).toContain("{:else if runnerSessionId && runnerDetached}");
    expect(session).toContain('runnerDetached = exited || (status === "error" && !lifecycle?.isCurrent(nativeSessionId));');
    expect(session).toContain("requestAttach(repoPath, { terminal, launcher, runnerSessionId, replacesTabId: tabId })");
    // The ended tab goes only after its replacement is in the strip.
    const panel = read("TerminalPanel.svelte");
    const swap = panel.slice(panel.indexOf("? replaceEndedTab("), panel.indexOf("const attached = openAttachedChildTab(tabState, {\n          sessionId: claimed"));
    expect(swap).toMatch(/if \(replaced && claimed\.replacesTabId\) \{\s*tabState = replaced\.state;[\s\S]*?dropTab\(claimed\.replacesTabId\);/);
  });

  it("asks for no host key, and offers a host CA line and the hosts ssh knows", () => {
    const { body } = render(RunnersPanel, { props: { active: false } });
    expect(body).toContain("Leave blank to use your known hosts, or to check the fingerprint in a native dialog (no TOFU).");
    expect(body).toContain('data-testid="runner-hostca-input"');
    expect(body).toContain('list="runner-ssh-hosts"');
    expect(body).toContain('<datalist id="runner-ssh-hosts">');
    // Blank fields reach the host as no pin at all, never as an empty one.
    expect(source).toContain("addRunner(newAlias, newLabel || null, hostPublicKey, hostCaLine)");
    expect(routeAddRunnerHostKey("  ")).toEqual({ hostPublicKey: null, hostCaLine: null });
    expect(source).toContain("maviClient.sshHosts()");
    expect(source).not.toContain('" with pinned host key.');
  });

  it("signs in to a host in a shell tab of the open repository, and checks it once afterwards", () => {
    const signin = source.slice(source.indexOf("async function handleSignin"), source.indexOf("async function handleReconnect"));
    // No tab without a repository to show it in, said before ssh starts.
    expect(signin.indexOf("Open a repository first to show the sign-in tab.")).toBeLessThan(signin.indexOf("await signinRunner("));
    expect(signin).toContain('launcher: "shell"');
    // It is no runner session: nothing may reconnect or restart it as one.
    expect(signin).not.toContain("runnerSessionId");
    // Only from the button.
    expect(source.match(/handleSignin\(/g)).toHaveLength(2);
    expect(source).toContain("onclick={() => void handleSignin(runner)}");
    expect(source).toContain("awaitingSignin = [];\n    untrack(");
    expect(source).toContain("without a check. Sign in to it, then probe it.");
  });

  it("offers to end a sign-in after it worked too, and says when none was open", () => {
    const button = source.slice(source.lastIndexOf("{#if", source.indexOf("handleEndSignin(runner)}")), source.indexOf("<span>End sign-in</span>"));
    // Not tied to the offer to sign in, which goes away once a sign-in worked.
    expect(button).toMatch(/^\{#if status\?\.multiplexing\}/);
    expect(button).not.toContain("offersSignin");
    const end = source.slice(source.indexOf("async function handleEndSignin"), source.indexOf("async function handleStopSession"));
    expect(end).toContain("await endRunnerSignin(runner.id)");
    expect(end).toContain("No sign-in to ${runner.label} was open.");
    expect(end).toContain("error = formatError(err);");
  });

  it("checks every runner only on a click, a few at a time", () => {
    expect(source.match(/handleCheckAll\(/g)).toHaveLength(2);
    expect(source).toContain("onclick={() => void handleCheckAll()}");
    expect(source).toContain("runLimited(runners.map((r) => r.id), MAX_PARALLEL_CHECKS");
    expect(source).toContain("disabled={probing.has(runner.id)}");
  });

  it("renames a runner in place and says where a session is already open", () => {
    expect(source).toContain("await renameRunner(runnerId, renameLabel)");
    const row = source.slice(source.indexOf('data-testid="runner-session-row"'));
    expect(row.indexOf("{#if session.attached}")).toBeGreaterThan(-1);
    expect(row.indexOf("{#if session.attached}")).toBeLessThan(row.indexOf("handleReconnect(session.id)"));
  });
});
