// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import type { ToolStatus, ToolsStatus } from "../tools/externalTools";
import {
  applyActionFailure,
  applyRefreshFailure,
  applyRefreshSuccess,
  initialExternalToolsPanelState,
  runExternalToolsRefresh,
  type ExternalToolsPanelState,
} from "../tools/externalToolsPanel";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "ExternalToolsPanel.svelte"), "utf8");

function makeToolStatus(partial: Partial<ToolStatus>): ToolStatus {
  return {
    tool: "devmap",
    installed: false,
    path: null,
    lookup: "missing",
    version: null,
    reason: null,
    source_checkout: null,
    install_ready: true,
    install_block: null,
    install_command: "cargo install --path …",
    ...partial,
  };
}

function makeToolsStatus(overrides?: {
  devmap?: Partial<ToolStatus>;
  manvi?: Partial<ToolStatus>;
}): ToolsStatus {
  return {
    devmap: makeToolStatus({ tool: "devmap", ...overrides?.devmap }),
    manvi: makeToolStatus({ tool: "manvi", ...overrides?.manvi }),
  };
}

describe("externalToolsPanel state transitions", () => {
  it("records loadError on initial probe failure and recovers on retry", async () => {
    let state: ExternalToolsPanelState = initialExternalToolsPanelState();
    const okStatus = makeToolsStatus({ devmap: { installed: true, path: "/usr/local/bin/devmap" } });
    const probe = vi
      .fn<() => Promise<ToolsStatus>>()
      .mockRejectedValueOnce(new Error("probe timed out"))
      .mockResolvedValueOnce(okStatus);

    const firstOk = await runExternalToolsRefresh(
      () => state,
      (next) => {
        state = next;
      },
      probe,
      (err) => (err instanceof Error ? err.message : String(err)),
    );

    expect(firstOk).toBe(false);
    expect(state.status).toBeNull();
    expect(state.loadError).toBe("probe timed out");
    expect(state.actionError).toBeNull();
    expect(state.loading).toBe(false);

    const retryOk = await runExternalToolsRefresh(
      () => state,
      (next) => {
        state = next;
      },
      probe,
      (err) => (err instanceof Error ? err.message : String(err)),
    );

    expect(retryOk).toBe(true);
    expect(state.status).toEqual(okStatus);
    expect(state.loadError).toBeNull();
    expect(state.actionError).toBeNull();
    expect(state.loading).toBe(false);
    expect(probe).toHaveBeenCalledTimes(2);
  });

  it("ignores overlapping refresh calls while a probe is already in flight", async () => {
    let state: ExternalToolsPanelState = initialExternalToolsPanelState();
    let resolveProbe!: (value: ToolsStatus) => void;
    const probe = vi.fn<() => Promise<ToolsStatus>>(
      () =>
        new Promise((resolve) => {
          resolveProbe = resolve;
        }),
    );

    const first = runExternalToolsRefresh(
      () => state,
      (next) => {
        state = next;
      },
      probe,
      String,
    );
    expect(state.loading).toBe(true);

    const duplicate = await runExternalToolsRefresh(
      () => state,
      (next) => {
        state = next;
      },
      probe,
      String,
    );
    expect(duplicate).toBe(false);
    expect(probe).toHaveBeenCalledTimes(1);

    resolveProbe(makeToolsStatus());
    expect(await first).toBe(true);
    expect(state.loading).toBe(false);
  });

  it("keeps loaded tool rows visible by writing refresh failures to actionError when status exists", () => {
    const loaded = applyRefreshSuccess(initialExternalToolsPanelState(), makeToolsStatus());
    const afterFailure = applyRefreshFailure(loaded, "status refresh failed");

    expect(afterFailure.status).toEqual(loaded.status);
    expect(afterFailure.loadError).toBeNull();
    expect(afterFailure.actionError).toBe("status refresh failed");
  });

  it("keeps tool rows visible on row action failure and clears actionError on next successful refresh", () => {
    const loaded = applyRefreshSuccess(initialExternalToolsPanelState(), makeToolsStatus());
    const failedAction = applyActionFailure(loaded, "could not disable tool");

    expect(failedAction.status).toEqual(loaded.status);
    expect(failedAction.loadError).toBeNull();
    expect(failedAction.actionError).toBe("could not disable tool");

    const refreshed = applyRefreshSuccess(failedAction, makeToolsStatus({ manvi: { installed: true } }));
    expect(refreshed.actionError).toBeNull();
    expect(refreshed.loadError).toBeNull();
    expect(refreshed.status?.manvi.installed).toBe(true);
  });
});

describe("ExternalToolsPanel.svelte", () => {
  it("compiles cleanly", () => {
    const result = compile(source, {
      filename: "ExternalToolsPanel.svelte",
      generate: "server",
    });
    expect(result.js.code.length).toBeGreaterThan(0);
  });

  it("offers an in-panel recovery button on loadError that disables while loading", () => {
    const loadErrorBranch = source.slice(
      source.indexOf("{#if loadError}"),
      source.indexOf("{:else if !status}"),
    );
    expect(loadErrorBranch).toContain('role="alert"');
    expect(loadErrorBranch).toContain("disabled={loading}");
    expect(loadErrorBranch).toContain("onclick={() => void refresh()}");
    expect(loadErrorBranch).toContain("Try again");
  });

  it("renders a dismissible actionError alert above the tool rows without hiding them", () => {
    const loadedBranch = source.slice(
      source.indexOf("{:else}\n    {#if actionError}"),
      source.indexOf("{#each rows as row"),
    );
    expect(loadedBranch).toContain('role="alert"');
    expect(loadedBranch).toContain("{actionError}");
    expect(loadedBranch).toContain('aria-label="Dismiss error"');
    expect(loadedBranch).toContain("actionError: null");
  });

  it("routes toggleDisabled and uninstall failures to actionError instead of loadError", () => {
    const toggleBlock = source.slice(
      source.indexOf("async function toggleDisabled"),
      source.indexOf("async function uninstall"),
    );
    const uninstallBlock = source.slice(
      source.indexOf("async function uninstall"),
      source.indexOf("onMount("),
    );

    for (const block of [toggleBlock, uninstallBlock]) {
      expect(block).toContain("actionError: null");
      expect(block).toContain("applyActionFailure(");
      expect(block).not.toContain("loadError =");
    }
  });

  it("gates the Uninstall button on row.installed so uninstalled rows cannot invoke confirmAndUninstall", () => {
    expect(source).toMatch(
      /\{#if row\.installed\}\s*<button[\s\S]*?onclick=\{\(\) => void uninstall\(row\.tool\)\}[\s\S]*?Uninstall[\s\S]*?<\/button>\s*\{\/if\}/,
    );
  });
});
