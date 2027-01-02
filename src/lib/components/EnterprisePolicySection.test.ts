// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import { policyStatus } from "../enterprise/testStatus";
import type { EnterprisePolicyStatus } from "../enterprise/types";
import type { EnforcedIsolationPolicy } from "../isolation/types";
import { loadEnterprisePolicy, resetEnterprisePolicyStore } from "../stores/enterprisePolicyStore";
import {
  DEFAULT_ISOLATION_POLICY,
  loadIsolationState,
  resetIsolationStore,
} from "../stores/isolationStore";
import { lastUpdateCheck, type UpdateCheck } from "../updates/updateCheck";
import EnterprisePolicySection from "./EnterprisePolicySection.svelte";
import IsolationSettingsSection from "./IsolationSettingsSection.svelte";
import SettingsModal from "./SettingsModal.svelte";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("../platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../platform")>()),
  isTauri: () => true,
}));

const path = "/etc/waylode/policy.json";
const text = (body: string) => body.split(/<!--[^>]*-->/).join("").split(/<[^>]+>/).join(" ").replace(/&amp;/g, "&").replace(/\s+/g, " ");
/** The opening tag of the first element matching `marker`. */
const tag = (body: string, marker: string) => {
  const at = body.indexOf(marker);
  expect(at, marker).toBeGreaterThan(-1);
  return body.slice(body.lastIndexOf("<", at), body.indexOf(">", at) + 1);
};

beforeEach(() => {
  invoke.mockReset();
  resetEnterprisePolicyStore();
  resetIsolationStore();
});

async function answer(status: EnterprisePolicyStatus | Error) {
  if (status instanceof Error) invoke.mockRejectedValueOnce(status);
  else invoke.mockResolvedValueOnce(status);
  await loadEnterprisePolicy();
}

describe("EnterprisePolicySection", () => {
  const section = async (status: EnterprisePolicyStatus | Error) => {
    await answer(status);
    return text(render(EnterprisePolicySection, { props: {} }).body);
  };

  it("says in one line that nothing is installed, and where it would be read from", async () => {
    const shown = await section(policyStatus());
    expect(shown).toContain(`No policy file is installed. Waylode would read one from ${path} .`);
    expect(shown).not.toContain("Policy file ");
    expect(shown).not.toContain("Locked");
  });

  it.each([policyStatus(), policyStatus({ state: "unsupported", searched_paths: [] }), new Error("reader stopped")])(
    "offers the browser page whatever the policy is, so one can be written or fixed",
    async (status) => {
      expect(await section(status)).toContain("Open more controls in browser");
    },
  );

  it("never shows a failed read, or one not made yet, as no policy", async () => {
    expect(text(render(EnterprisePolicySection, { props: {} }).body)).toContain("has not been read yet");
    const shown = await section(new Error("reader stopped"));
    expect(shown).toContain("Couldn't read the organization policy");
    expect(shown).toContain("reader stopped");
    expect(shown).not.toContain("No policy file");
  });

  it("says the platform reads no policy rather than that none is installed", async () => {
    const shown = await section(policyStatus({ state: "unsupported", searched_paths: [] }));
    expect(shown).toContain("does not read organization policy files on this operating system");
    expect(shown).not.toContain("No policy file");
  });

  it("lists what a managed policy fixes, what it fails to, and its isolation minimum", async () => {
    const shown = await section(
      policyStatus({
        state: "managed",
        path,
        pinned_channel: "oss-beta",
        custom_update_base_url: "https://updates.acme.example/",
        locked_settings: [{ path: "mcp.terminal", label: "MCP terminal tools", value: "false" }],
        problems: ["unknown key: update_disabled"],
        floor: { trust_level: "enterprise_enforced", org_id: "acme", min_posture: "contained", violations: ["posture raised"], error: null },
      }),
    );
    for (const part of ["Managed", path, "Fixed to oss-beta", "https://updates.acme.example/", "MCP terminal tools", "mcp.terminal", " false ", "Not enforced", "unknown key: update_disabled", "Contained, set by acme", "posture raised"]) {
      expect(shown).toContain(part);
    }
    expect(shown).not.toContain("advisory");
  });

  it("says a local floor is advisory", async () => {
    const shown = await section(
      policyStatus({ floor: { trust_level: "local_advisory", org_id: null, min_posture: "container", violations: [], error: null } }),
    );
    expect(shown).toContain("Container. Read from your own configuration folder, so it is advisory");
  });

  it("gives a rejected policy's reason and consequences, and a broken floor's", async () => {
    const shown = await section(
      policyStatus({
        state: "rejected",
        path,
        reason: "not root-owned",
        floor: { trust_level: "none", org_id: null, min_posture: null, violations: [], error: "bundle expired" },
      }),
    );
    for (const part of ["Rejected", path, "not root-owned", "updates are blocked", "cannot be changed", "bundle expired", "sessions are blocked"]) {
      expect(shown).toContain(part);
    }
  });
});

describe("the Updates page under an organization policy", () => {
  const updates = async (status: EnterprisePolicyStatus | Error) => {
    await answer(status);
    const { body } = render(SettingsModal, { props: { isOpen: true } });
    return body.slice(body.indexOf('id="settings-panel-updates"'));
  };
  const channel = (body: string, name: string) => tag(body, `data-updater-channel="${name}"`);

  it("leaves everything alone on an unmanaged install", async () => {
    const body = await updates(policyStatus());
    expect(body).not.toContain("Managed by your organization");
    expect(channel(body, "oss-beta")).not.toContain("disabled=");
  });

  it("fixes the channel under a pin, with the reason, and still lets you check", async () => {
    const body = await updates(policyStatus({ state: "managed", path, pinned_channel: "oss-stable" }));
    expect(text(body)).toContain("Managed by your organization");
    expect(text(body)).toContain(`The release channel is fixed to oss-stable in ${path}.`);
    expect(channel(body, "oss-stable")).toContain("disabled=");
    expect(channel(body, "oss-beta")).toContain("disabled=");
    // Not read from Rust yet, so neither is claimed to be the one in force.
    expect(channel(body, "oss-stable")).toContain('aria-pressed="false"');
    const row = body.slice(body.indexOf('data-setting="update-now"'));
    expect(row.slice(row.indexOf("<button"), row.indexOf("</button>"))).not.toContain("disabled=");
  });

  it("shows the pinned channel's result even when the preference says another", async () => {
    lastUpdateCheck.set({
      checked: true,
      currentVersion: "0.2.0",
      channel: "oss-beta",
      latestVersion: "9.9.9-beta.1",
      updateAvailable: true,
      releaseUrl: "https://github.com/bharathvbcr/GitPulse/releases",
    } as UpdateCheck);
    try {
      const pinned = await updates(policyStatus({ state: "managed", path, pinned_channel: "oss-beta" }));
      expect(text(pinned)).toContain("9.9.9-beta.1");
      expect(tag(pinned, 'aria-label="Include beta releases in update checks"')).toContain('aria-checked="true"');
      expect(text(await updates(policyStatus()))).not.toContain("9.9.9-beta.1");
    } finally {
      lastUpdateCheck.set(null);
    }
  });

  it("shows a check that failed under a pin, whichever channel it names", async () => {
    lastUpdateCheck.set({
      checked: false,
      currentVersion: "0.2.0",
      channel: "stable",
      latestVersion: "",
      updateAvailable: false,
      releaseUrl: "https://github.com/bharathvbcr/GitPulse/releases",
      error: "no route to host",
    } as UpdateCheck);
    try {
      for (const pinned_channel of ["oss-stable", "oss-beta"]) {
        const body = await updates(policyStatus({ state: "managed", path, pinned_channel }));
        expect(text(body), pinned_channel).toContain("no route to host");
      }
    } finally {
      lastUpdateCheck.set(null);
    }
  });

  it.each([
    ["updates_disabled", policyStatus({ state: "managed", path, updates_disabled: true })],
    ["a rejected policy", policyStatus({ state: "rejected", path, reason: "not root-owned" })],
  ])("turns off checking and the channel under %s", async (_, status) => {
    const body = await updates(status);
    expect(channel(body, "oss-stable")).toContain("disabled=");
    const row = body.slice(body.indexOf('data-setting="update-now"'));
    expect(row.slice(row.indexOf("<button"), row.indexOf(">", row.indexOf("<button")))).toContain("disabled=");
    expect(text(body)).not.toContain("New versions are installed from their release page");
  });

  it("says when the policy could not be read", async () => {
    const body = await updates(new Error("reader stopped"));
    expect(text(body)).toContain("what it restricts here is unknown. reader stopped");
  });

  it("keeps the reason a channel could not be read instead of dropping it", () => {
    // Set from an effect, which a server render does not run; harness/settings.html drives it.
    const source = readFileSync(new URL("./SettingsModal.svelte", import.meta.url), "utf8");
    const from = source.indexOf("async function refreshUpdaterChannelInfo()");
    const refresh = source.slice(from, source.indexOf("async function switchUpdaterChannel", from));
    expect(refresh).toMatch(/catch \(error\) \{\s*updaterChannelError = formatError\(error\);/);
    // What the install can do is still known, so going back stays possible.
    expect(refresh).not.toContain("updaterChannelStatus.set(null)");
    expect(source).toContain("updaterActionBusy || !canRollBack || !updaterChannelInfo?.rollback_available");
    expect(source).toContain("if (rollbackDisabled) return;");
    expect(source).toContain("Couldn't read the release channel: {updaterChannelError}");
  });
});

describe("IsolationSettingsSection under a floor", () => {
  const section = async (enforced: EnforcedIsolationPolicy | Error) => {
    invoke.mockImplementation(async (cmd: string) => {
      if (cmd === "cmd_isolation_get_policy") return DEFAULT_ISOLATION_POLICY;
      if (cmd === "cmd_isolation_probe_backends") return [];
      if (enforced instanceof Error) throw enforced;
      return enforced;
    });
    await loadIsolationState();
    return render(IsolationSettingsSection, { props: { repoPath: null } }).body;
  };
  const floored = (trust_level: EnforcedIsolationPolicy["trust_level"]): EnforcedIsolationPolicy => ({
    saved_policy: DEFAULT_ISOLATION_POLICY,
    policy: { ...DEFAULT_ISOLATION_POLICY, posture: "container" },
    violations: [],
    floor: { min_posture: "container", mandatory_deny_read: [], allowed_domains_cap: [], allow_break_glass_devcontainer: false },
    trust_level,
    org_id: "acme",
  });
  const option = (body: string, name: string) => {
    const found = body.match(new RegExp(`<button[^>]*class="gp-seg-btn[^>]*>(?:<!--[^>]*-->|\\s)*${name}`));
    return found?.[0] ?? "";
  };

  it("takes away the levels below an enforced minimum and says why", async () => {
    const body = await section(floored("enterprise_enforced"));
    expect(option(body, "Native")).toContain("disabled");
    expect(option(body, "Contained")).toContain("disabled");
    expect(option(body, "Container")).toContain('aria-pressed="true"');
    expect(option(body, "Container")).not.toContain("disabled");
    expect(text(body)).toContain("Native and Contained are unavailable: acme requires at least Container.");
  });

  it("leaves every level available under a local advisory floor", async () => {
    const body = await section(floored("local_advisory"));
    expect(option(body, "Native")).toContain("aria-pressed");
    expect(option(body, "Native")).not.toContain("disabled");
    expect(body).not.toContain("isolation-floor-reason");
  });

  it("shows the error, and no level, when the floor could not be read", async () => {
    const body = await section(new Error("bundle expired"));
    expect(text(body)).toContain("Couldn't read isolation settings bundle expired");
    expect(body).not.toContain('aria-label="Runtime isolation level"');
    expect(body).not.toContain('data-testid="commit-signing"');
  });

  it("shows no level while the first answer is on its way", () => {
    invoke.mockReturnValue(new Promise(() => {}));
    void loadIsolationState();
    const { body } = render(IsolationSettingsSection, { props: { repoPath: null } });
    expect(text(body)).toContain("Reading isolation settings");
    expect(body).not.toContain('aria-label="Runtime isolation level"');
  });

  it("offers both logs without an open repository", async () => {
    const body = await section(floored("none"));
    expect(text(body)).toContain("Egress log");
    expect(text(body)).toContain("Signing log");
  });
});
