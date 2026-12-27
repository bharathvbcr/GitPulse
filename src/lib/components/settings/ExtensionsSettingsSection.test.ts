// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";

const host = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("../../ipc/invoke", () => ({ invoke: host.invoke }));

import { withoutComments } from "../../__tests__/markupText";
import { extensionStore } from "../../vscode/extensionStore";
import type { ExtensionsSnapshot, InstalledExtensionView } from "../../vscode/types";
import ExtensionsSettingsSection from "./ExtensionsSettingsSection.svelte";

const view = (extra: Partial<InstalledExtensionView> = {}): InstalledExtensionView => ({
  contributions: {
    id: "acme.paper", display_name: "Paper", version: "2.1.0", description: "Calm colors",
    themes: [{ label: "Paper Light", appearance: "light", json: "{}" }],
    snippets: [{ name: "loop", prefixes: ["fori"], body: "", description: "", languages: ["rust"] }],
    languages: [],
    not_supported: ["Commands (3)", "The extension's program (main)"],
  },
  enabled: false, content_sha256: "abc123", needs_consent: false, error: null, ...extra,
});

async function draw(extensions: InstalledExtensionView[], extra: Partial<ExtensionsSnapshot> = {}) {
  host.invoke.mockResolvedValueOnce({ safe_mode: false, extensions_dir: "/ext", state_error: null, extensions, ...extra });
  await extensionStore.refresh();
  return withoutComments(render(ExtensionsSettingsSection).body).replace(/\s+/g, " ");
}
const themeButton = (body: string) => /<button[^>]*aria-label="Use this theme: Paper Light"[^>]*>/.exec(body)?.[0] ?? "";

beforeEach(() => void host.invoke.mockReset());

describe("ExtensionsSettingsSection", () => {
  it("says first that extension code does not run", async () => {
    const body = await draw([view()]);
    expect(body).toContain("Waylode reads an extension's themes, snippets and language settings. It does not run extension code");
    expect(body.indexOf("It does not run extension code")).toBeLessThan(body.indexOf("Paper"));
  });

  it("lists what is used and what will not work, both open to view", async () => {
    const body = await draw([view()]);
    expect(body).toContain("1 snippet");
    expect(body).toContain("for rust: fori");
    expect(body).toContain("What will not work");
    for (const part of ["Commands (3)", "The extension's program (main)"]) expect(body).toContain(part);
    expect(body).not.toContain("<details");
  });

  it("asks for consent to the whole hash, and offers the theme only once the extension is on", async () => {
    const off = await draw([view()]);
    expect(off).toContain('data-testid="extension-consent"');
    expect(off).toContain("SHA-256: abc123");
    expect(themeButton(off)).toContain("disabled");

    const on = await draw([view({ enabled: true })]);
    expect(on).not.toContain('data-testid="extension-consent"');
    expect(themeButton(on)).not.toBe("");
    expect(themeButton(on)).not.toContain("disabled");
    expect(on).toContain("Turn off");
  });

  it("asks again when the files changed since they were approved", async () => {
    const body = await draw([view({ enabled: true, needs_consent: true })]);
    expect(body).toContain("Needs review");
    expect(body).toContain('data-testid="extension-consent"');
    expect(themeButton(body)).toContain("disabled");
  });

  it("offers no way to enable an extension that could not be read", async () => {
    const body = await draw([view({ error: "bad archive" })]);
    expect(body).toContain("bad archive");
    expect(body).not.toContain('data-testid="extension-consent"');
  });

  it("does not present a failed read as an empty list", async () => {
    host.invoke.mockRejectedValueOnce(new Error("disk gone"));
    await extensionStore.refresh();
    const { body } = render(ExtensionsSettingsSection);
    expect(body).toContain("disk gone");
    expect(body).not.toContain("No extensions installed");
  });

  it("says when saved approvals could not be read", async () => {
    expect(await draw([view({ enabled: true })], { state_error: "approvals.json is damaged" })).toContain(
      "approvals.json is damaged. Every extension is off until you enable it again.",
    );
  });
});
