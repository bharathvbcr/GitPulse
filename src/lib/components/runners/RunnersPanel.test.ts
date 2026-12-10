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

  it("reads approvals after the rest of the panel, and takes the hourly estimate from a number input", () => {
    // The approvals read asks ssh about each approved host; it must not hold the first render.
    const refresh = source.slice(source.indexOf("async function refreshAll"), source.indexOf("async function refreshApprovals"));
    expect(refresh).not.toContain("listRunnerApprovals()");
    expect(refresh).toContain("refreshApprovals()");
    // `<input type="number">` binds a number, or null once cleared: never call string methods on it.
    expect(source).toContain("parseHourlyEstimateCents(vmHourlyCents)");
    expect(source).not.toContain("vmHourlyCents.trim()");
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
