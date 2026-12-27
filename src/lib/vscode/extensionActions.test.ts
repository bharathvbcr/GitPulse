// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";

const host = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("../ipc/invoke", () => ({ invoke: host.invoke }));

import { interfaceStore } from "../stores/interfaceStore";
import { themeStore } from "../stores/themeStore";
import { contributionLines, enableShown, EXTENSION_CHANGED_MESSAGE, NAMES_SHOWN, useExtensionTheme } from "./extensionActions";
import type { ExtensionContributions, InstalledExtensionView } from "./types";

const contributions = (extra: Partial<ExtensionContributions> = {}): ExtensionContributions => ({
  id: "a.b", display_name: "A", version: "1", description: "", themes: [], snippets: [], languages: [], not_supported: [], ...extra,
});
const shown: InstalledExtensionView = {
  contributions: contributions(), enabled: false, content_sha256: "seen", needs_consent: false, error: null,
};
const listing = (extensions: InstalledExtensionView[]) => ({ safe_mode: false, extensions_dir: "", state_error: null, extensions });

beforeEach(() => void host.invoke.mockReset());

describe("enableShown", () => {
  it("approves the hash that was on the card", async () => {
    host.invoke.mockResolvedValue(listing([shown]));
    expect(await enableShown(shown)).toBeNull();
    expect(host.invoke.mock.calls.at(-1)).toEqual([
      "cmd_vscode_extensions_set_enabled",
      { extensionId: "a.b", enabled: true, expectedSha256: "seen" },
    ]);
  });

  it.each([
    ["changed", [{ ...shown, content_sha256: "other" }]],
    ["gone", []],
  ])("approves nothing when the extension is %s", async (_why, extensions) => {
    host.invoke.mockResolvedValue(listing(extensions));
    expect(await enableShown(shown)).toBe(EXTENSION_CHANGED_MESSAGE);
    expect(host.invoke.mock.calls.map((call) => call[0])).toEqual(["cmd_vscode_extensions_list"]);
  });

  it("approves nothing when the list cannot be read", async () => {
    host.invoke.mockRejectedValue(new Error("disk gone"));
    expect(await enableShown(shown)).toBe("disk gone");
    expect(host.invoke).toHaveBeenCalledTimes(1);
  });
});

describe("useExtensionTheme", () => {
  const json = JSON.stringify({ colors: { "editor.background": "#fdf6e3", focusBorder: "#268bd2" } });

  it("applies the theme and shelves it under the extension's label, in its declared appearance", async () => {
    const used = await useExtensionTheme({ label: "Paper Light", appearance: "light", json });
    expect(used).toMatchObject({ ok: true });
    const prefs = get(interfaceStore);
    expect(prefs.customTheme).toMatchObject({ name: "Paper Light", appearance: "light" });
    expect(prefs.savedThemes.map((theme) => theme.name)).toContain("Paper Light");
    expect(get(themeStore)).toBe("light");
  });

  it("changes nothing for a theme the importer refuses, and says why", async () => {
    const before = get(interfaceStore).customTheme;
    const used = await useExtensionTheme({ label: "Broken", appearance: "dark", json: "{}" });
    expect(used).toEqual({ ok: false, reason: "The theme file has no VS Code `colors` object." });
    expect(get(interfaceStore).customTheme).toBe(before);
  });
});

describe("contributionLines", () => {
  it("counts the names it does not list", () => {
    const snippets = Array.from({ length: NAMES_SHOWN + 5 }, (_, i) => ({
      name: `n${i}`, prefixes: [`p${i}`], body: "", description: "", languages: i === 0 ? [] : ["rust"],
    }));
    const [line] = contributionLines(contributions({ snippets }));
    expect(line.title).toBe(`${NAMES_SHOWN + 5} snippets`);
    expect(line.detail).toContain("for every language, rust: p0, p1");
    expect(line.detail).toMatch(/, and 5 more$/);
  });

  it("lists nothing for an extension with nothing to use", () => {
    expect(contributionLines(contributions())).toEqual([]);
  });
});
