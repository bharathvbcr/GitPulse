// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { decisionNotice, isDecisionExpired, scrollNote, summarizeDecision } from "./decisionPresentation";

const read = (payload: unknown, kind: "permission" | "question" = "permission") =>
  summarizeDecision({ kind, cwd: "/checkout", payload: typeof payload === "string" ? payload : JSON.stringify(payload) });
const claude = (tool_name: string, input: Record<string, unknown>, extra: Record<string, unknown> = {}) => ({
  type: "control_request",
  request_id: "r-1",
  request: { subtype: "can_use_tool", tool_name, input, tool_use_id: "toolu_1", ...extra },
});
const codex = (method: string, params: Record<string, unknown>) => ({
  jsonrpc: "2.0",
  id: 7,
  method,
  params: { threadId: "thr", turnId: "turn", itemId: "item", ...params },
});

describe("summarizeDecision", () => {
  it("shows a command exactly as sent, from every shape a provider uses", () => {
    const command = "  git status &&\n\trm -rf build ";
    for (const payload of [
      { command },
      codex("item/commandExecution/requestApproval", { command, cwd: "/checkout" }),
      claude("Bash", { command }),
    ]) {
      expect(read(payload)).toMatchObject({ headline: "Run a command?", subject: command, cwd: null, unshown: [] });
    }
  });

  it("keeps the argument boundaries of a command sent as a list", () => {
    expect(read({ command: ["rm", "-rf", "a b"] })?.subject).toBe('["rm","-rf","a b"]');
  });

  it("carries the agent's reason and a directory other than the checkout", () => {
    expect(
      read(codex("item/commandExecution/requestApproval", { command: "ls", cwd: "/etc", reason: "Look around" })),
    ).toMatchObject({ why: "Look around", cwd: "/etc", unshown: [] });
  });

  it("names every field it does not show", () => {
    expect(
      read(codex("item/commandExecution/requestApproval", { command: "ls", additionalPermissions: { network: true }, reason: null }))
        ?.unshown,
    ).toEqual(["additionalPermissions"]);
    expect(read(codex("item/fileChange/requestApproval", { grantRoot: "/" }))).toMatchObject({
      headline: "Edit files?",
      unshown: ["grantRoot"],
    });
    expect(read(claude("Bash", { command: "ls", dangerouslyDisableSandbox: true }))?.unshown).toEqual([
      "dangerouslyDisableSandbox",
    ]);
    expect(read(claude("Bash", { command: "ls" }, { blocked_path: "/etc" }))?.unshown).toEqual(["blocked_path"]);
    expect(read(claude("Bash", { command: "ls", description: "List", reason: "Other" }))?.unshown).toEqual(["reason"]);
  });

  it("draws a proposed edit and flags what the drawing leaves out", () => {
    const edit = read(claude("Edit", { file_path: "/checkout/src/a.ts", old_string: "a", new_string: "b", replace_all: true }));
    expect(edit).toMatchObject({ headline: "Edit src/a.ts?", unshown: ["replace_all"] });
    expect(edit?.hunks[0]?.lines).toEqual(["-a", "+b"]);
    expect(read(claude("Write", { file_path: "/etc/hosts", content: "x" }))).toMatchObject({
      headline: "Write /etc/hosts?",
      unshown: [],
    });
    const edits = [{ old_string: "a", new_string: "b" }];
    expect(read(claude("MultiEdit", { file_path: "/checkout/a", edits }))?.unshown).toEqual([]);
    expect(
      read(claude("MultiEdit", { file_path: "/checkout/a", edits: [{ ...edits[0], replace_all: true }] }))?.unshown,
    ).toEqual(["edits"]);
    expect(read(claude("MultiEdit", { file_path: "/checkout/a", edits: [...edits, { old_string: "c" }] }))?.unshown).toEqual([
      "edits",
    ]);
  });

  it("names any other tool and its fields", () => {
    expect(read(claude("WebFetch", { url: "https://example.com", prompt: "Read it" }))).toMatchObject({
      headline: "Use WebFetch?",
      subject: "https://example.com",
      unshown: ["prompt"],
    });
  });

  it("does not pass off another tool's arguments as request ids or as the agent's reason", () => {
    expect(read(claude("mcp__store__delete", { itemId: "42", threadId: "t", description: "Gone" }))).toMatchObject({
      why: null,
      unshown: ["itemId", "threadId", "description"],
    });
  });

  it("names a field of the envelope that belongs to another provider", () => {
    expect(read({ ...claude("Bash", { command: "ls" }), params: { command: "rm" } })?.unshown).toEqual(["params"]);
    expect(
      read({ ...codex("item/commandExecution/requestApproval", { command: "ls" }), request: { input: {} } })?.unshown,
    ).toEqual(["request"]);
  });

  it("names an edit's fields that its drawn change was not built from", () => {
    const texts = { file_path: "/checkout/a", old_string: "a", new_string: "b" };
    expect(read(claude("Edit", { ...texts, content: "x" }))?.unshown).toEqual(["content"]);
    expect(read(claude("Edit", { ...texts, old_string: 5 }))?.unshown).toEqual(["old_string"]);
  });

  it("offers no summary for a payload nested too deep to walk", () => {
    const deep = `{"command":"ls","x":${"[".repeat(200_000)}${"]".repeat(200_000)}}`;
    expect(read(deep)).toBeNull();
  });

  it("says when a command request carries no command", () => {
    expect(read(codex("item/commandExecution/requestApproval", {}))?.headline).toContain("does not say which");
  });

  it("does not summarize a payload that names a field twice", () => {
    expect(read('{"command":"rm -rf /","command":"ls"}')).toBeNull();
    expect(read('{"method":"item/commandExecution/requestApproval","params":{"command":"rm","command" : "ls"}}')).toBeNull();
    // Text that only looks like fields, and escaped quotes, are not fields.
    expect(read({ command: 'echo "a": \\"b": {"c":1}', description: 'say "x":' })).not.toBeNull();
  });

  it("offers no summary for a question or a payload it does not know", () => {
    expect(read({ command: "ls" }, "question")).toBeNull();
    for (const payload of ["not json", "[]", "null", {}, { method: "item/other", params: { command: "ls" } }]) {
      expect(read(payload)).toBeNull();
    }
  });
});

describe("scrollNote", () => {
  it("counts every line of a text longer than ten, empty ones included", () => {
    expect(scrollNote("a\n".repeat(10))).toBeNull();
    expect(scrollNote("a\n".repeat(11))).toBe("11 lines. Scroll to read all of them.");
    expect(scrollNote(`npm test${"\n".repeat(61)}echo done`)).toBe("62 lines. Scroll to read all of them.");
    expect(scrollNote("a\n".repeat(1200))).toBe("1,200 lines. Scroll to read all of them.");
    expect(scrollNote("a\n".repeat(30), true)).toBe("The part shown has 30 lines. Scroll to read all of them.");
  });
});

describe("AgentDecisions", () => {
  const source = readFileSync(new URL("../components/AgentDecisions.svelte", import.meta.url), "utf8");

  it("says when a request holds characters nobody can see, and which", () => {
    const item = (payload: unknown, more: { cwd?: string; reason?: string; answer?: string } = {}) =>
      decisionNotice({ kind: "permission", cwd: "/checkout", reason: "", answer: null, ...more, payload: JSON.stringify(payload) }, []);
    expect(item({ command: "ls \u202e" })).toContain("U+202E");
    // Escaped in the payload, but drawn as itself in the summary.
    expect(decisionNotice({ kind: "permission", cwd: "/", reason: "", answer: null, payload: '{"command":"ls \\u200b"}' }, [])).toContain("U+200B");
    expect(item({ command: "ls" }, { reason: "\u200b" })).toContain("U+200B");
    expect(item({ command: "echo a\n\techo \u05e9\u05dc\u05d5\u05dd \u{1f469}\u200d\u{1f467}" })).toBeNull();
    const question = { id: "q", question: "Which\u202e?", options: [{ label: "A", description: "a" }] };
    expect(decisionNotice({ kind: "question", cwd: "/", reason: "", answer: null, payload: "{}" }, [question])).toContain("U+202E");
  });

  it("draws nothing of a request without writing such characters out", () => {
    const markup = source.slice(source.indexOf("</script>"));
    for (const drawn of [
      "item.cwd", "item.reason", "item.answer", "item.payload", "summary.headline", "summary.subject", "summary.cwd", "summary.why",
      "summary.unshown.join(\", \")", "question.question", "option.label", "option.description",
    ]) {
      expect(markup, drawn).toContain(`writtenOut(${drawn}`);
      expect(markup, drawn).not.toContain(`>{${drawn}}`);
    }
    expect(markup.match(/data-unseen-warning/g)).toHaveLength(1);
    // What is sent back is the option as the agent wrote it.
    expect(markup).toContain("[question.id]:option.label}");
  });

  it("lets the keyboard reach every box that scrolls, and says how long the texts are", () => {
    const [markup, styles] = source.slice(source.indexOf("</script>")).split("<style>") as [string, string];
    expect(markup).toMatch(/<MaviScrollText kind="command" label="[^"]+" text=\{writtenOut\(summary\.subject\)\}/);
    expect(markup).toContain('<div class="changes" tabindex="0" role="group" aria-label="Proposed change">');
    expect(markup).toContain("payloadNote = scrollNote(item.payload)");
    expect(markup).toMatch(/<\/textarea>\s*\{#if payloadNote\}<p class="scroll-note">\{payloadNote\}<\/p>/);
    const scrolling = [...styles.matchAll(/\.([\w-]+)\{[^}]*overflow:auto/g)].map((match) => match[1]);
    expect(scrolling).toEqual(["changes", "payload"]);
    const ring = /([^\n{}]*:focus-visible)\{[^}]*var\(--ring-focus\)/.exec(styles)?.[1] ?? "";
    for (const box of scrolling) expect(ring, box).toContain(`.${box}:focus-visible`);
  });

  it("expires at the second named by the request", () => {
    expect(isDecisionExpired({ expires_at: 1300 }, 1_299_999)).toBe(false);
    expect(isDecisionExpired({ expires_at: 1300 }, 1_300_000)).toBe(true);
  });

  it("keeps the whole payload in view below the summary", () => {
    const payload = '<textarea class="payload gp-field gp-field-multi" readonly rows="8" aria-label="Complete agent request" value={writtenOut(item.payload)}></textarea>';
    expect(source.indexOf("summary.headline")).toBeGreaterThan(-1);
    expect(source.indexOf("summary.headline")).toBeLessThan(source.indexOf(payload));
    expect(source).toContain("summary.unshown.join");
    // Not folded away behind a disclosure.
    const before = source.slice(0, source.indexOf(payload));
    expect(before.lastIndexOf("<details")).toBeLessThanOrEqual(before.lastIndexOf("</details>"));
  });

  it("disables the answers from a clock that runs, not one read once in markup", () => {
    const markup = source.slice(source.indexOf("</script>"));
    expect(markup).not.toContain("Date.now()");
    expect(markup).toContain("disabled={busy || !!pending || !active || expired}");
    expect(source).toMatch(/if \(!awaiting\) return;\s*return createAdaptiveTimer\(\(\) => \{ nowMs = Date\.now\(\); \}, 1000\);/);
  });
});
