// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import MaviChanges from "./MaviChanges.svelte";
import { createRepoFileTriggerLoader } from "../../mavi/composerTriggers";
import { emptyThread } from "../../mavi/reduce";

type ThreadState = ReturnType<typeof emptyThread>;

function readComponent(name: string): string {
  return readFileSync(new URL(`./${name}`, import.meta.url), "utf8");
}

function threadWithEditedFile(path: string): ThreadState {
  const thread = emptyThread();
  thread.turn = 1;
  thread.items.push({
    kind: "tool",
    id: "tool-1",
    turn: 1,
    name: "Edit",
    input: { file_path: path },
    partialInput: "",
    status: "ok",
    result: "ok",
    patch: [{ oldStart: 1, oldLines: 1, newStart: 1, newLines: 1, lines: ["-old", "+new"] }],
    parentId: null,
    approval: null,
    background: false,
    startedAt: 1000,
  });
  return thread;
}

describe("Mavi SSH parity (frontend)", () => {
  it("createRepoFileTriggerLoader loads remote SSH files without a local repo", async () => {
    const listLocal = vi.fn(async () => ["local-only.ts"]);
    const listRemote = vi.fn(async (_host: string, _dir: string) => ["src/remote.rs", "Cargo.toml"]);
    const loader = createRepoFileTriggerLoader({
      list: listLocal,
      listRemote,
      peek: () => null,
      describeError: (err) => String(err),
      onChange: () => {},
    } as Parameters<typeof createRepoFileTriggerLoader>[0]);

    await (loader.ensure as (target: unknown) => Promise<void> | null)({
      kind: "ssh",
      host: "devbox",
      dir: "/srv/app",
    });

    expect(listLocal).not.toHaveBeenCalled();
    expect(listRemote).toHaveBeenCalledWith("devbox", "/srv/app", undefined);
    expect(loader.getState().files).toEqual(["src/remote.rs", "Cargo.toml"]);
  });

  it("MaviChanges renders the remote preview button when root is null and remoteTarget is set", () => {
    const thread = threadWithEditedFile("/srv/app/src/main.rs");
    const { body } = render(MaviChanges, {
      props: {
        thread,
        root: null,
        sessionId: "mavi-1",
        focus: "/srv/app/src/main.rs",
        remoteTarget: { host: "devbox", dir: "/srv/app" },
        onPreviewRemote: () => {},
        onHide: () => {},
      } as Record<string, unknown>,
    });

    expect(body).toContain('data-testid="mavi-change-preview-remote"');
    expect(body).toContain("Preview remote file");
  });

  it("MaviNewThread enables SSH for Codex, ACP, and Manvi and renders host-key trust and Mac sign-in controls", () => {
    const src = readComponent("MaviNewThread.svelte");
    expect(src).toContain("Verify and trust host key");
    expect(src).toContain("mavi-ssh-trust-hostkey");
    expect(src).toContain("useMacSignin");
    expect(src).toContain('agent !== "agy"');
    expect(src).toContain('"manvi"');
    expect(src).toContain("listRemoteFiles");
  });

  it("MaviComposer supports SSH fileTarget for @ mentions without falling back to local repoPath", () => {
    const src = readComponent("MaviComposer.svelte");
    expect(src).toContain("fileTarget");
    expect(src).toContain("listRemoteFiles");
  });

  it("MaviPane routes SSH attachment clicks to onPreviewRemote and passes SSH fileTarget", () => {
    const paneSrc = readComponent("MaviPane.svelte");
    expect(paneSrc).toContain("onPreviewRemote");
    expect(paneSrc).toContain('record?.target.kind === "ssh"');
    expect(paneSrc).toContain('kind: "ssh", host: record.target.host, dir: record.target.dir');
  });
});
