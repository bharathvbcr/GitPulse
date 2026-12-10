import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import FleetMachinesView from "../FleetMachinesView.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "..", "FleetMachinesView.svelte"), "utf8");
const fleetSource = readFileSync(join(here, "..", "FleetView.svelte"), "utf8");

describe("FleetMachinesView (consolidated RunnersPanel)", () => {
  it("renders This Mac, SSH runners, Host approvals, and BYOK Cloud VMs controls", () => {
    const { body } = render(FleetMachinesView, { props: { active: false } });
    expect(body).toContain('data-testid="fleet-machines-view"');
    expect(body).toContain('data-testid="machine-card-local"');
    expect(body).toContain('data-testid="machines-approvals-section"');
    expect(body).toContain('data-testid="machines-cloud-vms-section"');
    expect(body).toContain('data-testid="cloud-profile-input"');
    expect(body).toContain('data-testid="cloud-config-save"');
    expect(body).toContain('data-testid="cloud-vm-provision-submit"');
    expect(body).toContain('data-testid="vm-size-select"');
  });

  it("wires only safe permission modes (inspect/ask/edit), terminal launch requests, and all runner lifecycle actions", () => {
    expect(source).toContain("RUNNER_MODES");
    expect(source).not.toContain('"bypass"');
    expect(source).toContain("runnerApi.add");
    expect(source).toContain("runnerApi.probe");
    expect(source).toContain("runnerApi.repin");
    expect(source).toContain("runnerApi.remove");
    expect(source).toContain("terminalLaunchRequests.requestRunner");
    expect(source).not.toContain("startRunnerSession");
    expect(source).not.toContain("reconnectRunnerSession");
    expect(source).toContain("signinAccount:");
    expect(source).toContain('data-testid="runner-start-account"');
    expect(source).toContain('data-testid="runner-unpinned-badge"');
    expect(source).toContain("runner-repin-");
    expect(source).toContain("runnerApi.stop");
    expect(source).toContain("bringBackRunnerSession");
    expect(source).toContain("runnerApi.cleanup");
    expect(source).toContain("provisionApi.saveCloudVmsConfig");
    expect(source).toContain("provisionApi.create");
    expect(source).toContain("provisionApi.teardown");
    expect(source).toContain("RunnerApprovals");
    expect(source).toContain("RunnerProbeFindings");
    expect(source).toContain("BringBackReview");
  });

  it("replaces the RunnersPanel drawer with the Fleet segmented Machines view", () => {
    expect(fleetSource).toContain('data-testid="fleet-section-switch"');
    expect(fleetSource).toContain("FleetMachinesView");
    expect(fleetSource).not.toContain("RunnersPanel");
    expect(fleetSource).not.toContain("fleet-runners-toggle");
  });

  it("reads approvals after the rest of the view, and takes the hourly estimate from a number input", () => {
    // The approvals read asks ssh about each approved host; it must not hold the first render.
    const load = source.slice(source.indexOf("async function loadAll"), source.indexOf("async function refreshApprovals"));
    expect(load).not.toContain("listRunnerApprovals()");
    expect(load).toContain("refreshApprovals()");
    // `<input type="number">` binds a number, or null once cleared: never call string methods on it.
    expect(source).toContain("parseHourlyEstimateCents(vmHourlyCents)");
    expect(source).not.toContain("vmHourlyCents.trim()");
  });
});
