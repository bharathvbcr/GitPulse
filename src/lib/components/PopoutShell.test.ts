import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { createFeatureStore } from "../features/featureStore";

const popoutShellSource = readFileSync(new URL("./PopoutShell.svelte", import.meta.url), "utf8");
const diffViewerSource = readFileSync(new URL("./DiffViewer.svelte", import.meta.url), "utf8");
const terminalPanelSource = readFileSync(
  new URL("./TerminalPanel.svelte", import.meta.url),
  "utf8",
);
const appSource = readFileSync(new URL("../../App.svelte", import.meta.url), "utf8");
const popoutCapability = JSON.parse(
  readFileSync(
    new URL("../../../src-tauri/capabilities/popout.json", import.meta.url),
    "utf8",
  ),
) as { windows: string[]; permissions: string[] };

describe("PopoutShell minimal diff-only contract", () => {
  it("mounts only DiffViewer and never imports TerminalPanel", () => {
    expect(popoutShellSource).toContain('import("./DiffViewer.svelte")');
    expect(popoutShellSource).not.toContain("TerminalPanel");
    expect(popoutShellSource).not.toContain("Detached Terminal");
    expect(popoutShellSource).toContain("props={{ isPopout: true }}");
  });

  it("hides the nested popout trigger inside detached DiffViewer instances", () => {
    expect(diffViewerSource).toMatch(/let\s*\{\s*isPopout\s*=\s*false\s*\}/);
    expect(diffViewerSource).toContain("{#if !isPopout}");
    expect(diffViewerSource).toContain('data-testid="diff-popout-btn"');
  });

  it("removes terminal popout triggers so hide:terminal cannot be bypassed", () => {
    expect(terminalPanelSource).not.toContain("openPopoutWindow");
    expect(terminalPanelSource).not.toContain("onPopout=");
    expect(appSource).toContain("parsePopoutQuery(window.location.search) !== null");
    expect(appSource).not.toContain("popout=(diff|terminal)");
  });

  it("loads featureStore via cmd_features, which popout.json grants", async () => {
    expect(popoutShellSource).toContain("featureStore.load()");
    expect(popoutCapability.windows).toEqual(["waylode-popout-diff-*"]);
    expect(popoutCapability.permissions).toContain("allow-cmd-features");
    expect(popoutCapability.permissions).toContain("allow-cmd-inspect-trusted-folder");
    expect(popoutCapability.permissions).toContain("allow-cmd-grant-trusted-folder");

    // Verify featureStore.load() succeeds when restricted to popout.json's grants.
    const granted = new Set(popoutCapability.permissions);
    const invoke = vi.fn(async <T,>(cmd: string): Promise<T> => {
      const perm = `allow-${cmd.replace(/_/g, "-")}`;
      if (!granted.has(perm)) {
        throw new Error(`Command ${cmd} not allowed by ACL`);
      }
      return {
        disabled: ["hide:terminal"],
        unreadable: false,
        error: null,
        knownBackground: [],
      } as unknown as T;
    });
    const store = createFeatureStore({
      invoke: <T,>(cmd: string) => invoke(cmd) as Promise<T>,
      storage: null,
    });
    await store.load();
    expect(invoke).toHaveBeenCalledWith("cmd_features");
    let latest: { loaded: boolean; error: string | null; disabled: readonly string[] } | undefined;
    const unsub = store.subscribe((value) => {
      latest = value;
    });
    unsub();
    expect(latest).toMatchObject({
      loaded: true,
      error: null,
      disabled: ["hide:terminal"],
    });
  });
});
