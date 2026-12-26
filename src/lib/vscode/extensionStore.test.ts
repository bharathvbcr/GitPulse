// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";

const host = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn() }));
vi.mock("../ipc/invoke", () => ({ invoke: host.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: host.listen }));

import {
  extensionsRevision,
  extensionStore,
  languageForPath,
  snippetsForLanguage,
  startExtensions,
} from "./extensionStore";
import { vscodeIdForPath, vscodeIdsFor } from "./languageIds";
import type { ExtensionLanguage, ExtensionSnippet, ExtensionsSnapshot, InstalledExtensionView } from "./types";

const snippet = (name: string, languages: string[]): ExtensionSnippet => ({
  name, prefixes: [name], body: name, description: "", languages,
});
const language = (id: string, extra: Partial<ExtensionLanguage> = {}): ExtensionLanguage => ({
  id, extensions: [], filenames: [], line_comment: null, block_comment: null, brackets: [], auto_closing_pairs: [], ...extra,
});
const extension = (
  id: string,
  parts: { snippets?: ExtensionSnippet[]; languages?: ExtensionLanguage[] } = {},
  extra: Partial<InstalledExtensionView> = {},
): InstalledExtensionView => ({
  contributions: {
    id, display_name: id, version: "1", description: "", themes: [], snippets: [], languages: [], not_supported: [], ...parts,
  },
  enabled: true, content_sha256: "h", needs_consent: false, error: null, ...extra,
});
const snapshot = (extensions: InstalledExtensionView[], extra: Partial<ExtensionsSnapshot> = {}): ExtensionsSnapshot => ({
  safe_mode: false, extensions_dir: "/ext", state_error: null, extensions, ...extra,
});
async function load(next: ExtensionsSnapshot) {
  host.invoke.mockResolvedValueOnce(next);
  await extensionStore.refresh();
}
const names = (id: string) => snippetsForLanguage(id).map((s) => s.name);

beforeEach(async () => {
  host.invoke.mockReset();
  host.listen.mockReset();
  await load(snapshot([]));
  host.invoke.mockClear();
});

describe("extension commands", () => {
  it.each([
    ["refresh", () => extensionStore.refresh(), ["cmd_vscode_extensions_list"]],
    ["install", () => extensionStore.install("/a.vsix"), ["cmd_vscode_extensions_install", { source: "/a.vsix" }]],
    ["enable", () => extensionStore.setEnabled("a.b", true, "h"), ["cmd_vscode_extensions_set_enabled", { extensionId: "a.b", enabled: true, expectedSha256: "h" }]],
    ["disable", () => extensionStore.setEnabled("a.b", false), ["cmd_vscode_extensions_set_enabled", { extensionId: "a.b", enabled: false, expectedSha256: null }]],
    ["uninstall", () => extensionStore.uninstall("a.b"), ["cmd_vscode_extensions_uninstall", { extensionId: "a.b" }]],
  ] as const)("%s sends its command and adopts the answer", async (_name, run, call) => {
    host.invoke.mockResolvedValueOnce(snapshot([], { extensions_dir: "/after" }));
    const before = get(extensionsRevision);
    await run();
    expect(host.invoke.mock.calls).toEqual([call]);
    expect(get(extensionStore).extensions_dir).toBe("/after");
    expect(get(extensionsRevision)).toBe(before + 1);
  });

  it("drops an older answer that arrives after a newer one", async () => {
    let answer: (value: ExtensionsSnapshot) => void = () => {};
    host.invoke.mockReturnValueOnce(new Promise((resolve) => (answer = resolve)));
    const slow = extensionStore.refresh();
    await load(snapshot([], { extensions_dir: "/newer" }));
    answer(snapshot([], { extensions_dir: "/older" }));
    expect((await slow).extensions_dir).toBe("/newer");
    expect(get(extensionStore).extensions_dir).toBe("/newer");
  });

  it("throws a refused change and reads the list again, since the change outdated any read on its way", async () => {
    host.invoke.mockRejectedValueOnce(new Error("hash differs"));
    host.invoke.mockResolvedValueOnce(snapshot([], { extensions_dir: "/fresh" }));
    await expect(extensionStore.setEnabled("a.b", true, "old")).rejects.toThrow("hash differs");
    await vi.waitFor(() => expect(get(extensionStore).extensions_dir).toBe("/fresh"));
  });
});

describe("which extensions contribute", () => {
  const parts = { snippets: [snippet("s", ["rust"])], languages: [language("zig", { extensions: [".zig"] })] };

  it("an enabled, approved one does", async () => {
    await load(snapshot([extension("a.b", parts)]));
    expect(names("rust")).toEqual(["s"]);
    expect(languageForPath("src/main.zig")?.id).toBe("zig");
  });

  it.each([
    ["is off", { enabled: false }, {}],
    ["needs consent", { needs_consent: true }, {}],
    ["could not be read", { error: "corrupt" }, {}],
    ["safe mode is on", {}, { safe_mode: true }],
    ["the approvals are unreadable", {}, { state_error: "bad json" }],
  ] as const)("none does when it %s", async (_why, view, whole) => {
    await load(snapshot([extension("a.b", parts, view)], whole));
    expect(names("rust")).toEqual([]);
    expect(languageForPath("src/main.zig")).toBeNull();
  });

  it("everything stops contributing when the list cannot be read, and the reason is kept", async () => {
    await load(snapshot([extension("a.b", parts)]));
    host.invoke.mockRejectedValueOnce(new Error("disk gone"));
    await extensionStore.refresh();
    expect(names("rust")).toEqual([]);
    expect(languageForPath("a.zig")).toBeNull();
    expect(get(extensionStore)).toMatchObject({ extensions: [], read_error: "disk gone" });
  });
});

describe("snippetsForLanguage", () => {
  it("covers a Waylode family, takes a VS Code id exactly, and adds snippets for every language", async () => {
    await load(snapshot([extension("a.b", {
      snippets: [snippet("ts", ["typescript"]), snippet("tsx", ["TypeScriptReact"]), snippet("any", []), snippet("py", ["python"])],
    })]));
    expect(names("typescript")).toEqual(["ts", "tsx", "any"]);
    expect(names("typescriptreact")).toEqual(["tsx", "any"]);
    expect(names("zig")).toEqual(["any"]);
  });

  it("does not search again for the same language, until the extensions change", async () => {
    await load(snapshot([extension("a.b", { snippets: [snippet("r", ["rust"])] })]));
    expect(snippetsForLanguage("rust")).toBe(snippetsForLanguage("rust"));
    await load(snapshot([]));
    expect(names("rust")).toEqual([]);
  });
});

describe("languageForPath", () => {
  it("prefers a whole name, then the longest ending", async () => {
    await load(snapshot([extension("a.b", { languages: [
      language("php", { extensions: [".php"] }),
      language("blade", { extensions: [".blade.php"] }),
      language("just", { filenames: ["Justfile"] }),
    ] })]));
    expect(languageForPath("views/home.blade.php")?.id).toBe("blade");
    expect(languageForPath("a/B.PHP")?.id).toBe("php");
    expect(languageForPath("justfile")?.id).toBe("just");
    expect(languageForPath("a.php/readme")).toBeNull();
  });

  it("finds an extension that configures a language Waylode knows without listing its files", async () => {
    await load(snapshot([
      extension("a.b", { languages: [language("python", { line_comment: "#" })] }),
      extension("c.d", { languages: [language("python", { extensions: [".pyx"], line_comment: "//", brackets: [["(", ")"]] })] }),
    ]));
    expect(languageForPath("a.py")).toMatchObject({ id: "python", line_comment: "#", brackets: [["(", ")"]] });
    expect(languageForPath("a.pyx")?.line_comment).toBe("#");
  });
});

describe("language ids", () => {
  it("tells apart what Waylode colours alike", () => {
    expect(vscodeIdForPath("src/App.tsx")).toBe("typescriptreact");
    expect(vscodeIdForPath("a.scss")).toBe("scss");
    expect(vscodeIdForPath("docker/Dockerfile")).toBe("dockerfile");
    expect(vscodeIdForPath("run.sh")).toBe("shellscript");
    expect(vscodeIdForPath("notes.unknown")).toBeNull();
    expect(vscodeIdsFor("shell")).toEqual(["shellscript"]);
    expect(vscodeIdsFor("constructor")).toEqual(["constructor"]);
  });
});

describe("startExtensions", () => {
  it("reads the list, and again when the app says it changed", async () => {
    host.invoke.mockResolvedValue(snapshot([]));
    const stop = vi.fn();
    host.listen.mockResolvedValue(stop);
    const track = vi.fn();
    startExtensions(track, vi.fn());
    await vi.waitFor(() => expect(track).toHaveBeenCalledWith(stop));
    expect(host.invoke).toHaveBeenCalledTimes(1);
    expect(host.listen.mock.calls[0][0]).toBe("vscode-extensions-changed");
    host.listen.mock.calls[0][1]();
    expect(host.invoke).toHaveBeenCalledTimes(2);
  });

  it("reports that it cannot watch", async () => {
    host.invoke.mockResolvedValue(snapshot([]));
    host.listen.mockRejectedValue(new Error("no bridge"));
    const report = vi.fn();
    startExtensions(vi.fn(), report);
    await vi.waitFor(() => expect(report).toHaveBeenCalledWith("Extensions couldn't watch for changes. no bridge"));
  });
});
