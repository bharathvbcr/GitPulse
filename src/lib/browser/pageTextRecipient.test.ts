// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import type { BrowserElementPick } from "./browserSession";
import { formatRichElementPrompt } from "./elementPicker";
import { PAGE_TEXT_CHOSEN_REFUSAL, PAGE_TEXT_ENDED_REFUSAL, PAGE_TEXT_REFUSAL, takesPageText } from "../terminal/agentPromptText";
import { get } from "svelte/store";
import {
  chooseRecipient,
  pickPageTextRecipient,
  publishRecipients,
  recipientChoice,
  recipientPicked,
  type RecipientCandidate,
} from "../terminal/recipient";

/** What a page can write that a shell would run, even inside double quotes. */
const SHELL_TEXT = ["$(touch /tmp/owned)", "`touch /tmp/owned`", '"; touch /tmp/owned; "'];

function pick(text: string): BrowserElementPick {
  return {
    selector: "button",
    tag: "button",
    id: "",
    classes: [],
    short_selector: "button",
    rect: { x: 0, y: 0, width: 10, height: 10 },
    viewport_width: 100,
    viewport_height: 100,
    text,
    accessible_name: text,
    url: "http://localhost:3000/",
  } as unknown as BrowserElementPick;
}

const tab = (id: string, launcher: string): RecipientCandidate =>
  ({ id, launcher, checkout: "/repo", live: true, visible: true }) as RecipientCandidate;

const forPageText = (tabs: RecipientCandidate[], pickedId?: string) =>
  pickPageTextRecipient(tabs, { checkout: "/repo", pickedId });

const sentTo = (result: ReturnType<typeof forPageText>) => ("recipient" in result ? result.recipient.id : null);

describe("picked page text and the tab it goes to", () => {
  it("is never for a shell, an unknown launcher or no launcher", () => {
    for (const launcher of ["shell", "browser", "file", "zsh", "Claude", "/usr/local/bin/claude", "", undefined]) {
      expect(takesPageText(launcher), String(launcher)).toBe(false);
    }
  });

  it("is not sent anywhere when only a shell or an unknown tab is open", () => {
    for (const launcher of ["shell", "mystery"]) {
      expect(forPageText([tab("t1", launcher)])).toEqual({ refusal: { why: PAGE_TEXT_REFUSAL, choices: [] } });
    }
  });

  it("is refused, not redirected, when the tab the person chose is not an agent's", () => {
    const tabs = [tab("s", "shell"), tab("a", "claude")];
    const result = forPageText(tabs, "s");
    expect(sentTo(result)).toBeNull();
    expect(result).toMatchObject({ refusal: { why: PAGE_TEXT_CHOSEN_REFUSAL, choices: [{ id: "a" }] } });
    // A chosen shell that is not running yet is still the person's choice.
    expect(sentTo(forPageText([{ ...tabs[0], live: false }, tabs[1]], "s"))).toBeNull();
    // Once they choose the agent's tab, it goes there.
    expect(sentTo(forPageText(tabs, "a"))).toBe("a");
  });

  it("is refused, not redirected, when the chosen agent's tab has ended or closed", () => {
    const other = tab("b", "codex");
    for (const tabs of [[{ ...tab("a", "claude"), live: false }, other], [other]]) {
      const result = forPageText(tabs, "a");
      expect(sentTo(result)).toBeNull();
      expect(result).toMatchObject({ refusal: { why: PAGE_TEXT_ENDED_REFUSAL, choices: [{ id: "b" }] } });
    }
  });

  it("keeps the person's pick after the tab ends, when the send label has dropped it", () => {
    chooseRecipient("/repo", "a");
    publishRecipients("/repo", [{ ...tab("a", "claude"), live: false }, tab("b", "codex")]);
    expect(get(recipientChoice)["/repo"]).toBeUndefined();
    expect(get(recipientPicked)["/repo"]).toBe("a");
  });

  it("suggests an agent's tab only when nobody has been chosen", () => {
    expect(sentTo(forPageText([tab("s", "shell"), tab("a", "claude")]))).toBe("a");
  });

  it("goes to an agent's tab as before, whatever the page wrote", () => {
    for (const launcher of ["claude", "codex", "grok", "agy", "manvi"]) {
      expect(takesPageText(launcher), launcher).toBe(true);
      expect(sentTo(forPageText([tab("s", "shell"), tab("a", launcher)]))).toBe("a");
    }
    for (const text of SHELL_TEXT) {
      // The agent's input is a prompt, so the text stays as the person saw it.
      expect(formatRichElementPrompt(null, [pick(text)])).toContain("touch /tmp/owned");
    }
  });

  it("is refused where the terminal is written, not only where the tab is chosen", () => {
    const source = (path: string) => readFileSync(new URL(path, import.meta.url), "utf8");
    const session = source("../components/TerminalSession.svelte");
    const body = session.slice(session.indexOf("export function insertChecked("), session.indexOf("export function submitPrompt("));
    const refusal = body.indexOf("options?.pageText && !takesPageText(launcher)");
    expect(refusal).toBeGreaterThan(-1);
    expect(refusal).toBeLessThan(body.indexOf("pasteInto(current"));
    expect(refusal).toBeLessThan(body.indexOf("typeRaw(text)"));
    expect(source("../components/TerminalPanel.svelte")).toContain("insertChecked(text, { focus: true, pageText: true })");
    const browser = source("../components/BrowserSession.svelte");
    expect(browser).toContain("onSendPageText(prompt)");
    expect(browser).toContain("onChooseRecipient?.(choice.id)");
    expect(browser).not.toContain("onSendToAgent(prompt)");
  });
});
