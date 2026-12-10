import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import RunnersPanel from "./RunnersPanel.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "RunnersPanel.svelte"), "utf8");
const storeSource = readFileSync(join(here, "../../runners/runnersStore.svelte.ts"), "utf8");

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

  it("wires only safe permission modes (inspect/ask/edit), all runner lifecycle actions, and store-backed states", () => {
    expect(source).toContain("RUNNER_PERMISSION_MODES");
    expect(source).not.toContain('"bypass"');
    expect(source).not.toContain("onMount(");
    expect(source).toContain("runnersStore");
    expect(source).toContain('<Skeleton variant="card" count={2} />');
    expect(source).toContain("cloud-config-conflict-banner");
    expect(source).toContain("runners-syncing-badge");
    expect(source).toContain("runner-sessions-syncing-badge");

    expect(storeSource).toContain("addRunner");
    expect(storeSource).toContain("probeRunner");
    expect(storeSource).toContain("removeRunner");
    expect(storeSource).toContain("startRunnerSession");
    expect(storeSource).toContain("reconnectRunnerSession");
    expect(storeSource).toContain("stopRunnerSession");
    expect(storeSource).toContain("bringBackRunnerSession");
    expect(storeSource).toContain("cleanupRunnerSession");
    expect(storeSource).toContain("saveCloudVmsConfig");
    expect(storeSource).toContain("createProvisionedVm");
    expect(storeSource).toContain("teardownProvisionedVm");
  });

  it("reads approvals after the rest of the panel, and takes the hourly estimate from a number input", () => {
    // The approvals read asks ssh about each approved host; it must not hold the first render.
    const refreshGlobalIdx = storeSource.indexOf("async function refreshGlobal");
    const refreshSessionsIdx = storeSource.indexOf("async function refreshSessions");
    const refresh = storeSource.slice(refreshGlobalIdx, refreshSessionsIdx);
    expect(refresh).not.toContain("listRunnerApprovals()");
    expect(refresh).toContain("refreshApprovals()");
    // `<input type="number">` binds a number, or null once cleared: never call string methods on it.
    expect(source).toContain("parseHourlyEstimateCents(vmHourlyCents)");
    expect(source).not.toContain("vmHourlyCents.trim()");
  });
});
