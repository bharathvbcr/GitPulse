import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import RemoteControlStatusCard from "./RemoteControlStatusCard.svelte";
import { SETTINGS_CATALOG } from "../ui/settingsCatalog";

const here = dirname(fileURLToPath(import.meta.url));
const cardSource = readFileSync(join(here, "RemoteControlStatusCard.svelte"), "utf8");
const modalSource = readFileSync(join(here, "SettingsModal.svelte"), "utf8");

describe("RemoteControlStatusCard", () => {
  it("renders status card chrome and CLI provisioning actions via svelte/server", () => {
    const { body } = render(RemoteControlStatusCard);

    expect(body).toContain('data-testid="remote-control-status-card"');
    expect(body).toContain("Remote control relay");
    expect(body).toContain('data-testid="remote-status-refresh"');
    expect(body).toContain('role="switch"');
    expect(body).toContain("Run remote control relay daemon (wayloded --relay)");
    expect(body).toContain('data-testid="remote-cli-actions"');

    // Copyable CLI actions are present as plain copyable commands.
    expect(body).toContain("wayloded relay init --tier pro");
    expect(body).toContain("wayloded relay pair");
    expect(body).toContain("wayloded relay revoke &lt;device-id>");
    expect(body).toContain("wayloded relay grant-pty &lt;session-id> &lt;device-id>");
  });

  it("stays strictly within minimal IPC scope (status + daemon toggle only)", () => {
    expect(cardSource).toContain('invoke<RemoteStatusDto>("cmd_remote_status")');
    expect(cardSource).toContain('invoke<RemoteStatusDto>("cmd_remote_toggle_daemon"');

    // Explicitly out-of-scope interactive desktop controls must not be added.
    expect(cardSource).not.toContain("cmd_remote_pair");
    expect(cardSource).not.toContain("cmd_remote_revoke");
    expect(cardSource).not.toContain("cmd_remote_grant_pty");
    expect(cardSource).not.toContain("<canvas");
  });

  it("is wired into the Agents settings section and search catalog", () => {
    const entry = SETTINGS_CATALOG.find((row) => row.id === "remote-control");
    expect(entry).toBeDefined();
    expect(entry?.section).toBe("agents");
    expect(entry?.keywords).toContain("relay");
    expect(entry?.keywords).toContain("wayloded");
    expect(modalSource).toContain('data-setting="remote-control"');
    expect(modalSource).toContain('<RemoteControlStatusCard active={isOpen && activeSection === "agents"} />');
  });
});
