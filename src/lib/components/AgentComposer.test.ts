// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import AgentComposer from "./AgentComposer.svelte";

const source = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "AgentComposer.svelte"), "utf8");
const submit = async () => ({ ok: true }) as const;

describe("AgentComposer", () => {
  it("is a named, ordinary text field that writing tools can edit", () => {
    const { body } = render(AgentComposer, { props: { agentLabel: "Claude", submit } });
    const textarea = body.match(/<textarea[^>]*>/)?.[0] ?? "";
    expect(textarea).toContain('aria-label="Prompt for Claude"');
    expect(textarea).toContain('spellcheck="true"');
    expect(textarea).not.toMatch(/readonly/);
  });

  it("keeps a fixed height, so typing never refits the terminal above it", () => {
    const { body } = render(AgentComposer, { props: { agentLabel: "Codex", submit } });
    const textarea = body.match(/<textarea[^>]*>/)?.[0] ?? "";
    expect(textarea).toContain('rows="3"');
    expect(textarea).toContain("resize-none");
    expect(source).not.toMatch(/scrollHeight/);
  });

  it("offers Send only once there is something to send", () => {
    const { body } = render(AgentComposer, { props: { agentLabel: "Claude", submit } });
    const button = body.match(/<button[^>]*data-testid="agent-composer-send"[^>]*>/)?.[0] ?? "";
    expect(button).toMatch(/disabled/);
  });

  it("disables the field for a session that has ended", () => {
    const { body } = render(AgentComposer, { props: { agentLabel: "Claude", submit, disabled: true } });
    expect(body.match(/<textarea[^>]*>/)?.[0] ?? "").toMatch(/disabled/);
  });

  it("says why it waits while the agent is asking a question, and holds Send", () => {
    const hold = "Claude is waiting for an answer in the terminal.";
    const { body } = render(AgentComposer, { props: { agentLabel: "Claude", submit, hold } });
    expect(body).toContain('data-testid="agent-composer-hold"');
    expect(body).toContain(hold);
    expect(body.match(/<textarea[^>]*>/)?.[0] ?? "").not.toMatch(/disabled/);
    expect(source).toContain("disabled={disabled || sending || blocked || !!hold}");
  });

  it("clears only text that reached the session, and keeps an edit made while sending", () => {
    expect(source).toContain("if (outcome.ok || outcome.inserted)");
    expect(source).toContain("if (text === sent) text = \"\";");
  });
});
