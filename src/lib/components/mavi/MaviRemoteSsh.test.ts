// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import MaviChanges from "./MaviChanges.svelte";
import MaviRemoteFilePreview from "./MaviRemoteFilePreview.svelte";
import MaviNewThread from "./MaviNewThread.svelte";
import { composerDraftStore, maviNewThreadDraftKey } from "../../stores/composerDraftStore";
import { emptyThread, applyLine } from "../../mavi/reduce";

const newThreadSource = readFileSync(new URL("./MaviNewThread.svelte", import.meta.url), "utf8");
const composerSource = readFileSync(new URL("./MaviComposer.svelte", import.meta.url), "utf8");
const changesSource = readFileSync(new URL("./MaviChanges.svelte", import.meta.url), "utf8");
const paneSource = readFileSync(new URL("./MaviPane.svelte", import.meta.url), "utf8");
const previewSource = readFileSync(new URL("./MaviRemoteFilePreview.svelte", import.meta.url), "utf8");
const viewSource = readFileSync(new URL("./MaviView.svelte", import.meta.url), "utf8");
const typesSource = readFileSync(new URL("../../mavi/types.ts", import.meta.url), "utf8");
const clientSource = readFileSync(new URL("../../mavi/client.ts", import.meta.url), "utf8");

describe("Mavi unified SSH parity — fail-before-fix frontend suite", () => {
  it("MaviNewThread wires RunnerService onboarding (listRunners, addRunner, probeRunner)", () => {
    expect(newThreadSource).toContain("listRunners");
    expect(newThreadSource).toContain("addRunner");
    expect(newThreadSource).toContain("probeRunner");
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

  it("MaviChanges offers a remote file preview, and the preview shows the file and its diff", () => {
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

    const changes = (more: object) => render(MaviChanges, {
      props: {
        thread,
        root: null,
        ...more,
        threadKey: "thread-ssh-1",
        sessionId: "mavi-ssh-1",
        focus: "/srv/app/src/main.rs",
        turn: 1,
        onHide: vi.fn(),
      } as never,
    }).body;

    expect(changes({ onPreviewRemote: vi.fn() })).toContain('data-testid="mavi-change-preview-remote"');
    expect(changes({})).not.toContain('data-testid="mavi-change-preview-remote"');
    expect(viewSource).toContain("onPreviewRemote={remoteTarget ?");
    expect(viewSource).toContain("<MaviRemoteFilePreview");

    const compiled = compile(previewSource, { generate: "client", filename: "MaviRemoteFilePreview.svelte" });
    expect(compiled.warnings).toEqual([]);
    const preview = (sessionId: string | null) =>
      render(MaviRemoteFilePreview, {
        props: { target: { host: "devbox", dir: "/srv/app" }, path: "src/main.rs", sessionId, onclose: vi.fn() },
      }).body;
    expect(preview("mavi-ssh-1")).toContain("src/main.rs");
    expect(preview("mavi-ssh-1")).toContain('data-testid="mavi-remote-preview-diff"');
    // No session knows the changes of a thread that is not running.
    expect(preview(null)).not.toContain('data-testid="mavi-remote-preview-diff"');
    // Nor does the host read a file for a chat it has no session of.
    expect(preview(null)).toContain("Resume this chat to read its files on devbox.");
    expect(preview("mavi-ssh-1")).not.toContain("Resume this chat");
  });

  it("offers to save a host in plain words, and only as a button until it is asked for", () => {
    const key = maviNewThreadDraftKey(null);
    composerDraftStore.set(key, {
      kind: "mavi-new-thread", message: "go", where: "ssh", host: "devbox", dir: "~/app",
      newWorktree: false, agent: "claude", mode: "ask", attachments: [],
    });
    try {
      const { body } = render(MaviNewThread, { props: { onStarted: vi.fn() } });
      expect(body).toContain('data-testid="mavi-ssh-save-host"');
      expect(body).not.toContain('data-testid="mavi-ssh-hostkey-recovery"');
      expect(body).not.toMatch(/RunnerService|TOFU/);
    } finally {
      composerDraftStore.delete(key);
    }
    const markup = newThreadSource.slice(newThreadSource.indexOf("</script>"));
    expect(markup).not.toMatch(/RunnerService|TOFU|cert-authority<\/code>/);
  });

  it("offers no container runner: a thread there would run on the machine around it", () => {
    expect(newThreadSource).toContain("list.filter((r) => !r.container)");
  });

  it("Mavi types and client expose runner_id on SSH target, and remote file IPC commands", () => {
    expect(typesSource).toContain("runner_id");
    expect(clientSource).toContain("cmd_mavi_list_remote_files");
    expect(clientSource).toContain("cmd_mavi_read_remote_file");
  });
});
