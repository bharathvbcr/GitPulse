// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import AccessibleTerminalInput from "./AccessibleTerminalInput.svelte";

const source = readFileSync(new URL("./AccessibleTerminalInput.svelte", import.meta.url), "utf8");
const onSubmit = () => true;

describe("AccessibleTerminalInput", () => {
  it("is a named text field whose hint sends passwords to direct input", () => {
    const { body } = render(AccessibleTerminalInput, { props: { onSubmit } });
    const input = body.match(/<input[^>]*>/)?.[0] ?? "";
    expect(input).toContain('aria-label="Shell command input"');
    const hintId = input.match(/aria-describedby="([^"]+)"/)?.[1] ?? "";
    const hint = body.match(new RegExp(`<span id="${hintId}"[^>]*>([^<]*)</span>`))?.[1] ?? "";
    expect(hint).toContain("Use direct input for passwords");
  });

  it("says why it waits, and does not offer Run meanwhile", () => {
    const run = (body: string) => body.match(/<button[^>]*data-testid="accessible-terminal-run"[^>]*>/)?.[0] ?? "";
    const held = render(AccessibleTerminalInput, { props: { onSubmit, hold: "An agent is asking." } }).body;
    expect(held).toMatch(/role="status"[^>]*>An agent is asking\.</);
    expect(run(held)).toMatch(/\sdisabled/);
    const free = render(AccessibleTerminalInput, { props: { onSubmit } }).body;
    expect(free).not.toContain('role="status"');
    expect(run(free)).not.toMatch(/\sdisabled/);
    expect(source).toContain("if (disabled || hold) return;");
  });

  it("leaves Return to an input method that is composing, by the prompt box's own key rule", () => {
    expect(source).toContain("const action = composerKeyAction(event);");
    expect(source).not.toContain('event.key === "Enter"');
  });
});
