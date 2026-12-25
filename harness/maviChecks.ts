// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What only a live document can show about delegating from a Mavi thread:
 * where the keyboard is after `/delegate`, which buttons are there, and which
 * agents can be chosen. `mavi.html?check=1` runs these over its "delegations"
 * scenario. The page is not in BROWSER_HARNESSES, so run it with
 *
 *   node harness/runPage.mjs chrome /harness/mavi.html
 */
import { createChecks } from "./checks.ts";
import { maviStore } from "../src/lib/mavi/store.svelte.ts";
import { repoStore } from "../src/lib/stores/repoStore.ts";
import { ROOT } from "./maviFixture.ts";

interface Fixture {
  calls: { sends: string[]; delegates: Record<string, unknown>[]; starts: Record<string, unknown>[]; errors: string[] };
  /** What the simulated host does next; the page reads it on every call. */
  host: { refuseScope: boolean; listFails: boolean };
  report: string | null;
}

const OTHER_REPO = "/Users/me/code/ledger";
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
  const closed = (id: string) => until(() => !document.getElementById(id), `${id} to close`);

  try {
    // ---- /delegate from a draft ----------------------------------------------
    await run("Add a changelog entry /delegate");
    await until(form, "the delegate form");
    await sleep(100);
    check("/delegate puts the keyboard in the form", () => form()!.contains(document.activeElement));
    check("The draft is the start of the task", () => field<HTMLTextAreaElement>(form()!, "Task").value === "Add a changelog entry");
    press("Enter");
    await sleep(100);
    check("Enter there does not send the draft to this thread's agent", () => calls.sends.length === 0 && composer()!.value.trim() === "Add a changelog entry");

    // ---- agents the host refuses for the mode ---------------------------------
    check("A custom agent can be chosen while the thread may edit", () => !agent(form()!, "Goose").disabled);
    agent(form()!, "Goose").click();
    choose(field<HTMLSelectElement>(form()!, "Permission mode"), "ask");
    await sleep(50);
    check("In Ask first it cannot, and the reason is beside it", () => agent(form()!, "Goose").disabled && agent(form()!, "Goose").closest("label")!.textContent!.includes("can't hold it to Ask first"));
    check("Having picked it first does not get it sent", () => agent(form()!, "Goose").checked && byId("mavi-delegate-submit")!.disabled);
    choose(field<HTMLSelectElement>(form()!, "Permission mode"), "");
    agent(form()!, "Codex").click();
    await sleep(50);
    check("Back in the thread's own mode it is offered again", () => !agent(form()!, "Goose").disabled && !byId("mavi-delegate-submit")!.disabled);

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
    check("It names the result this thread's agent has not been given", () => !!byId("mavi-continue-undelivered")?.textContent?.includes("List every transport timeout code undici raises"));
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
    check("A custom agent cannot be picked to review, and the form says why", () => agent(form()!, "Goose").disabled && agent(form()!, "Goose").closest("label")!.textContent!.includes("Can't review"));
    press("Escape");
    await closed("mavi-delegate-form");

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
    host.listFails = false;
    button(unread, "Try again")!.click();
    await until(() => !byId("mavi-delegates-unread"), "the list to be read again");
    check("“Try again” reads it again", () => maviStore.delegationsState === "ready");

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
