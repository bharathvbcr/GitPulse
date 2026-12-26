// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Mavi's new-thread form and the draft it holds. Disposable fixture: the host
 * is simulated. What is real is the form, the draft store and both app stores.
 */
import { mockIPC } from "@tauri-apps/api/mocks";
import { unmount, type mount as Mount } from "svelte";
import MaviNewThread from "../src/lib/components/mavi/MaviNewThread.svelte";
import { composerDraftStore, maviNewThreadDraftKey, type MaviNewThreadDraft } from "../src/lib/stores/composerDraftStore";
import { repoStore } from "../src/lib/stores/repoStore";
import { MAIN_SESSION, summary } from "./maviFixture";

const A = "/fixture/alpha";
const B = "/fixture/beta";

const file = (name: string) => ({
  id: name, name, path: `/fixture/${name}`, relativePath: null, mimeType: "text/plain", sizeBytes: 1, kind: "file" as const,
});
const draft = (patch: Partial<MaviNewThreadDraft>): MaviNewThreadDraft => ({
  kind: "mavi-new-thread", message: "", where: "local", host: "", dir: "~/", newWorktree: false,
  agent: "claude", model: "opus", mode: "ask", attachments: [], ...patch,
});

export async function maviFormChecks(page: {
  mount: typeof Mount;
  tick: () => Promise<void>;
  check: (name: string, assertion: () => unknown, detail?: () => unknown) => void;
  settle: () => Promise<void>;
}): Promise<void> {
  const { mount, check, settle } = page;
  const starts: Record<string, unknown>[] = [];
  const sends: unknown[] = [];
  let finishWorktree: (() => void) | null = null;
  mockIPC((cmd, payload) => {
    const args = (payload ?? {}) as Record<string, unknown>;
    switch (cmd) {
      case "cmd_resolve_repo": return { path: args.repoPath, name: String(args.repoPath).split("/").at(-1), is_bare: false, common_dir: `${args.repoPath}/.git` };
      case "cmd_add_worktree":
        return new Promise((resolve) => { finishWorktree = () => resolve({ path: args.targetPath, notices: [] }); });
      case "cmd_mavi_start":
        starts.push(args.request as Record<string, unknown>);
        return summary(MAIN_SESSION, "idle");
      case "cmd_mavi_send": sends.push(args); return 1;
      case "cmd_mavi_ssh_hosts": case "cmd_list_branches": case "cmd_get_status": case "cmd_mavi_list": return [];
      case "cmd_list_tags": return { tags: [], truncated: false };
      case "cmd_stash_list": return { entries: [], truncated: false };
      case "cmd_get_commit_graph": return { nodes: [], edges: [], total_commits: 0, truncated: false };
      default: return null;
    }
  }, { shouldMockEvents: true });

  const stage = document.getElementById("stage-mavi")!;
  const box = () => stage.querySelector<HTMLTextAreaElement>('textarea[aria-label="First message"]')!;
  const keyA = maviNewThreadDraftKey(A);
  const keyB = maviNewThreadDraftKey(B);
  const open = async (props: Record<string, unknown> = {}) => {
    const form = mount(MaviNewThread, { target: stage, props: { onStarted: () => {}, ...props } });
    await settle();
    return form;
  };
  composerDraftStore.clear();
  await repoStore.openRepo(A);
  await settle();

  // Text from elsewhere in the app goes below an unsent draft.
  composerDraftStore.set(keyA, draft({ message: "half written", attachments: [file("kept.txt")] }));
  let form = await open({ prefill: "from a review" });
  check("text from elsewhere joins an unsent draft below it", () => box().value === "half written\n\nfrom a review", () => JSON.stringify(box().value));
  check("and the draft's attachment stays", () => stage.textContent!.includes("kept.txt"));
  await unmount(form);
  form = await open({ prefill: "from a review" });
  check("the same text offered again is not written twice", () => box().value === "half written\n\nfrom a review", () => JSON.stringify(box().value));
  await unmount(form);

  // A repository switched to while the worktree is being made changes nothing about the start.
  composerDraftStore.clear();
  composerDraftStore.set(keyA, draft({ message: "work on alpha", newWorktree: true, mode: "inspect", model: "opus", attachments: [file("alpha.txt")] }));
  composerDraftStore.set(keyB, draft({ message: "work on beta", mode: "edit", model: "haiku", attachments: [file("beta.txt")] }));
  form = await open();
  stage.querySelector("form")!.requestSubmit();
  await settle();
  check("the start is waiting for its worktree", () => finishWorktree !== null);
  await repoStore.openRepo(B);
  await settle();
  check("the form shows the other repository's draft meanwhile", () => box().value === "work on beta", () => box().value);
  finishWorktree!();
  for (let i = 0; i < 50 && starts.length === 0; i++) await settle();
  await settle();
  const sent = () => starts[0] ?? {};
  check("the thread starts with the permission mode it was asked for", () => sent().mode === "inspect", () => sent().mode);
  for (let i = 0; i < 50 && sends.length === 0; i++) await settle();
  const said = () => JSON.stringify(sends);
  check("and with its own model, message and attachment", () =>
    sent().model === "opus" && said().includes("work on alpha") && said().includes("alpha.txt") && !said().includes("beta"), () => `${sent().model} ${said()}`);
  check("the other repository's draft is kept", () => composerDraftStore.get<MaviNewThreadDraft>(keyB)?.message === "work on beta");
  check("and the started draft is gone", () => !composerDraftStore.has(keyA));
  await unmount(form);

  const type = async (value: string) => {
    box().value = value;
    box().dispatchEvent(new Event("input", { bubbles: true }));
    await settle();
  };
  // A tick for Bypass counts only for the repository and the draft it was given in.
  const tick_ = () => stage.querySelector<HTMLInputElement>('input[type="checkbox"]:checked');
  const bypassBox = () => [...stage.querySelectorAll("label")]
    .find((label) => label.textContent?.includes("I understand"))?.querySelector<HTMLInputElement>('input[type="checkbox"]')
    ?? stage.querySelector<HTMLInputElement>('[role="alert"] input[type="checkbox"]');
  const submit = async () => {
    starts.length = 0;
    stage.querySelector("form")!.requestSubmit();
    for (let i = 0; i < 10 && starts.length === 0; i++) await settle();
  };
  const inBypass = async () => {
    composerDraftStore.clear();
    await repoStore.openRepo(A);
    composerDraftStore.set(keyA, draft({ message: "work on alpha", mode: "bypass" }));
  };
  const tickIt = async () => {
    bypassBox()!.click();
    await settle();
    check("Bypass is confirmed in the repository it is asked in", () => Boolean(tick_()));
  };

  await inBypass();
  form = await open();
  await tickIt();
  await repoStore.openRepo(B);
  await settle();
  await type("work on beta");
  await submit();
  check("a repository with no draft does not take over Bypass or its confirmation", () => starts[0]?.mode === "ask" && !starts[0]?.acknowledged, () => JSON.stringify(starts));
  await unmount(form);

  await inBypass();
  composerDraftStore.set(keyB, draft({ message: "work on beta", mode: "bypass" }));
  form = await open();
  await tickIt();
  await repoStore.openRepo(B);
  await settle();
  check("a saved Bypass draft asks to be confirmed again", () => bypassBox()?.checked === false, () => String(bypassBox()?.checked));
  await submit();
  check("and starts nothing until it is", () => starts.length === 0, () => JSON.stringify(starts));
  await repoStore.openRepo(A);
  await settle();
  check("the confirmation is asked again on returning to the first repository", () => box().value === "work on alpha" && bypassBox()?.checked === false);
  await submit();
  check("where it starts nothing either", () => starts.length === 0, () => JSON.stringify(starts));
  await unmount(form);
  // What is written while a start is running is not thrown away with what was sent.
  composerDraftStore.clear();
  await repoStore.openRepo(A);
  composerDraftStore.set(keyA, draft({ message: "first part", newWorktree: true, attachments: [file("alpha.txt")] }));
  finishWorktree = null;
  starts.length = 0;
  form = await open();
  stage.querySelector("form")!.requestSubmit();
  await settle();
  await type("first part\n\nwritten meanwhile");
  finishWorktree!();
  for (let i = 0; i < 50 && starts.length === 0; i++) await settle();
  await settle();
  const left = () => composerDraftStore.get<MaviNewThreadDraft>(keyA);
  check("what was written during the start stays, without what was sent", () =>
    left()?.message === "written meanwhile" && left()?.attachments.length === 0, () => JSON.stringify(left()));
  await unmount(form);

  composerDraftStore.clear();
}
