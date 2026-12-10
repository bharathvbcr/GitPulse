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
});
