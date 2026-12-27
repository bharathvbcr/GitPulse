// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import MaviChanges from "./MaviChanges.svelte";
import { emptyThread, applyLine } from "../../mavi/reduce";

const newThreadSource = readFileSync(new URL("./MaviNewThread.svelte", import.meta.url), "utf8");
const composerSource = readFileSync(new URL("./MaviComposer.svelte", import.meta.url), "utf8");
const changesSource = readFileSync(new URL("./MaviChanges.svelte", import.meta.url), "utf8");
const paneSource = readFileSync(new URL("./MaviPane.svelte", import.meta.url), "utf8");
const viewSource = readFileSync(new URL("./MaviView.svelte", import.meta.url), "utf8");
const typesSource = readFileSync(new URL("../../mavi/types.ts", import.meta.url), "utf8");
const clientSource = readFileSync(new URL("../../mavi/client.ts", import.meta.url), "utf8");

describe("Mavi unified SSH parity — fail-before-fix frontend suite", () => {
  it("MaviNewThread wires RunnerService onboarding (listRunners, addRunner, probeRunner) and supports SSH for Claude, Codex, ACP, and Manvi", () => {
    expect(newThreadSource).toContain("listRunners");
    expect(newThreadSource).toContain("addRunner");
    expect(newThreadSource).toContain("probeRunner");
    expect(newThreadSource).toContain('"manvi"');
    // SSH toggle must not be restricted to Claude-only
    expect(newThreadSource).not.toContain("Only Claude Code runs on an SSH host.");
    expect(newThreadSource).not.toContain('if (where === "ssh" && agent === "claude")');
    // Remote @ mentions must use remote files when where === "ssh"
    expect(newThreadSource).toContain("listRemoteFiles");
  });

  it("MaviComposer loads remote files for SSH targets instead of falling back to local repoPath", () => {
    expect(composerSource).toContain("remoteTarget");
    expect(composerSource).toContain("listRemoteFiles");
    // MaviPane must pass remoteTarget and must not fall back to $currentRepoPath on SSH targets
    expect(paneSource).toContain("remoteTarget=");
    expect(paneSource).not.toContain("repoPath={root ?? $currentRepoPath}");
  });

  it("MaviChanges exposes remote file preview and diff inspection when root is null and remoteTarget is provided", () => {
    const { warnings } = compile(changesSource, { generate: "client", filename: "MaviChanges.svelte" });
    expect(warnings).toEqual([]);

    const thread = emptyThread();
    applyLine(
      thread,
      JSON.stringify({ type: "mavi_user", text: "edit main.rs" }),
      1,
      900,
    );
    applyLine(
      thread,
      JSON.stringify({
        type: "assistant",
        message: {
          id: "msg-1",
          content: [
            {
              type: "tool_use",
              id: "tool-edit-1",
              name: "Edit",
              input: {
                file_path: "/srv/app/src/main.rs",
                old_string: "old",
                new_string: "new",
              },
            },
          ],
        },
      }),
      2,
      1000,
    );

    const html = render(MaviChanges, {
      props: {
        thread,
        root: null,
        remoteTarget: { host: "devbox", dir: "/srv/app", runnerId: "runner-1" },
        threadKey: "thread-ssh-1",
        sessionId: "mavi-ssh-1",
        focus: "/srv/app/src/main.rs",
        turn: 1,
        onHide: vi.fn(),
      } as never,
    }).body;

    expect(html).toContain('data-testid="mavi-change-preview-remote"');
    expect(html).toContain('data-testid="mavi-change-diff-remote"');
    expect(viewSource).toContain("remoteTarget=");
  });

  it("Mavi types and client expose MaviBackend manvi, runner_id on SSH target, and remote file IPC commands", () => {
    expect(typesSource).toContain('"manvi"');
    expect(typesSource).toContain("runner_id");
    expect(clientSource).toContain("cmd_mavi_list_remote_files");
    expect(clientSource).toContain("cmd_mavi_read_remote_file");
  });
});
