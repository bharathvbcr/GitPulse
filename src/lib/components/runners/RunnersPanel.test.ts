import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import RunnersPanel from "./RunnersPanel.svelte";
import HostDiscoveryDrawer from "./HostDiscoveryDrawer.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "RunnersPanel.svelte"), "utf8");
const drawerSource = readFileSync(join(here, "HostDiscoveryDrawer.svelte"), "utf8");

describe("RunnersPanel", () => {
  it("renders zero-sign-in Primary SSH Runners with Auto-verify as default and a compact Cloud VMs preflight card", () => {
    const { body } = render(RunnersPanel, { props: { active: false } });
    expect(body).toContain('data-testid="runners-panel"');
    expect(body).toContain("Your own hosts and your own AWS account. No Waylode account, no relay; host keys are pinned.");
    expect(body).not.toContain("zero sign-in");
    expect(body).toContain('data-testid="runner-alias-input"');
    expect(body).toContain('data-testid="runner-add-btn"');
    expect(body).toContain('data-testid="runner-hostkey-mode"');
    expect(body).toContain('data-testid="runner-mode-auto"');
    expect(body).toContain('data-testid="runner-mode-key"');
    expect(body).toContain('data-testid="runner-mode-ca"');
    expect(body).toMatch(/aria-pressed="true"[^>]*data-testid="runner-mode-auto"/);
    expect(body).not.toContain('data-testid="runner-hostkey-input"');
    expect(body).not.toContain('data-testid="runner-hostca-input"');
    expect(body).toContain('data-testid="runner-discover-btn"');
    expect(body).toContain("Discover hosts");
    expect(body).toContain("no TOFU");
    // Cloud VMs: compact preflight checklist card renders; setup drawer and Provision VM form stay hidden until configured/ready.
    expect(body).toContain('data-testid="cloud-preflight-card"');
    expect(body).toContain('data-testid="cloud-preflight-helper"');
    expect(body).toContain('data-testid="cloud-preflight-config"');
    expect(body).toContain('data-testid="cloud-preflight-identity_key"');
    expect(body).toContain('data-testid="cloud-setup-toggle"');
    expect(body).not.toContain('data-testid="cloud-setup-drawer"');
    expect(body).not.toContain('data-testid="provision-create-btn"');
  });

  it("gates the Provision VM form behind preflight readiness and wires helper_path and identity_file in the setup drawer", () => {
    expect(source).toContain("budget?.preflight?.ready");
    expect(source).toContain('data-testid="cloud-setup-drawer"');
    expect(source).toContain('data-testid="cloud-helper-path-input"');
    expect(source).toContain('data-testid="cloud-identity-file-input"');
    expect(source).toContain('data-testid="cloud-profile-input"');
    expect(source).toContain('data-testid="provision-create-btn"');
    expect(source).toContain("helper_path: cfgHelperPath.trim()");
    expect(source).toContain("identity_file: cfgIdentityFile.trim()");
  });

  it("renders Paste host key and Host CA pin inputs exclusively in their respective modes with zero-TOFU copy", () => {
    const keyMode = render(RunnersPanel, { props: { active: false, initialHostKeyMode: "key" } }).body;
    expect(keyMode).toMatch(/aria-pressed="true"[^>]*data-testid="runner-mode-key"/);
    expect(keyMode).toContain('data-testid="runner-hostkey-input"');
    expect(keyMode).not.toContain('data-testid="runner-hostca-input"');
    expect(keyMode).toContain("no TOFU");

    const caMode = render(RunnersPanel, { props: { active: false, initialHostKeyMode: "ca" } }).body;
    expect(caMode).toMatch(/aria-pressed="true"[^>]*data-testid="runner-mode-ca"/);
    expect(caMode).toContain('data-testid="runner-hostca-input"');
    expect(caMode).not.toContain('data-testid="runner-hostkey-input"');
    expect(caMode).toContain("no TOFU");
  });

  it("wires mutual-exclusion preparation and ProxyJump/ProxyCommand fallback switching", () => {
    expect(source).toContain("prepareAddRunnerInput");
    expect(source).toContain("isProxyScanRefusal");
    expect(source).toContain('data-testid="runner-switch-to-paste-key"');
    expect(source).toContain("prepared.hostPublicKey");
    expect(source).toContain("prepared.hostCaLine");
  });

  it("renders HostDiscoveryDrawer only when open and wires discoverRunnerHosts", () => {
    const closed = render(HostDiscoveryDrawer, {
      props: { isOpen: false, onClose: () => {}, onSelect: () => {} },
    });
    expect(closed.body).not.toContain('data-testid="runner-discovery-drawer"');

    const open = render(HostDiscoveryDrawer, {
      props: { isOpen: true, onClose: () => {}, onSelect: () => {} },
    });
    expect(open.body).toContain('data-testid="runner-discovery-drawer"');
    expect(open.body).toContain('role="dialog"');
    expect(open.body).toContain('aria-modal="true"');
    expect(drawerSource).toContain("discoverRunnerHosts");
    expect(source).toContain("HostDiscoveryDrawer");
  });

  it("wires only safe permission modes (inspect/ask/edit) and all runner lifecycle actions", () => {
    expect(source).toContain("RUNNER_PERMISSION_MODES");
    expect(source).not.toContain('"bypass"');
    expect(source).toContain("addRunner");
    expect(source).toContain("probeRunner");
    expect(source).toContain("removeRunner");
    expect(source).toContain("startRunnerSession");
    expect(source).toContain("reconnectRunnerSession");
    expect(source).toContain("openRunnerTerminalTab");
    expect(source).toContain("stopRunnerSession");
    expect(source).toContain("bringBackRunnerSession");
    expect(source).toContain("cleanupRunnerSession");
    expect(source).toContain("saveCloudVmsConfig");
    expect(source).toContain("createProvisionedVm");
    expect(source).toContain("teardownProvisionedVm");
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

  it("deduplicates mount fetches and splits global refresh from repository-scoped sessions", () => {
    expect(source).not.toContain("onMount(");
    expect(source).toContain('import { untrack } from "svelte";');
    expect(source).toContain("async function refreshGlobal()");
    expect(source).toContain("async function refreshSessions(");

    const globalBlock = source.slice(source.indexOf("async function refreshGlobal()"), source.indexOf("async function refreshSessions("));
    expect(globalBlock).toContain("getRunnerStatus()");
    expect(globalBlock).toContain("listRunners()");
    expect(globalBlock).toContain("getProvisionStatus()");
    expect(globalBlock).toContain("getCloudVmsConfig()");
    expect(globalBlock).not.toContain("listRunnerSessions(");

    const effectsRegion = source.slice(source.indexOf("$effect(() => {"), source.indexOf("async function handleAddRunner"));
    const effects = effectsRegion.split("$effect(() => {").slice(1);
    expect(effects).toHaveLength(2);
    expect(effects[0]).toContain("void refreshGlobal();");
    expect(effects[0]).not.toContain("$currentRepoPath");
    expect(effects[1]).toContain("const repo = $currentRepoPath;");
    expect(effects[1]).toContain("void refreshSessions(repo);");
  });

  it("resets only repository-scoped session state in repoScope and leaves global state untouched", () => {
    expect(source).toContain('import { repoScope } from "../../repos/repoScope.svelte";');
    const resetStart = source.indexOf("const tabScope = repoScope(");
    const resetBlock = source.slice(resetStart, source.indexOf("\n  );", resetStart));
    expect(resetBlock).toContain("() => $currentRepoPath");
    expect(resetBlock).toContain("sessionsGen.next();");
    expect(resetBlock).toContain("sessions = [];");
    expect(resetBlock).toContain("lastBringBack = null;");
    expect(resetBlock).toContain("sessionsLoading = active;");
    // Host-global state and Cloud VM form fields must not be wiped on repository switch.
    expect(resetBlock).not.toContain("runners =");
    expect(resetBlock).not.toContain("status =");
    expect(resetBlock).not.toContain("cloudConfig =");
    expect(resetBlock).not.toContain("cfgRegion =");
    expect(resetBlock).not.toContain("cfgProfile =");
  });

  it("guards global, session, and approvals refreshes with independent beginGeneration tokens", () => {
    expect(source).toContain('import { beginGeneration } from "../../async/guard";');
    expect(source).toContain("const globalGen = beginGeneration();");
    expect(source).toContain("const sessionsGen = beginGeneration();");
    expect(source).toContain("const approvalsGen = beginGeneration();");

    const globalBlock = source.slice(source.indexOf("async function refreshGlobal()"), source.indexOf("async function refreshSessions("));
    expect(globalBlock).toContain("const token = globalGen.next();");
    expect(globalBlock).toContain("if (!globalGen.isCurrent(token)) return;");
    expect(globalBlock).toContain("if (globalGen.isCurrent(token)) {");

    const sessionsBlock = source.slice(source.indexOf("async function refreshSessions("), source.indexOf("$effect(() => {"));
    expect(sessionsBlock).toContain("const token = sessionsGen.next();");
    expect(sessionsBlock).toContain("const epoch = tabScope.epoch;");
    expect(sessionsBlock).toContain("if (!sessionsGen.isCurrent(token) || !tabScope.isCurrent(epoch)) return;");
    expect(sessionsBlock).toContain("if (sessionsGen.isCurrent(token) && tabScope.isCurrent(epoch)) {");

    const approvalsBlock = source.slice(source.indexOf("async function refreshApprovals()"), source.indexOf("async function approvalAction("));
    expect(approvalsBlock).toContain("const token = approvalsGen.next();");
    expect(approvalsBlock).toContain("if (!approvalsGen.isCurrent(token)) return;");
  });

  it("checks tabScope epoch in session mutation handlers", () => {
    const handlers = [
      "handleStartSession",
      "handleStopSession",
      "handleBringBack",
      "handleCleanup",
    ] as const;

    for (const name of handlers) {
      const start = source.indexOf(`async function ${name}(`);
      expect(start, name).toBeGreaterThan(-1);
      const body = source.slice(start, source.indexOf("\n  }\n", start));
      const epochCapture = body.indexOf("const epoch = tabScope.epoch;");
      const firstAwait = body.indexOf("await ");
      expect(epochCapture, `${name} captures epoch`).toBeGreaterThan(-1);
      expect(epochCapture, `${name} captures epoch before await`).toBeLessThan(firstAwait);
      expect(body, `${name} checks epoch`).toContain("if (!tabScope.isCurrent(epoch)) return;");
      expect(body, `${name} guards busyId reset`).toContain("if (tabScope.isCurrent(epoch)) busyId = null;");
    }
  });

  it("tracks dirty state for all six Cloud VM inputs and hydrates only on initial load, save, or Reset", () => {
    const cloudInputs = [
      "bind:value={cfgProfile} oninput={markCloudFormDirty}",
      "bind:value={cfgRegion} oninput={markCloudFormDirty}",
      "bind:value={cfgOwnerTag} oninput={markCloudFormDirty}",
      "bind:value={cfgInstanceType} oninput={markCloudFormDirty}",
      "bind:value={budgetCapDollars} oninput={markCloudFormDirty}",
      "bind:value={cfgIdleSeconds} oninput={markCloudFormDirty}",
    ];
    for (const binding of cloudInputs) {
      expect(source).toContain(binding);
    }

    const globalBlock = source.slice(source.indexOf("async function refreshGlobal()"), source.indexOf("async function refreshSessions("));
    expect(globalBlock).toContain("if (nextCfg && !cloudFormHydrated && !cloudFormDirty) {");
    expect(globalBlock).toContain("hydrateCloudForm(nextCfg, nextBudget);");

    const saveBlock = source.slice(source.indexOf("async function handleSaveCloudConfig("), source.indexOf("async function handleProvisionVm("));
    expect(saveBlock).toContain("hydrateCloudForm(savedConfig, savedBudget);");

    expect(source).toContain('data-testid="cloud-config-unsaved"');
    expect(source).toContain('data-testid="cloud-config-reset"');
    expect(source).toContain("onclick={resetCloudForm}");
  });

  it("flags a background Cloud VM config change under unsaved edits without overwriting them", () => {
    const globalBlock = source.slice(source.indexOf("async function refreshGlobal()"), source.indexOf("async function refreshSessions("));
    const previousAt = globalBlock.indexOf("const previousCfg = cloudConfig;");
    expect(previousAt).toBeGreaterThan(-1);
    expect(previousAt).toBeLessThan(globalBlock.indexOf("cloudConfig = nextCfg;"));
    expect(globalBlock).toContain(
      "} else if (cloudFormDirty && previousCfg && nextCfg && !cloudConfigsEqual(previousCfg, nextCfg)) {",
    );
    expect(globalBlock).toContain("cloudConfigRemoteChanged = true;");

    const hydrateBlock = source.slice(source.indexOf("function hydrateCloudForm("), source.indexOf("function markCloudFormDirty("));
    expect(hydrateBlock).toContain("cloudConfigRemoteChanged = false;");

    expect(source).toContain("{#if cloudFormDirty && cloudConfigRemoteChanged}");
    expect(source).toContain('data-testid="cloud-config-conflict-banner"');
    expect(source).toMatch(/onclick=\{resetCloudForm\} data-testid="cloud-config-discard-btn"/);
    expect(source).toContain('data-testid="cloud-config-conflict-save-btn"');
  });

  it("gates empty states on loading and sessionsLoading and renders Skeleton placeholders", () => {
    expect(source).toContain('import Skeleton from "../Skeleton.svelte";');
    expect(source).toContain("{#if loading && runners.length === 0}");
    expect(source).toContain("{:else if !loading && runners.length === 0}");
    expect(source).toContain("{#if sessionsLoading && sessions.length === 0}");
    expect(source).toContain("{:else if !sessionsLoading && sessions.length === 0}");
    const skeletonMatches = source.match(/<Skeleton variant="card" count=\{2\} \/>/g) ?? [];
    expect(skeletonMatches).toHaveLength(2);
  });

  it("wires local SSH preflight, clears stale results on alias edit, and supports optional Host public key or Host CA pin", () => {
    const { body } = render(RunnersPanel, { props: { active: false } });
    expect(body).toContain('data-testid="runner-preflight-btn"');
    expect(body).toContain("Check host");
    // The manual pin choice is the host-key mode selector (Paste host key / Host CA pin).
    expect(body).toContain('data-testid="runner-mode-key"');
    expect(body).toContain('data-testid="runner-mode-ca"');
    expect(source).toContain("preflightRunnerAlias");
    expect(source).toContain("oninput={handleAliasInput}");
    expect(source).toContain("preflight = null;");
    // Never submits both hostPublicKey and hostCaLine at once
    expect(source).toContain("prepareAddRunnerInput");
    expect(source).toContain("prepared.hostPublicKey");
    expect(source).toContain("prepared.hostCaLine");
  });

  it("allows blank host-key submission (auto-verify) and routes @cert-authority lines to hostCaLine", () => {
    const { body } = render(RunnersPanel, { props: { active: false } });
    // Blank pin = Auto-verify: the backend scans and asks for native SHA256 confirmation (no TOFU).
    expect(body).toContain('data-testid="runner-mode-auto"');
    expect(source).toContain("native SHA256 confirmation");
    // @cert-authority lines travel only as hostCaLine, never as hostPublicKey.
    expect(source).toContain("@cert-authority");
    expect(source).toContain("prepared.hostCaLine");
  });

  it("surfaces approval status in the launch form and refreshes approvals on approval refusal", () => {
    expect(source).toContain("runnerApprovalState");
    expect(source).toContain('data-testid="runner-start-approval-status"');
    expect(source).toContain("Approved hosts &amp; Mac sign-in");
    expect(source).toContain("isApprovalRefusalError");
    const startFn = source.slice(source.indexOf("async function handleStartSession"), source.indexOf("async function handleReconnect"));
    expect(startFn).toContain("refreshApprovals()");
  });
});
