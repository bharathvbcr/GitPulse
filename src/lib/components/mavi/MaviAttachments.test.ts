// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import ts from "typescript";
import MaviAttachmentBar from "./MaviAttachmentBar.svelte";
import MaviComposer from "./MaviComposer.svelte";
import MaviNewThread from "./MaviNewThread.svelte";
import MaviTimeline from "./MaviTimeline.svelte";
import type { MaviModeId } from "../../mavi/client";
import { runsOverSsh } from "../../mavi/providers";
import { emptyThread } from "../../mavi/reduce";
import { composerDraftStore, maviNewThreadDraftKey, type MaviNewThreadDraft } from "../../stores/composerDraftStore";
import type { MaviAttachmentDraft, MaviAttachmentInfo, ThreadState } from "../../mavi/types";

const attachmentBarSource = readFileSync(new URL("./MaviAttachmentBar.svelte", import.meta.url), "utf8");
const composerSource = readFileSync(new URL("./MaviComposer.svelte", import.meta.url), "utf8");
const newThreadSource = readFileSync(new URL("./MaviNewThread.svelte", import.meta.url), "utf8");
const launchersSource = readFileSync(new URL("../../mavi/launchers.svelte.ts", import.meta.url), "utf8");
const viewSource = readFileSync(new URL("./MaviView.svelte", import.meta.url), "utf8");
const paneSource = readFileSync(new URL("./MaviPane.svelte", import.meta.url), "utf8");
const timelineSource = readFileSync(new URL("./MaviTimeline.svelte", import.meta.url), "utf8");

function makeDraft(overrides: Partial<MaviAttachmentDraft> = {}): MaviAttachmentDraft {
  return {
    id: "att-1",
    path: "/repo/src/app.ts",
    relativePath: "src/app.ts",
    name: "app.ts",
    kind: "file",
    mimeType: "text/typescript",
    sizeBytes: 2048,
    ...overrides,
  };
}

function makeInfo(overrides: Partial<MaviAttachmentInfo> = {}): MaviAttachmentInfo {
  return {
    path: "/repo/docs/spec.md",
    name: "spec.md",
    kind: "file",
    mimeType: "text/markdown",
    sizeBytes: 4096,
    ...overrides,
  };
}

describe("MaviAttachmentBar", () => {
  it("compiles cleanly without warnings", () => {
    const { warnings } = compile(attachmentBarSource, { generate: "client", filename: "MaviAttachmentBar.svelte" });
    expect(warnings).toEqual([]);
  });

  it("renders nothing when attachments is empty", () => {
    const html = render(MaviAttachmentBar, { props: { attachments: [] } }).body;
    expect(html).not.toContain("mavi-att-bar");
  });

  it("renders thumbnail img for images with previewDataUrl and icons for other kinds", () => {
    const html = render(MaviAttachmentBar, {
      props: {
        root: "/repo",
        attachments: [
          makeDraft({
            id: "img-1",
            name: "shot.png",
            path: "/repo/shot.png",
            relativePath: "shot.png",
            kind: "image",
            mimeType: "image/png",
            sizeBytes: 1536,
            previewDataUrl: "data:image/png;base64,AAAA",
          }),
          makeDraft({
            id: "dir-1",
            name: "components",
            path: "/repo/src/components",
            relativePath: "src/components",
            kind: "directory",
            mimeType: "inode/directory",
            sizeBytes: null,
          }),
          makeDraft({
            id: "warn-1",
            name: "huge.png",
            path: "/repo/huge.png",
            relativePath: "huge.png",
            kind: "image",
            mimeType: "image/png",
            sizeBytes: 6 * 1024 * 1024,
            warning: "Exceeds 5 MiB inline limit",
          }),
        ],
        onRemove: vi.fn(),
      },
    }).body;

    expect(html).toContain('src="data:image/png;base64,AAAA"');
    expect(html).toContain('alt="shot.png"');
    expect(html).toContain("mavi-att-thumb");
    expect(html).toContain("shot.png");
    expect(html).toContain("1.5 KiB");
    expect(html).toContain("components");
    expect(html).toContain("src/components");
    expect(html).toContain("Folder");
    expect(html).toContain("huge.png");
    expect(html).toContain('title="Exceeds 5 MiB inline limit"');
    expect(html).toContain('aria-label="Remove shot.png"');
    expect(html).toContain('aria-label="Remove components"');
  });

  it("renders clickable open button only in readonly mode for in-repo non-directory items", () => {
    const html = render(MaviAttachmentBar, {
      props: {
        readonly: true,
        root: "/repo",
        onOpenFile: vi.fn(),
        attachments: [
          makeInfo({ name: "spec.md", path: "/repo/docs/spec.md", kind: "file" }),
          makeInfo({ name: "secret.txt", path: "/outside/secret.txt", kind: "file" }),
          makeInfo({ name: "src", path: "/repo/src", kind: "directory", sizeBytes: null }),
          makeInfo({ name: "paste.png", path: null, kind: "image", mimeType: "image/png", sizeBytes: 512 }),
        ],
      },
    }).body;

    expect(html).toContain('aria-label="Open spec.md"');
    expect(html).toContain("docs/spec.md");
    expect(html).not.toContain('aria-label="Open secret.txt"');
    expect(html).not.toContain('aria-label="Open src"');
    expect(html).not.toContain('aria-label="Open paste.png"');
    expect(html).not.toContain("Remove spec.md");
    expect(attachmentBarSource).toContain("onOpenFile?.(rel)");
  });
});

describe("MaviComposer attachments", () => {
  const baseProps = {
    working: false,
    queue: [] as readonly string[],
    pendingApprovals: 0,
    onSend: vi.fn(async () => {}),
    onStop: vi.fn(async () => {}),
    onUnqueue: vi.fn(),
    onReviewApproval: vi.fn(),
  };

  it("renders Paperclip button, hidden file input, attachment bar, drop cue only when local-only, and queue badges", () => {
    const html = render(MaviComposer, {
      props: {
        ...baseProps,
        draft: "",
        dropActive: true,
        attachments: [makeDraft({ name: "notes.txt", sizeBytes: 120 })],
        queue: ["First queued", ""],
        queuedAttachments: [[makeDraft()], [makeDraft(), makeDraft({ id: "att-2", name: "b.png" })]],
      },
    }).body;

    expect(html).toContain('aria-label="Attach files"');
    expect(html).toContain('type="file"');
    expect(html).toContain("multiple");
    // Suppresses duplicate inline cue when parent MaviView overlay (dropActive) is active.
    expect(html).toContain("mavi-composer-drop");
    expect(html).not.toContain("Drop files to attach");
    expect(html).toContain("notes.txt");
    // Send button is enabled even when draft text is empty if attachments exist.
    expect(html).toMatch(/<button[^>]*data-variant="primary"[^>]*>[\s\S]*Send[\s\S]*<\/button>/);
    expect(html).not.toMatch(/<button[^>]*data-variant="primary"[^>]*disabled/);
    // Queue attachment count badges and fallback label for attachment-only queued message.
    expect(html).toContain("2 attachments");
    expect(html).toContain('title="1 attached"');
    expect(html).toContain('title="2 attached"');
  });

  it("offers to edit and move queued messages, and keeps words being edited when the queue goes out", () => {
    const button = (html: string, label: string) => new RegExp(`<button[^>]*aria-label="${label}"[^>]*>`).exec(html)?.[0];
    const props = { ...baseProps, working: true, onEditQueued: vi.fn(), onMoveQueued: vi.fn() };
    const html = render(MaviComposer, { props: { ...props, queue: ["one", "two"] } }).body;
    expect(button(html, "Edit queued message #1")).toBeDefined();
    expect(button(html, "Move queued message #1 up")).toContain("disabled");
    expect(button(html, "Move queued message #1 down")).not.toContain("disabled");
    expect(button(html, "Move queued message #2 up")).not.toContain("disabled");
    expect(button(html, "Move queued message #2 down")).toContain("disabled");
    // One message has nowhere to move.
    const single = render(MaviComposer, { props: { ...props, queue: ["one"] } }).body;
    expect(single).not.toContain("Move queued message");
    expect(composerSource).toContain("if (!open || items[open.index] === open.original) return;");
    expect(composerSource).toContain("text = text.trim() ? `${text}\\n\\n${words}` : words;");
    // Leaving the thread, or its agent ending, takes the composer away mid-edit.
    expect(composerSource).toMatch(/onDestroy\(\(\) => \{[^}]*onLeaveQueueEdit\?\.\(ownKey, words\);/);
    expect(paneSource).toContain("onLeaveQueueEdit={(key, words) => maviStore.addToDraft(key, words)}");
  });

  it("wires /attach, isTauri picker vs file input, window drag reset, Escape guard, paste, and clearing on send", () => {
    expect(composerSource).toContain('cmd.id === "attach"');
    expect(composerSource).toContain("isTauri() && onPickFiles");
    expect(composerSource).toContain("await onPickFiles()");
    expect(composerSource).toContain("fileInputEl?.click()");
    expect(composerSource).toContain('input.value = ""');
    expect(composerSource).toContain("let dragDepth = 0");
    expect(composerSource).toContain("<svelte:window ondragend={resetDrag} ondrop={resetDrag} onblur={resetDrag} />");
    expect(composerSource).toContain("{#if localDragOver && !dropActive}");
    expect(composerSource).toContain("event.key === \"Escape\" && working && !text && attachments.length === 0");
    expect(composerSource).toContain("terminalDropZones.currentInAppDrag()");
    expect(composerSource).toContain('types.includes("application/x-waylode-filepath")');
    expect(composerSource).toContain("terminalDropZones.endInAppDrag()");
    expect(composerSource).toContain("extractClipboardImageFiles(event.clipboardData)");
    expect(composerSource).toContain("await onSend(value, sentAttachments)");
    expect(composerSource).toContain("onAttachmentsChange?.(attachments.filter((a) => !sentIds.has(a.id)))");
    // Ensure the pre-existing 1-line deletion in .mavi-composer-wrap stays preserved.
    expect(composerSource).not.toContain("linear-gradient(to bottom, transparent, rgb(var(--c-bg)) 18px)");
  });
});

describe("MaviNewThread attachments", () => {
  it("renders Paperclip button, hidden file input, attachment bar, and suppresses duplicate drop cue under dropActive", () => {
    const html = render(MaviNewThread, {
      props: {
        onStarted: vi.fn(),
        dropActive: true,
        initialAttachments: [makeDraft({ name: "diagram.png", kind: "image", mimeType: "image/png" })],
      },
    }).body;

    expect(html).toContain('aria-label="Attach files"');
    expect(html).toContain('type="file"');
    expect(html).toContain("multiple");
    expect(html).toContain("mavi-hero-drop");
    expect(html).not.toContain("Drop files to attach");
    expect(html).toContain("diagram.png");
    expect(newThreadSource).toContain("(message.trim().length > 0 || attachments.length > 0)");
  });

  it("wires attachPaths/attachFiles exports, planPathAttachments, window drag reset, agy notice, and SSH note", () => {
    expect(newThreadSource).toContain("export async function attachPaths(");
    expect(newThreadSource).toContain("export async function attachFiles(");
    expect(newThreadSource).toContain("planPathAttachments(attachments, paths)");
    expect(newThreadSource).toContain("<svelte:window ondragend={resetDrag} ondrop={resetDrag} onblur={resetDrag} />");
    expect(newThreadSource).toContain("{#if localDragOver && !dropActive}");
    expect(newThreadSource).toContain('cmd.id === "attach"');
    expect(newThreadSource).toContain('types.includes("application/x-waylode-filepath")');
    expect(newThreadSource).toContain("terminalDropZones.endInAppDrag()");
    expect(newThreadSource).toContain("extractClipboardImageFiles(event.clipboardData)");
    expect(newThreadSource).toContain("formatAttachmentsForPlainPrompt(finalMessage, files, repoPath)");
    expect(newThreadSource).toContain("attachments: files.length > 0 ? files : undefined");
    expect(newThreadSource).toContain("Folders are not copied to the host, so the agent there can't read them.");
    expect(newThreadSource).toContain("Attached files are copied to a private temporary directory on the host");
    expect(newThreadSource).toContain("Clipboard images without a file path can't be sent directly to Antigravity; save the image to a file first.");
  });
});

describe("MaviComposer model menu", () => {
  const html = (props: {
    backend?: "claude" | "codex" | "acp" | "manvi";
    model?: string | null;
    availableModels?: readonly string[];
    onChangeMode?: (mode: MaviModeId, acknowledged: boolean) => Promise<void>;
    onChangeModel?: (model: string | null) => Promise<void>;
  }) =>
    render(MaviComposer, {
      props: {
        working: false,
        queue: [],
        pendingApprovals: 0,
        onSend: vi.fn(async () => {}),
        onStop: vi.fn(async () => {}),
        onUnqueue: vi.fn(),
        onReviewApproval: vi.fn(),
        ...props,
      },
    }).body;

  it("shows the thread's model, a typed one included, only where the agent can change it", () => {
    const onChangeModel = vi.fn(async () => {});
    expect(html({ model: "opus" })).not.toContain("mavi-composer-model");
    const typed = html({ model: "claude-opus-4-1@20250805", onChangeModel });
    expect(typed).toMatch(/<option value="claude-opus-4-1@20250805" selected/);
    expect(typed).toContain('<option value="opus"');
    expect(html({ model: null, onChangeModel })).toMatch(/<option value="" selected[^>]*>Default model/);
    // ACP-advertised models render when availableModels is passed; mode/model pickers hide when callbacks are omitted.
    const acpHtml = html({
      backend: "acp",
      model: "acp-fast",
      availableModels: ["acp-fast", "acp-deep"],
      onChangeModel,
    });
    expect(acpHtml).toContain('<option value="acp-deep"');
    expect(acpHtml).not.toContain("mavi-composer-mode-pill");
    // Live switches in MaviPane are capability-gated.
    expect(paneSource).toContain("onChangeMode={canLiveMode ? (next, ack) => maviStore.setMode(record.key, next, ack) : undefined}");
    expect(paneSource).toContain("onChangeModel={canLiveModel ? (next) => maviStore.setModel(record.key, next) : undefined}");
  });
});

describe("MaviComposer reasoning effort menu", () => {
  const html = (props: { effort?: "low" | "medium" | "high" | "xhigh" | "max" | null; onChangeEffort?: (effort: "low" | "medium" | "high" | "xhigh" | "max" | null) => Promise<void> }) =>
    render(MaviComposer, {
      props: {
        working: false,
        queue: [],
        pendingApprovals: 0,
        onSend: vi.fn(async () => {}),
        onStop: vi.fn(async () => {}),
        onUnqueue: vi.fn(),
        onReviewApproval: vi.fn(),
        ...props,
      },
    }).body;

  it("shows the reasoning effort picker only where the agent supports live effort switching", () => {
    const onChangeEffort = vi.fn(async () => {});
    expect(html({ effort: "high" })).not.toContain("mavi-composer-effort");
    const chosen = html({ effort: "high", onChangeEffort });
    expect(chosen).toContain('data-testid="mavi-composer-effort"');
    expect(chosen).toMatch(/<option value="high" selected/);
    expect(chosen).toContain('<option value="xhigh"');
    expect(html({ effort: null, onChangeEffort })).toMatch(/<option value="" selected[^>]*>Default effort/);
    // Only Claude Code threads wire live and resume effort selectors.
    expect(paneSource).toContain("onChangeEffort={record.backend ? undefined : (next) => maviStore.setEffort(record.key, next)}");
    expect(paneSource).toContain('data-testid="mavi-moved-effort"');
    expect(paneSource).toContain('data-testid="mavi-resume-effort"');
  });
});

describe("MaviNewThread reasoning effort", () => {
  it("names a chosen effort beside the model, and only for Claude Code", () => {
    const key = maviNewThreadDraftKey(null);
    const draft: MaviNewThreadDraft = {
      kind: "mavi-new-thread",
      message: "think",
      where: "local",
      host: "",
      dir: "~/",
      newWorktree: false,
      agent: "claude",
      effort: "high",
      attachments: [],
    };
    const pill = () => render(MaviNewThread, { props: { onStarted: vi.fn() } }).body;
    try {
      composerDraftStore.set(key, draft);
      expect(pill()).toContain("high effort");
      composerDraftStore.set(key, { ...draft, agent: "agy" });
      expect(pill()).not.toContain("high effort");
    } finally {
      composerDraftStore.delete(key);
    }
    // Unset by default.
    expect(pill()).not.toContain(" effort</span>");
    expect(newThreadSource).toContain('effort: agent === "claude" && effort ? effort : undefined,');
  });
});

describe("MaviNewThread Codex and ACP agents", () => {
  it("compiles cleanly and starts as Claude Code by default", () => {
    const { warnings } = compile(newThreadSource, { generate: "client", filename: "MaviNewThread.svelte" });
    expect(warnings).toEqual([]);
    const html = render(MaviNewThread, { props: { onStarted: vi.fn() } }).body;
    expect(html).toContain("Claude Code");
    expect(html).toContain('data-testid="mavi-start-mode-pill"');
  });

  it("offers Codex and the ACP launchers from Settings, and names the backend when starting", () => {
    expect(newThreadSource).toContain("switchAgent(kind, launcher);");
    expect(newThreadSource).toContain('{@render agentChoice("codex", null, "Codex")}');
    expect(newThreadSource).toContain("{#each acpLaunchers.profiles as profile (profile.id)}");
    expect(newThreadSource).toContain('{@render agentChoice("acp", profile.id, profile.label, profile.binary)}');
    expect(launchersSource).toContain("(await listCustomLaunchers()) ?? []");
    expect(launchersSource).toContain('all.filter((p) => p.mode === "acp")');
    expect(newThreadSource).toContain("backend: chosen.agent,");
    expect(newThreadSource).toContain("launcherId: selectedAcpLauncher?.id,");
    expect(newThreadSource).toContain("...(chosen.launcherId ? { launcherId: chosen.launcherId } : {}),");
  });

  /** Runs a piece of the form's script on `state`, and answers what became of it. */
  function runInForm(code: string, state: Record<string, unknown>): Record<string, unknown> {
    const js = ts.transpileModule(code, { compilerOptions: { target: ts.ScriptTarget.ES2022 } }).outputText;
    const names = Object.keys(state).join(", ");
    const helpers = {
      runsOverSsh,
      defaultModelOf: (kind: string) => `${kind} default`,
      applyReplacement: async () => {},
      untrack: (read: () => unknown) => read(),
      $effect: (run: () => void) => run(),
    };
    const body = `let { ${names} } = state; const { ${Object.keys(helpers).join(", ")} } = helpers;\n${js}\nreturn { ${names} };`;
    return new Function("state", "helpers", body)(state, helpers) as Record<string, unknown>;
  }
  /** The form's own text from `start` to the end of that block. */
  function block(start: string, end: string): string {
    const at = newThreadSource.indexOf(start);
    expect(at, start).toBeGreaterThan(-1);
    return newThreadSource.slice(at, newThreadSource.indexOf(end, at) + end.length);
  }

  it("asks for the Bypass confirmation again for an agent picked from the & menu, and keeps the host it can run on", () => {
    const pick = (from: Record<string, unknown>, opt: Record<string, unknown>) =>
      runInForm(
        `${block("async function selectAgentModel(", "\n  }\n")}void selectAgentModel(${JSON.stringify(opt)});`,
        { agent: "codex", launcherId: null, model: "", where: "local", acknowledged: true, mode: "bypass", agentChosen: false, ...from },
      );
    // The tick was given to Codex.
    expect(pick({}, { agent: "claude", model: "opus" })).toMatchObject({
      agent: "claude",
      model: "opus",
      acknowledged: false,
      agentChosen: true,
    });
    expect(pick({ agent: "claude" }, { agent: "acp", launcherId: "mine" })).toMatchObject({
      agent: "acp",
      launcherId: "mine",
      acknowledged: false,
    });
    expect(pick({ agent: "acp", launcherId: "other" }, { agent: "acp", launcherId: "mine" })).toMatchObject({
      launcherId: "mine",
      acknowledged: false,
    });
    // Another model of the agent it was given to.
    expect(pick({ agent: "claude" }, { agent: "claude", model: "opus" })).toMatchObject({
      model: "opus",
      acknowledged: true,
      agentChosen: true,
    });
    const onHost = { agent: "claude", where: "ssh", mode: "ask", acknowledged: false };
    expect(pick(onHost, { agent: "codex" })).toMatchObject({ agent: "codex", model: "codex default", where: "ssh" });
    expect(pick(onHost, { agent: "acp", launcherId: "mine" })).toMatchObject({ agent: "acp", where: "ssh" });
    expect(pick(onHost, { agent: "agy" })).toMatchObject({ agent: "agy", where: "local" });
  });

  it("resets the model and the Bypass confirmation when a changed default agent takes over the open form", () => {
    const effect = block("$effect(() => {\n    const pref = maviPrefs.defaultAgent;", "\n  });\n");
    const become = (pref: string, agentChosen = false) =>
      runInForm(effect, {
        maviPrefs: { defaultAgent: pref },
        initialAgent: undefined,
        agentChosen,
        agent: "claude",
        model: "opus",
        where: "local",
        acknowledged: true,
      });
    expect(become("agy")).toMatchObject({ agent: "agy", model: "agy default", acknowledged: false });
    // The same agent, or one the person picked in the form, keeps what it had.
    expect(become("claude")).toMatchObject({ agent: "claude", model: "opus", acknowledged: true });
    expect(become("agy", true)).toMatchObject({ agent: "claude", model: "opus", acknowledged: true });
  });

  it("brings a Manvi draft back as Manvi, and reads its model then", () => {
    expect(newThreadSource).toContain('agent === "codex" || agent === "acp" || agent === "manvi") newThreadProviders.set(');
    expect(newThreadSource).toContain('if (agent === "manvi") untrack(readManviStatus);');
  });

  it("starts nothing when Antigravity's model could not be saved as asked", () => {
    const from = newThreadSource.indexOf('if (chosen.agent === "agy") {');
    const branch = newThreadSource.slice(from, newThreadSource.indexOf("// Before anything is made", from));
    const save = branch.indexOf('await saveAgyModelDefault(chosen.model ?? "");');
    expect(save).toBeGreaterThan(-1);
    // Nothing between the save and the form's own handler takes the refusal,
    // and nothing is made before it.
    expect(branch).not.toMatch(/\btry\b|\bcatch\b/);
    expect(branch.indexOf("createWorktree(")).toBeGreaterThan(save);
    expect(branch.indexOf("terminalLaunchRequests.request(")).toBeGreaterThan(save);
    expect(newThreadSource).toMatch(/catch \(e\) \{\n\s+refusedByPressure[^\n]*\n\s+error = e instanceof Error/);
  });

  it("holds the others to what the host accepts: where it runs them, attachments via takesAttachments, and no Manvi mode for ACP", () => {
    expect((["claude", "codex", "acp", "manvi", "agy"] as const).filter(runsOverSsh)).toEqual(["claude", "codex", "acp"]);
    expect(newThreadSource).toContain("let supportsSsh = $derived(runsOverSsh(agent));");
    expect(newThreadSource).toContain('let supportsAttachments = $derived(agent === "agy" || takesAttachments(agent));');
    expect(newThreadSource).toContain('let hasModes = $derived(agent === "claude" || agent === "codex" || agent === "manvi");');
    expect(newThreadSource).toContain('if (!runsOverSsh(nextAgent)) where = "local";');
    // Chosen from the & menu, an agent stays on the host in the same cases.
    expect(newThreadSource).toContain('if (!runsOverSsh(opt.agent)) where = "local";');
    const fromMenu = newThreadSource.slice(newThreadSource.indexOf("async function selectAgentModel("), newThreadSource.indexOf("async function insertTrigger("));
    expect(fromMenu.match(/where = /g)).toHaveLength(1);
    expect(newThreadSource).toContain("disabled={!supportsSsh}");
    expect(newThreadSource).toContain("disabled={!supportsAttachments}");
    expect(newThreadSource).toContain("(supportsAttachments || attachments.length === 0) &&");
    expect(newThreadSource).toContain("(agent !== \"acp\" || !!selectedAcpLauncher) &&");
    expect(newThreadSource).toContain("{#if hasModes}");
    expect(newThreadSource).toContain('const startMode: MaviModeId = hasModes ? mode : "ask";');
    expect(newThreadSource).toContain('{#if mode === "bypass" && hasModes}');
    expect(newThreadSource).toContain('model: agent === "acp" ? undefined : model.trim() || undefined,');
  });
});

describe("MaviTimeline attachments", () => {
  const threadWithAttachments = (): ThreadState => ({
    ...emptyThread(),
    items: [
      {
        kind: "user",
        id: "u-1",
        turn: 1,
        text: "Please check these files.",
        at: 1700000000000,
        attachments: [
          makeInfo({ name: "readme.md", path: "/repo/docs/readme.md", sizeBytes: 512 }),
          makeInfo({ name: "preview.png", path: null, kind: "image", mimeType: "image/png", sizeBytes: 1024 }),
        ],
      },
    ],
  });

  it("renders user attachments in both bubbles and editorial message styles", () => {
    const bubblesHtml = render(MaviTimeline, {
      props: {
        thread: threadWithAttachments(),
        root: "/repo",
        working: false,
        messageStyle: "bubbles",
        onAnswer: vi.fn(async () => {}),
        onShowTurn: vi.fn(),
        onOpenFile: vi.fn(),
      },
    }).body;

    expect(bubblesHtml).toContain("mavi-user-row");
    expect(bubblesHtml).toContain("readme.md");
    expect(bubblesHtml).toContain("docs/readme.md");
    expect(bubblesHtml).toContain("preview.png");
    expect(bubblesHtml).toContain('aria-label="Open readme.md"');

    const editorialHtml = render(MaviTimeline, {
      props: {
        thread: threadWithAttachments(),
        root: "/repo",
        working: false,
        messageStyle: "editorial",
        onAnswer: vi.fn(async () => {}),
        onShowTurn: vi.fn(),
        onOpenFile: vi.fn(),
      },
    }).body;

    expect(editorialHtml).toContain("mavi-user-editorial");
    expect(editorialHtml).toContain("readme.md");
    expect(editorialHtml).toContain("preview.png");
    expect(timelineSource).toContain("<MaviAttachmentBar attachments={row.item.attachments} readonly {root} onOpenFile={onOpenAttachment ?? onOpenFile} />");
  });
});

describe("MaviPane drop-zone and attachment wiring", () => {
  it("renders one pane per layout entry, each owning its conversation's wiring", () => {
    expect(viewSource).toContain("{#each maviStore.panes as pane, index (pane.id)}");
    expect(viewSource).toContain("threadKey={pane.key}");
    expect(viewSource).not.toContain("terminalDropZones.register({");
  });

  it("registers a per-pane mavi-chat drop zone, disables edge splitting, and renders drop overlay", () => {
    expect(paneSource).toContain("terminalDropZones.register({");
    // One id per pane: the registry keys targets by id, so a shared id lets the last pane take every drop.
    expect(paneSource).toContain("id: `mavi-chat:${paneId}`");
    expect(paneSource).toContain('!paneEl.closest("[inert]")');
    expect(paneSource).toContain("paneEl.offsetParent !== null");
    expect(paneSource).toContain("canSplitEdges: () => false");
    expect(paneSource).toContain("newThreadRef?.attachPaths(paths)");
    expect(paneSource).toContain("attachPathsToThread(record.key, paths)");
    expect(paneSource).toContain("planPathAttachments(existing, paths)");
    expect(paneSource).toContain("<svelte:window ondragend={resetMainDrag} ondrop={resetMainDrag} onblur={resetMainDrag} />");
    expect(paneSource).toContain("onOpenAttachment={openAttachmentFile}");
    expect(paneSource).toContain("bind:this={composerRef}");
    expect(paneSource).toContain("Resume this thread to attach files");
    expect(paneSource).toContain('types.includes("application/x-waylode-filepath")');
    expect(paneSource).toContain("mavi-drop-overlay pointer-events-none");
    expect(paneSource).toContain("onSend={(text, attachments) => maviStore.send(record.key, text, attachments)}");
    expect(paneSource).toContain("queuedAttachments={maviStore.queuedAttachments[record.key] ?? []}");
    expect(paneSource).toContain("attachments={maviStore.draftAttachments[record.key] ?? []}");
  });
});
