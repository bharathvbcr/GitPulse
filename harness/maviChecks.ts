// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What only a live document can show about delegating from a Mavi thread:
 * where the keyboard is after `/delegate`, which buttons are there, which
 * agents can be chosen, and what is asked before other threads end too.
 * `mavi.html?check=1` runs these over its "delegations" scenario:
 *
 *   node scripts/browser-regressions.mjs --harness mavi
 */
import { mount, unmount } from "svelte";
import MaviAgentsTable from "../src/lib/components/mavi/MaviAgentsTable.svelte";
import MaviApproval from "../src/lib/components/mavi/MaviApproval.svelte";
import { createChecks } from "./checks.ts";
import { maviStore } from "../src/lib/mavi/store.svelte.ts";
import { repoStore } from "../src/lib/stores/repoStore.ts";
import { maviAgentRows } from "../src/lib/mavi/agentsRows.ts";
import { DONE_SESSION, MAIN_SESSION, ROOT } from "./maviFixture.ts";

interface Fixture {
  calls: { sends: string[]; delegates: Record<string, unknown>[]; starts: Record<string, unknown>[]; stops: string[]; order: ("stop" | "start")[]; delegationCalls: unknown[]; errors: string[] };
  /** What the simulated host does next; the page reads it on every call. */
  host: { refuseScope: boolean; listFails: boolean };
  report: string | null;
}

const OTHER_REPO = "/Users/me/code/ledger";
const MAIN_TITLE = "Back off retries when the gateway times out";
const DONE_TITLE = "Why is the nightly build slow?";
const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

async function until<T>(read: () => T | null | undefined | false, what: string): Promise<T> {
  const start = performance.now();
  for (;;) {
    const found = read();
    if (found) return found;
    if (performance.now() - start > 6000) throw new Error(`Timed out waiting for ${what}`);
    await sleep(20);
  }
}

const byId = (id: string) => document.querySelector<HTMLButtonElement>(`[data-testid="${id}"]`);
const byLabel = <E extends HTMLElement>(label: string) => document.querySelector<E>(`[aria-label="${label}"]`);
/** The control inside the label whose caption starts with `caption`. */
function field<E extends HTMLElement>(root: ParentNode, caption: string): E {
  const label = [...root.querySelectorAll("label")].find((l) => l.textContent?.trim().startsWith(caption));
  const control = label?.querySelector<E>("input, textarea, select");
  if (!control) throw new Error(`No field “${caption}”`);
  return control;
}
function button(root: ParentNode, name: string): HTMLButtonElement | undefined {
  return [...root.querySelectorAll("button")].find((b) => (b.getAttribute("aria-label") ?? b.textContent ?? "").trim() === name);
}
function type(el: HTMLInputElement | HTMLTextAreaElement, value: string) {
  el.focus();
  el.value = value;
  el.setSelectionRange(value.length, value.length);
  el.dispatchEvent(new Event("input", { bubbles: true }));
}
function choose(el: HTMLSelectElement, value: string) {
  el.value = value;
  el.dispatchEvent(new Event("change", { bubbles: true }));
}
/** A key pressed where the keyboard is, as a person's would be. */
function press(key: string) {
  (document.activeElement ?? document.body).dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }));
}
/** The agent radio whose card names `label`. */
const agent = (root: ParentNode, label: string) => field<HTMLInputElement>(root.querySelector("fieldset")!, label);

export async function runMaviChecks({ calls, host, report }: Fixture): Promise<void> {
  const { results, check, stopped } = createChecks();
  const composer = () => byLabel<HTMLTextAreaElement>("Message to the agent");
  const form = () => document.getElementById("mavi-delegate-form");
  const run = async (command: string) => {
    const box = await until(composer, "the composer");
    type(box, command);
    await until(() => document.querySelector('[role="listbox"]'), "the command menu");
    press("Enter");
  };
  /** The app's own confirmation, once it is on screen. */
  const asked = (title: string) => until(() => byLabel<HTMLElement>(title), `the question “${title}”`);
  /** Answers it with one of its buttons and waits for it to go. */
  const answer = async (title: string, name: string) => {
    button(await asked(title), name)!.click();
    await until(() => !byLabel(title), `“${title}” to close`);
  };
  /** Presses End on a thread's row of the Agents window, over the threads as they are now. */
  const endFromAgents = async (key: string, title: string, then: () => Promise<void>) => {
    const target = document.body.appendChild(document.createElement("div"));
    const rows = maviAgentRows(maviStore.records, (r) => maviStore.summaryOf(r), (r) => maviStore.status(r), { filter: "all", scope: null, sameRepo: (a, b) => a === b });
    const table = mount(MaviAgentsTable, { target, props: { rows, columnVisible: () => true } });
    try {
      button(await until(() => target.querySelector(`[data-thread="${key}"]`), `the row of “${title}”`), `End Manvi thread ${title}`)!.click();
      await then();
    } finally {
      await unmount(table);
      target.remove();
    }
  };
  const showThread = async (key: string) => {
    document.querySelector<HTMLButtonElement>(`[data-thread-key="${key}"]`)!.click();
    await until(() => maviStore.openKey === key && composer(), `the thread ${key}`);
  };
  const closed = (id: string) => until(() => !document.getElementById(id), `${id} to close`);

  try {
    // ---- Copy on a message ----------------------------------------------------
    {
      const copied: string[] = [];
      const clipboard = Object.getOwnPropertyDescriptor(navigator, "clipboard");
      Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText: async (text: string) => { copied.push(text); } } });
      try {
        const prompt = await until(() => byId("mavi-copy-message"), "a prompt's Copy button");
        const reply = await until(() => byId("mavi-copy-reply"), "a reply's Copy button");
        check("The conversation can be selected as a whole", () => getComputedStyle(document.querySelector(".mavi-lane")!).userSelect !== "none");
        prompt.click();
        reply.click();
        await until(() => copied.length === 2, "both copies");
        check("Copy takes a message's own text, and a reply's Markdown source", () => copied.every((text) => text.trim().length > 0), () => copied);
        await until(() => byLabel("Copied reply"), "the copied mark");
      } finally {
        if (clipboard) Object.defineProperty(navigator, "clipboard", clipboard);
        else delete (navigator as unknown as { clipboard?: unknown }).clipboard;
      }
    }

    // ---- /delegate from a draft ----------------------------------------------
    await run("Add a changelog entry /delegate");
    await until(form, "the delegate form");
    await sleep(100);
    check("/delegate puts the keyboard in the form", () => form()!.contains(document.activeElement));
    check("The draft is the start of the task", () => field<HTMLTextAreaElement>(form()!, "Task").value === "Add a changelog entry");
    press("Enter");
    await sleep(100);
    check("Enter there does not send the draft to this thread's agent", () => calls.sends.length === 0 && composer()!.value.trim() === "Add a changelog entry");

    // ---- the modes are the host's, per agent ----------------------------------
    const offered = () => Array.from(field<HTMLSelectElement>(form()!, "Permission mode").options, (o) => o.value);
    check("A custom agent can be chosen while the thread may edit", () => !agent(form()!, "Goose").disabled);
    agent(form()!, "Goose").click();
    await sleep(50);
    check("It is offered only the modes the host allows for it", () => offered().join() === ",edit");
    agent(form()!, "Codex").click();
    await sleep(50);
    check("Another agent is offered its own", () => offered().join() === ",inspect,ask,edit" && !byId("mavi-delegate-submit")!.disabled);
    const unpicked = () => field<HTMLSelectElement>(form()!, "Permission mode").options[0].textContent!.trim();
    check("For another agent the unchosen mode is named, not called this thread's", () => unpicked() === "Edit files");
    check("A mode in which Codex writes says so", () => form()!.textContent!.includes("without asking"));
    check("For another agent the form says whose settings it works with", () => form()!.textContent!.includes("including those in this branch"));

    // ---- "Delegate anyway" belongs to the request that was refused ------------
    host.refuseScope = true;
    byId("mavi-delegate-submit")!.click();
    await until(() => byId("mavi-delegate-anyway"), "the refusal");
    const paths = field<HTMLTextAreaElement>(form()!, "Files it may change");
    type(paths, "src/util/");
    await sleep(50);
    check("Editing the request after a refusal takes “Delegate anyway” away", () => !byId("mavi-delegate-anyway"));
    byId("mavi-delegate-submit")!.click();
    await until(() => byId("mavi-delegate-anyway"), "the second refusal");
    check("The edited request was asked about without force", () => calls.delegates.length === 2 && calls.delegates[1]!.force === false && String(calls.delegates[1]!.files) === "src/util/");
    byId("mavi-delegate-anyway")!.click();
    await closed("mavi-delegate-form");
    check("“Delegate anyway” sends exactly what was refused", () => JSON.stringify({ ...calls.delegates[2], force: false }) === JSON.stringify(calls.delegates[1]) && calls.delegates[2]!.force === true);
    host.refuseScope = false;

    // ---- the other two dialogs a command opens --------------------------------
    await run("/continue");
    const go = await until(() => document.getElementById("mavi-continue-form"), "the continue dialog");
    await sleep(100);
    check("/continue puts the keyboard in its dialog", () => !!go.closest('[role="dialog"]')?.contains(document.activeElement));
    check("The keyboard is on the agent it selected, not on the first one listed", () => document.activeElement === agent(go, "Codex") && agent(go, "Codex").checked, () => document.activeElement?.closest("label")?.textContent?.trim());
    check("It does not hand over while delegated threads run, and says why", () => byId("mavi-continue-submit")!.disabled && go.textContent!.includes("Threads this one delegated are still running"));
    check("It names the result this thread's agent has not been given", () => !!byId("mavi-continue-undelivered")?.textContent?.includes("List every transport timeout code undici raises"));
    agent(go, "Goose").click();
    press("Escape");
    await closed("mavi-continue-form");
    await run("/continue");
    const again = await until(() => document.getElementById("mavi-continue-form"), "the continue dialog again");
    await sleep(100);
    check("Opened again, it starts over from the agent it selects, with the keyboard there", () => document.activeElement === agent(again, "Codex") && agent(again, "Codex").checked, () => document.activeElement?.closest("label")?.textContent?.trim());
    press("Escape");
    await closed("mavi-continue-form");
    await run("/end");
    await until(() => byId("mavi-end-confirm"), "the end dialog");
    await sleep(100);
    check("/end puts the keyboard in its dialog", () => !!byId("mavi-end-confirm")!.closest('[role="dialog"]')?.contains(document.activeElement));
    press("Escape");
    await until(() => !byId("mavi-end-confirm"), "the end dialog to close");

    // ---- a review ---------------------------------------------------------------
    document.querySelector<HTMLButtonElement>(".mavi-delegates-head")!.click();
    const row = await until(() => document.querySelector('[data-delegation="d-codes"]'), "the finished thread's row");
    row.querySelector<HTMLButtonElement>(".mavi-delegate-main")!.click();
    (await until(() => button(row, "Ask another agent to review"), "the review button")).click();
    await until(form, "the review form");
    // The host has answered once the form can be sent; until then nothing is ruled out.
    await until(() => !byId("mavi-delegate-submit")!.disabled, "the host's answer about this review");
    check("A custom agent cannot be picked to review, and the form says why", () => agent(form()!, "Goose").disabled && agent(form()!, "Goose").closest("label")!.textContent!.includes("A custom ACP agent cannot review: Waylode cannot keep it from changing files."));
    press("Escape");
    await closed("mavi-delegate-form");

    // ---- removing a thread that delegated work ------------------------------------
    const REMOVE = "Remove this thread";
    const removeFromRail = (title: string) => byLabel<HTMLButtonElement>(`Remove ${title} from the list`)!.click();
    removeFromRail(MAIN_TITLE);
    const removal = await asked(REMOVE);
    check("Remove says how many delegated threads end too", () => removal.textContent!.includes("3 threads it delegated are still running and end too"), () => removal.textContent);
    await answer(REMOVE, "Cancel");

    // ---- a list that cannot be read ---------------------------------------------
    host.listFails = true;
    await maviStore.refreshDelegations();
    const unread = await until(() => byId("mavi-delegates-unread"), "the failure in the panel");
    check("A list that cannot be read says so, with the host's reason", () => unread.textContent!.includes("The host did not answer."));
    await run("/end");
    await until(() => byId("mavi-end-confirm"), "the end dialog");
    check("Ending the thread then says that what it delegated is not known", () => !!byId("mavi-end-confirm")!.closest('[role="dialog"]')?.textContent?.includes("has not been read. Any still running end too"));
    press("Escape");
    await until(() => !byId("mavi-end-confirm"), "the end dialog to close");
    await run("/continue");
    const unsure = await until(() => document.getElementById("mavi-continue-form"), "the continue dialog");
    check("So does the Continue dialog", () => unsure.textContent!.includes("has not been read. Any still running end too"));
    press("Escape");
    await closed("mavi-continue-form");
    // Nothing is known to be delegated by this one, so only the unread list says to ask.
    removeFromRail(DONE_TITLE);
    const unsureRemoval = await asked(REMOVE);
    check("So does Remove, for a thread not known to have delegated anything", () => unsureRemoval.textContent!.includes("has not been read. Any still running end too"));
    await answer(REMOVE, "Cancel");
    const END = "End this thread's agent";
    await endFromAgents("k-done", DONE_TITLE, async () => {
      const question = await asked(END);
      check("End in the Agents window asks first, and says so too", () => question.textContent!.includes("has not been read. Any still running end too") && calls.stops.length === 0);
      await answer(END, "Cancel");
    });
    await sleep(50);
    check("Cancel ends and removes nothing", () => calls.stops.length === 0 && calls.delegationCalls.length === 0 && ["k-main", "k-done"].every((key) => !!maviStore.record(key)));
    host.listFails = false;
    button(unread, "Try again")!.click();
    await until(() => !byId("mavi-delegates-unread"), "the list to be read again");
    check("“Try again” reads it again", () => maviStore.delegationsState === "ready");

    // ---- another agent takes a thread over ------------------------------------------
    await showThread("k-done");
    await run("/continue");
    const over = await until(() => document.getElementById("mavi-continue-form"), "the continue dialog");
    choose(field<HTMLSelectElement>(over, "Permission mode"), "bypass");
    await sleep(50);
    check("Handing over without permission checks needs its own yes", () => byId("mavi-continue-submit")!.disabled && over.textContent!.includes("without asking"));
    choose(field<HTMLSelectElement>(over, "Permission mode"), "ask");
    await sleep(50);
    const sendsBefore = calls.sends.length;
    byId("mavi-continue-submit")!.click();
    await until(() => calls.starts.length > 0, "the other agent to start");
    check("Continue ends this agent, then starts the selected one in the same worktree", () => calls.stops.join() === DONE_SESSION && calls.order.join() === "stop,start" && calls.starts[0]!.backend === "codex" && calls.starts[0]!.repoPath === ROOT && calls.starts[0]!.mode === "ask", () => JSON.stringify([calls.order, calls.stops, calls.starts]));
    await closed("mavi-continue-form");
    const nextKey = String(calls.starts[0]!.threadKey);
    await until(() => maviStore.openKey === nextKey, "the new thread to be shown");
    check("The recap waits beside its composer and is not sent", () => maviStore.sharedContext[nextKey]?.some((c) => c.fromKey === "k-done") && calls.sends.length === sendsBefore);
    await endFromAgents(nextKey, DONE_TITLE, async () => {
      await until(() => calls.stops.length === 2, "the agent to end");
      check("With the list read, a thread that delegated nothing ends without a question", () => !byLabel(END) && !calls.stops.includes(MAIN_SESSION));
    });

    // ---- the new-thread form keeps each repository's agent and model together ----
    const first = () => byLabel<HTMLTextAreaElement>("First message");
    const menu = () => byLabel<HTMLElement>("Agent and model");
    const pickAgent = async (name: string, model: string) => {
      byId("mavi-start-agent-pill")!.click();
      const pop = await until(menu, "the agent menu");
      (await until(() => [...pop.querySelectorAll("button")].find((b) => b.textContent?.includes(name)), name)).click();
      const box = await until(() => menu()?.querySelector<HTMLInputElement>("input:not([type=checkbox])"), "the model field");
      type(box, model);
      press("Escape");
      await until(() => !menu(), "the agent menu to close");
    };
    const start = async () => {
      const before = calls.starts.length;
      const send = await until(() => button(document, "Start"), "the start button");
      send.click();
      await until(() => calls.starts.length > before, "the thread to start");
      return calls.starts.at(-1)!;
    };
    await until(() => button(document, "New"), "the New button").then((b) => b.click());
    type(await until(first, "the new-thread form"), "Work in payments");
    await pickAgent("Claude", "opus");
    await repoStore.openRepo(OTHER_REPO);
    await until(() => first()?.value === "", "the other repository's form");
    type(first()!, "Work in the ledger");
    await pickAgent("Codex", "codex-model");
    await repoStore.openRepo(ROOT);
    await until(() => first()?.value === "Work in payments", "the first repository's draft");
    await repoStore.openRepo(OTHER_REPO);
    await until(() => first()?.value === "Work in the ledger", "the other repository's draft");
    await sleep(50);
    const started = await start();
    check("Switching repositories never starts Codex with the other one's model", () => started.backend === "codex" && started.model === "codex-model");

    // ---- MaviApproval ARIA structure and live-region announcements ------------
    {
      const target = document.body.appendChild(document.createElement("div"));
      const approval = mount(MaviApproval, {
        target,
        props: {
          tool: {
            kind: "tool",
            id: "t-a11y",
            turn: 1,
            name: "Bash",
            input: { command: "npm test" },
            partialInput: "",
            status: "running",
            result: "",
            patch: null,
            parentId: null,
            approval: { requestId: "req-a11y", ask: 1, state: "open", reason: null },
            background: false,
            startedAt: null,
          },
          root: ROOT,
          onAnswer: async () => {},
        },
      });
      try {
        await sleep(30);
        const region = target.querySelector<HTMLElement>("section.mavi-approval");
        const headingId = region?.getAttribute("aria-labelledby");
        const heading = headingId ? document.getElementById(headingId) : null;
        const allowBtn = target.querySelector<HTMLButtonElement>('button[aria-label="Allow Bash"]');
        const denyBtn = target.querySelector<HTMLButtonElement>('button[aria-label="Deny Bash"]');
        const keycapsHidden = [...target.querySelectorAll(".gp-keycap")].every((el) => el.getAttribute("aria-hidden") === "true");
        check("MaviApproval links its region to an h3 heading with tool-scoped Allow/Deny labels and hidden keycaps", () =>
          Boolean(region && heading?.tagName === "H3" && allowBtn?.type === "button" && denyBtn?.type === "button" && keycapsHidden));
        denyBtn?.click();
        await sleep(30);
        const confirmDenyBtn = target.querySelector<HTMLButtonElement>('button[aria-label="Confirm deny Bash"]');
        check("MaviApproval deny confirmation exposes a tool-scoped button label", () => confirmDenyBtn?.type === "button");
      } finally {
        await unmount(approval);
        target.remove();
      }
      const wideTarget = document.body.appendChild(document.createElement("div"));
      const wide = mount(MaviApproval, {
        target: wideTarget,
        props: {
          tool: {
            kind: "tool",
            id: "t-wide",
            turn: 1,
            name: "Bash",
            input: { command: "npm test", dangerouslyDisableSandbox: true, extra: `${"x".repeat(3000)}TAIL` },
            partialInput: "",
            status: "running",
            result: "",
            patch: null,
            parentId: null,
            approval: { requestId: "req-wide", ask: 1, state: "open", reason: null },
            background: false,
            startedAt: null,
          },
          root: ROOT,
          onAnswer: async () => {},
        },
      });
      try {
        await sleep(30);
        const text = () => wideTarget.textContent ?? "";
        check("MaviApproval says in words that a request widens access", () =>
          wideTarget.querySelector("[data-widens]")?.getAttribute("role") === "note" && text().includes("asks for more access"));
        const whole = wideTarget.querySelector<HTMLButtonElement>("[data-whole-request]");
        check("MaviApproval cuts a long field until the whole request is asked for", () =>
          Boolean(whole) && whole!.getAttribute("aria-expanded") === "false" && !text().includes("TAIL"));
        whole?.click();
        await sleep(30);
        check("MaviApproval shows the whole request on request", () =>
          whole?.getAttribute("aria-expanded") === "true" && text().includes("TAIL"));
      } finally {
        await unmount(wide);
        wideTarget.remove();
      }
      const politeRegion = document.querySelector('[data-testid="sr-announcer-polite"]');
      check("Manvi screen reader polite live region is mounted", () => politeRegion?.getAttribute("aria-live") === "polite");
    }

    check(`No browser runtime errors${calls.errors.length ? ` (${calls.errors.join(" | ")})` : ""}`, () => calls.errors.length === 0);
  } catch (error) {
    stopped(error);
  } finally {
    document.documentElement.setAttribute(
      "data-gp-result",
      encodeURIComponent(JSON.stringify({ results, errors: calls.errors, diagnostics: "[]" })),
    );
    if (report) await fetch(report, { method: "POST", body: document.documentElement.outerHTML });
  }
}
