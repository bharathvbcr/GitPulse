import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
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

  it("wires only safe permission modes (inspect/ask/edit) and routes launches through terminalLaunchRequests", () => {
    expect(source).toContain("RUNNER_PERMISSION_MODES");
    expect(source).not.toContain('"bypass"');
    expect(source).toContain("addRunner");
    expect(source).toContain("probeRunner");
    expect(source).toContain("pinRunnerHostKey");
    expect(source).toContain("removeRunner");
    expect(source).toContain("terminalLaunchRequests.requestRunner");
    expect(source).toContain('interfaceStore.setGlobalSurface("repository")');
    expect(source).toContain("repoStore.setTerminalOpen(true)");
    expect(source).not.toContain("startRunnerSession");
    expect(source).not.toContain("reconnectRunnerSession");
    expect(source).toContain("stopRunnerSession");
    expect(source).toContain("bringBackRunnerSession");
    expect(source).toContain("cleanupRunnerSession");
    expect(source).toContain("saveCloudVmsConfig");
    expect(source).toContain("createProvisionedVm");
    expect(source).toContain("teardownProvisionedVm");
  });

  it("isolates Cloud VMs fetches from SSH runner refresh so disabled cloud_vms never hides SSH runners", () => {
    const refresh = source.slice(source.indexOf("async function refreshAll"), source.indexOf("async function refreshApprovals"));
    expect(refresh).toContain("listRunners()");
    expect(refresh).toContain("refreshCloudVms()");
    expect(refresh).not.toContain("getProvisionStatus()");
    expect(refresh).not.toContain("getCloudVmsConfig()");
    expect(source).toContain('data-testid="cloud-vms-unavailable"');
    expect(source).toContain('data-testid="runner-pin-hostkey-btn"');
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
});
