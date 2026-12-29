// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Mavi's new-thread form and the draft it holds. Disposable fixture: the host
 * is simulated. What is real is the form, the draft store and both app stores.
 */
import { mockIPC } from "@tauri-apps/api/mocks";
import { unmount, type mount as Mount } from "svelte";
import MaviNewThread from "../src/lib/components/mavi/MaviNewThread.svelte";
import { maviStore } from "../src/lib/mavi/store.svelte";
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
  let savedHosts: { id: string; label: string; alias: string; container: boolean }[] = [];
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
      case "cmd_mavi_ssh_probe": return { kind: "ok", message: "Ready.", root: "/home/me/app", millis: 1 };
      case "cmd_runner_list": return savedHosts;
      case "cmd_runner_add": return { id: `r-${args.alias}`, label: String(args.alias), alias: args.alias, container: false };
      case "cmd_runner_probe": throw new Error("the host refused the sign-in");
      case "cmd_runner_approval_list": return {
        approvals: savedHosts.map((r) => ({ id: `a-${r.id}`, runner_id: r.id, use_mac_signin: true })),
        ended: [], refused: 0, truncated: false, mac_signin_token_saved: true,
        signin_accounts: [{ name: "work", saved: true }],
      };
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

  // Whoever filled the form hears that its text went out, although the form that was
  // handed the callback is gone: the pane reopens one without it after a view switch.
  const heard: string[] = [];
  const onSent = (message: string) => heard.push(message);
  // By now a thread works in this repository, so a start may make a worktree first.
  const sendIt = async () => {
    finishWorktree = null;
    starts.length = 0;
    stage.querySelector("form")!.requestSubmit();
    for (let i = 0; i < 50 && starts.length === 0; i++) {
      await settle();
      if (finishWorktree) { (finishWorktree as () => void)(); finishWorktree = null; }
    }
    check("the thread is started", () => starts.length === 1, () => JSON.stringify(starts));
  };
  composerDraftStore.clear();
  await repoStore.openRepo(A);
  // What MaviView and MaviPane do with a request: take it, hand its callback to the form.
  const fill = (text: string, told: (message: string) => void) => {
    maviStore.requestCompose(text, { onSent: told });
    const request = maviStore.composeRequest!;
    maviStore.takeCompose(request.id);
    return open({ prefill: request.message, onSent: request.onSent });
  };
  const reopen = () => open({ onSent: maviStore.tellOwed });
  await unmount(await fill("the batch", onSent));
  form = await reopen();
  check("the form reopened after a view switch holds the draft", () => box().value === "the batch", () => box().value);
  await sendIt();
  for (let i = 0; i < 50 && heard.length === 0; i++) await settle();
  check("sending it then tells whoever filled it", () => heard.join("|") === "the batch", () => JSON.stringify(heard));
  await unmount(form);
  const toldOnce = async (what: string) => {
    await type("the batch");
    await sendIt();
    for (let i = 0; i < 10; i++) await settle();
    check(what, () => heard.length === 1, () => JSON.stringify(heard));
    await unmount(form);
  };
  form = await reopen();
  await toldOnce("and only once");

  // Text edited after it was placed is not that text any more.
  const edited: string[] = [];
  composerDraftStore.clear();
  await unmount(await fill("edited batch", (m) => edited.push(m)));
  form = await reopen();
  await type("edited, batch");
  await sendIt();
  for (let i = 0; i < 10; i++) await settle();
  check("a text changed before sending tells nobody", () => edited.length === 0, () => JSON.stringify(edited));
  await unmount(form);

  // Two callers in one draft, sent after a view switch.
  const one: string[] = [];
  const two: string[] = [];
  composerDraftStore.clear();
  await unmount(await fill("first batch", (m) => one.push(m)));
  await unmount(await fill("second batch", (m) => two.push(m)));
  form = await reopen();
  await sendIt();
  for (let i = 0; i < 50 && two.length === 0; i++) await settle();
  check("both callers of one draft are told, once each", () => one.length === 1 && two.length === 1, () => `${one.length} ${two.length}`);
  await unmount(form);

  // A draft of another repository that does not hold the text.
  const alpha: string[] = [];
  composerDraftStore.clear();
  await unmount(await fill("alpha batch", (m) => alpha.push(m)));
  await repoStore.openRepo(B);
  await settle();
  form = await reopen();
  await type("work on beta");
  await sendIt();
  for (let i = 0; i < 10; i++) await settle();
  check("another repository's draft tells nobody of this one", () => alpha.length === 0, () => JSON.stringify(alpha));
  await unmount(form);
  await repoStore.openRepo(A);
  await settle();
  form = await reopen();
  await sendIt();
  for (let i = 0; i < 50 && alpha.length === 0; i++) await settle();
  check("and the first repository's draft still does", () => alpha.length === 1, () => JSON.stringify(alpha));
  await unmount(form);

  // A saved host's sign-in account does not follow the form to another host.
  savedHosts = [{ id: "r-gpu", label: "GPU", alias: "gpu", container: false }];
  composerDraftStore.clear();
  composerDraftStore.set(keyA, draft({ message: "profile it", where: "ssh", host: "gpu", dir: "~/app" }));
  form = await open();
  const part = <T extends HTMLElement>(id: string) => stage.querySelector<T>(`[data-testid="${id}"]`);
  for (let i = 0; i < 50 && !part("mavi-ssh-signin-account"); i++) await settle();
  const change = async (field: HTMLInputElement | HTMLSelectElement, value: string) => {
    field.value = value;
    field.dispatchEvent(new Event(field instanceof HTMLSelectElement ? "change" : "input", { bubbles: true }));
    await settle();
  };
  const hostBox = () => stage.querySelector<HTMLInputElement>('input[list="mavi-ssh-hosts"]')!;
  const checked = async () => {
    [...stage.querySelectorAll("button")].find((b) => b.textContent?.includes("Check connection"))!.click();
    await settle();
  };
  const account = () => part<HTMLSelectElement>("mavi-ssh-signin-account");
  check("a saved host offers its account", () => account() !== null);
  await change(account()!, "work");
  await change(hostBox(), "devbox");
  check("a host that is not saved offers no account", () => !account());
  await checked();
  await submit();
  check("and a start there names neither the runner nor its account", () =>
    starts[0]?.host === "devbox" && !("signinAccount" in starts[0]) && !("runnerId" in starts[0]), () => JSON.stringify(starts));
  await unmount(form);
  composerDraftStore.clear();
  composerDraftStore.set(keyA, draft({ message: "profile it", where: "ssh", host: "gpu", dir: "~/app" }));
  form = await open();
  for (let i = 0; i < 50 && !account(); i++) await settle();
  await change(account()!, "work");
  await change(hostBox(), "devbox");
  await change(hostBox(), "gpu");
  check("back on the saved host the account is picked again", () => account()?.value === "", () => account()?.value);
  await change(account()!, "work");
  await checked();
  await submit();
  check("an account that is on screen is sent", () => starts[0]?.signinAccount === "work" && starts[0]?.runnerId === "r-gpu", () => JSON.stringify(starts));
  await unmount(form);

  composerDraftStore.clear();
  composerDraftStore.set(keyA, draft({ message: "profile it", where: "ssh", host: "gpu", dir: "~/app" }));
  form = await open();
  for (let i = 0; i < 50 && !account(); i++) await settle();
  check("a saved host is not offered to be saved", () => !part("mavi-ssh-save-host"));
  await change(hostBox(), "devbox");
  // Nor is saving it asked for before the person wants it.
  check("saving a host is one button until it is asked for", () =>
    Boolean(part("mavi-ssh-save-host")) && !part("mavi-ssh-hostkey-recovery"));
  part("mavi-ssh-save-host")!.click();
  await settle();
  check("and then takes the host's key", () => Boolean(part("mavi-ssh-hostkey-recovery")));
  await change(hostBox(), "other");
  check("another host is asked about again", () => !part("mavi-ssh-hostkey-recovery"));
  part("mavi-ssh-save-host")!.click();
  await settle();
  [...part("mavi-ssh-hostkey-recovery")!.querySelectorAll("button")].find((b) => b.textContent?.includes("Save host"))!.click();
  for (let i = 0; i < 50 && !stage.textContent!.includes("the host refused the sign-in"); i++) await settle();
  check("a host saved before its check failed is not offered to be saved again", () =>
    stage.textContent!.includes("the host refused the sign-in") && !part("mavi-ssh-hostkey-recovery") && !part("mavi-ssh-save-host"));
  await unmount(form);

  composerDraftStore.clear();
}
