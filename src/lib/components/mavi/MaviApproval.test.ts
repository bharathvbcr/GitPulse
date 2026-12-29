// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviApproval from "./MaviApproval.svelte";
import type { ToolItem } from "../../mavi/types";

const ROOT = "/repo";

function card(name: string, input: Record<string, unknown>, approval: Partial<NonNullable<ToolItem["approval"]>> = {}): string {
  const tool: ToolItem = {
    kind: "tool",
    id: "tool-1",
    turn: 1,
    name,
    input,
    partialInput: "",
    status: "running",
    result: "",
    patch: null,
    parentId: null,
    approval: { requestId: "req-1", ask: 1, state: "open", reason: null, ...approval },
    background: false,
    startedAt: null,
  };
  return render(MaviApproval, { props: { tool, root: ROOT, onAnswer: async () => {} } }).body;
}

/** What a person reads: the markup without its tags and comments. */
const read = (html: string) =>
  html
    .split(/<!--[^>]*-->/)
    .join("")
    .replace(/<[^>]*>/g, " ")
    .replaceAll("&lt;", "<")
    .replaceAll("&quot;", '"')
    .replaceAll("&amp;", "&")
    .replace(/\s+/g, " ");

/** A file change as Codex's driver sends it. */
const codexEdit = (more: Record<string, unknown>) => ({
  summary: "item/fileChange/requestApproval",
  method: "item/fileChange/requestApproval",
  thread_id: "thr-1",
  turn_id: "turn-1",
  input_sha256: "ab12",
  ...more,
});

describe("MaviApproval shows the whole request", () => {
  it("adds nothing to a command that asks for nothing more", () => {
    const body = card("Bash", { command: "git status", description: "Check the tree" });
    expect(read(body)).toContain("git status");
    expect(read(body)).toContain("Check the tree");
    for (const mark of ["data-field", "data-widens", "data-whole-request"]) expect(body).not.toContain(mark);
  });

  it.each(["Bash", "WebFetch"])("shows what stands beside the input of %s", (name) => {
    const beside = { blocked_path: "/etc/hosts", decision_reason: "Outside the folder", later_field: `x\u202e${"y".repeat(500)}` };
    const body = card(name, { command: "ls" }, { reason: "List it", beside });
    const text = read(body);
    for (const field of Object.keys(beside)) expect(body, field).toContain(`data-field="${field}"`);
    expect(text).toContain("/etc/hosts");
    expect(text).toContain("Outside the folder");
    expect(text).toContain("Waylode does not know this field");
    expect(text).toContain("y".repeat(500));
    expect(body).toContain("data-widens");
    expect(body).toContain("data-unseen-warning");
    expect(body).not.toContain("\u202e");
  });

  it("shows what stands beside an input that was too large to show", () => {
    const body = card("Write", {}, { hiddenBytes: 900000, beside: { blocked_path: "/etc/hosts" } });
    expect(body).toContain('data-field="blocked_path"');
    expect(body).toContain("data-widens");
    expect(read(body)).toContain("too large to show safely");
  });

  it("counts all lines of a long file it does not draw, and names a changed last line break", () => {
    const write = card("Write", { file_path: "/repo/a", content: "x\n".repeat(5000) });
    expect(read(write)).toContain("4,800 more lines not shown");
    const edit = card("Edit", { file_path: "/repo/a.sh", old_string: "# note\n", new_string: "# note" });
    expect(read(edit)).toContain("Removes the line break at the end of this text.");
  });

  it("says how many lines a long command or text has, empty ones included", () => {
    const note = (body: string) => read(body).match(/(?:The part shown has )?[\d,]+ lines\. Scroll to read all of them\./g);
    expect(note(card("Bash", { command: `npm test${"\n".repeat(61)}echo done` }))).toEqual(["62 lines. Scroll to read all of them."]);
    expect(note(card("Bash", { command: "a\n".repeat(10) }))).toBeNull();
    expect(note(card("Bash", { command: "ls", description: "a\n".repeat(11) }))).toEqual(["11 lines. Scroll to read all of them."]);
    expect(note(card("Bash", { command: "ls", extra: "a\n".repeat(20) }))).toEqual(["20 lines. Scroll to read all of them."]);
    expect(note(card("Bash", { command: "ls" }, { policy: { outcome: "noted", text: "a\n".repeat(12) } }))).toEqual(["12 lines. Scroll to read all of them."]);
    const raw = card("mcp__store__set", { list: Array.from({ length: 2000 }, (_, i) => i) });
    expect(note(raw)?.[0]).toMatch(/^The part shown has \d+ lines\./);
  });

  it("gives every scrolling box a name and a place in the tab order", () => {
    const bodies = [
      card("Bash", { command: "ls", description: "List it", extra: "x" }, { reason: "Outside", policy: { outcome: "noted", text: "Read it" } }),
      card("Edit", { file_path: "/repo/a", old_string: "a", new_string: "b" }),
      card("Edit", codexEdit({ changes: [{ path: "a.rs", diff: "+b" }] })),
      card("mcp__store__set", { key: 1 }),
    ];
    const boxes = bodies.map((body) => body.match(/<[a-z]+[^>]*class="mavi-(?:command|text|proposed)(?: [^"]*)?"[^>]*>/g) ?? []);
    expect(boxes.map((found) => found.length)).toEqual([5, 1, 1, 1]);
    for (const box of boxes.flat()) {
      expect(box).toContain('tabindex="0"');
      expect(box).toContain('role="group"');
      expect(box).toMatch(/aria-label="[^"]+"/);
    }
    for (const file of ["MaviScrollText", "MaviApproval"]) {
      const styles = readFileSync(new URL(`./${file}.svelte`, import.meta.url), "utf8").split("<style>")[1]!;
      expect(styles, file).toMatch(/:focus-visible \{[^}]*box-shadow: var\(--ring-focus\)/);
    }
  });

  it("says when an edit names no file", () => {
    const unknown = card("Edit", codexEdit({}));
    expect(unknown).toContain("data-files-unknown");
    expect(read(unknown)).toContain("Waylode couldn't read which files this request changes, or how. Read the request below.");
    expect(card("Edit", { file_path: "/repo/a.txt", old_string: "a", new_string: "b" })).not.toContain("data-files-unknown");
    expect(card("Bash", { command: "ls" })).not.toContain("data-files-unknown");
  });

  it("repeats a short reason where it cannot be cut", () => {
    const body = card("Bash", { command: "ls" }, { reason: "Outside the folder" });
    expect(body.split("Outside the folder").length - 1).toBeGreaterThan(1);
  });

  it("ties its warnings to the card and to Allow", () => {
    const body = card("Bash", { command: "ls \u202e", dangerouslyDisableSandbox: true });
    const ids = ["widens", "unseen"].map((name) => `mavi-approval-${name}-req-1`);
    for (const id of ids) expect(body).toContain(`id="${id}"`);
    expect(body.split(`aria-describedby="${ids.join(" ")}"`)).toHaveLength(3);
    expect(card("Bash", { command: "ls" })).not.toContain("aria-describedby");
  });

  it("shows every other field of a command, and says in words what widens it", () => {
    const body = card("Bash", {
      command: "npm test",
      dangerouslyDisableSandbox: true,
      run_in_background: true,
      timeout: 600000,
      cwd: "/elsewhere",
    });
    const text = read(body);
    for (const name of ["dangerouslyDisableSandbox", "run_in_background", "timeout", "cwd"]) {
      expect(body, name).toContain(`data-field="${name}"`);
    }
    expect(text).toContain("600000");
    expect(text).toContain("/elsewhere");
    expect(body).toContain("data-widens");
    expect(text).toContain("asks for more access");
    expect(text).toContain("Runs without the sandbox");
    expect(text).toContain("Outside this thread's folder");
  });

  it("marks nothing as wider for the thread's own folder, one inside it, or a sandbox left on", () => {
    expect(card("Bash", { command: "ls", cwd: ROOT })).not.toContain('data-field="cwd"');
    const inside = card("Bash", { command: "ls", cwd: "/repo/src", dangerouslyDisableSandbox: false });
    expect(inside).toContain('data-field="cwd"');
    expect(inside).not.toContain("data-widens");
    expect(card("Bash", { command: "ls", cwd: "/repo/../etc" })).toContain("data-widens");
  });

  it("shows a field it does not know by name and value, and says that it does not know it", () => {
    const body = card("Bash", { command: "ls", constructor: { deep: ["x1"] } });
    expect(body).toContain('data-field="constructor"');
    expect(read(body)).toContain("x1");
    expect(read(body)).toContain("Waylode does not know this field");
  });

  it("says when a long value is cut and offers all of it", () => {
    const body = card("Bash", { command: "ls", extra: `${"x".repeat(3000)}TAIL` });
    expect(body).not.toContain("TAIL");
    expect(read(body)).toContain("of 3,004 characters");
    expect(body).toContain("data-whole-request");
  });

  it("keeps a field that widens the request in view among many others", () => {
    const many = Object.fromEntries(Array.from({ length: 200 }, (_, i) => [`f${i}`, i]));
    const body = card("Bash", { command: "ls", ...many, dangerouslyDisableSandbox: true });
    expect(body).toContain('data-field="dangerouslyDisableSandbox"');
    expect(read(body)).toMatch(/\d+ more fields/);
  });

  it("shows what Codex asks for beyond a command, with its values", () => {
    const body = card("Bash", {
      ...codexEdit({ command: "curl x", reason: "Fetch it", summary: "curl x" }),
      method: "item/commandExecution/requestApproval",
      unread: ["additionalPermissions", "later"],
      unread_fields: { additionalPermissions: { network: true } },
    });
    expect(read(body)).toContain("Fetch it");
    expect(body).toContain('data-field="additionalPermissions"');
    expect(read(body)).toContain('"network": true');
    expect(body).toContain("data-widens");
    // A name that came without its value is still shown.
    expect(body).toContain('data-field="later"');
    expect(read(body)).toContain("Also in the request: method, thread_id, turn_id, input_sha256");
  });

  it("shows the files of a Codex change with what changes in them, and the folder it asks for", () => {
    const body = card(
      "Edit",
      codexEdit({
        reason: "Needs the config",
        collision_warning: "Another agent claims a.rs: run r1.",
        files: ["/repo/a.rs", "/etc/b.conf", "/repo/c.rs"],
        changes: [
          { path: "/repo/a.rs", kind: { type: "update", move_path: null }, diff: "@@ -1 +1 @@\n-old line\n+new line\n" },
          { path: "/etc/b.conf", kind: { type: "add" }, diff: "first\n" },
          { path: "/repo/c.rs", kind: { type: "delete" }, diff: "gone\n" },
        ],
        unread: ["grantRoot"],
        unread_fields: { grantRoot: "/elsewhere" },
      }),
    );
    const text = read(body);
    expect(text).toContain("Edit 3 files?");
    for (const shown of ["Edit a.rs", "Add /etc/b.conf", "Delete c.rs", "old line", "new line", "first", "gone"]) {
      expect(text, shown).toContain(shown);
    }
    expect(text).toContain("Needs the config");
    expect(text).toContain("Another agent claims a.rs: run r1.");
    expect(body).toContain('data-field="grantRoot"');
    expect(text).toContain("/elsewhere");
    expect(body).toContain("data-widens");
    expect(text).toContain("Outside this thread's folder");
    for (const drawn of ["files", "changes"]) expect(body).not.toContain(`data-field="${drawn}"`);
  });

  it("reads changes listed by path, a move included", () => {
    const text = read(
      card("Edit", codexEdit({ changes: { "a.rs": { type: "update", unified_diff: "@@ -1 +1 @@\n-a\n+b", move_path: "z.rs" } } })),
    );
    expect(text).toContain("Edit a.rs?");
    expect(text).toContain("Moved to z.rs");
  });

  it("shows the raw request when nothing of it can be drawn", () => {
    const cases: [string, Record<string, unknown>][] = [
      ["Edit", codexEdit({ reason: "RAW-1" })],
      ["Edit", codexEdit({ changes: [{ path: "a.rs", kind: { type: "RAW-1" } }] })],
      ["Edit", { file_path: "/repo/a", old_string: "", new_string: "", note: "RAW-1" }],
      ["Write", { file_path: "/repo/a", content: 5, note: "RAW-1" }],
      ["Bash", { title: "RAW-1", options: [] }],
      ["Bash", { command: "  ", note: "RAW-1" }],
    ];
    for (const [name, input] of cases) {
      const body = card(name, input);
      expect(/<pre[^>]*mavi-command[^>]*>[\s\S]*?<\/pre>/.exec(body)?.[0] ?? "", JSON.stringify(input)).toContain("RAW-1");
    }
  });

  it("marks a wider request also when it is shown raw", () => {
    const body = card("Edit", codexEdit({ unread: ["grantRoot"], unread_fields: { grantRoot: "/elsewhere" } }));
    expect(body).toContain("data-widens");
    expect(body).toContain('data-field="grantRoot"');
    expect(card("Bash", { title: "Run", raw_input: { cmd: "ls", dangerouslyDisableSandbox: true } })).toContain("data-widens");
  });

  it("names the fields an edit's drawn change leaves out, and a file outside the folder", () => {
    const body = card("Edit", { file_path: "/etc/hosts", old_string: "a", new_string: "b", replace_all: true });
    expect(body).toContain('data-field="replace_all"');
    expect(body).toContain("data-widens");
    const plain = card("Edit", { file_path: "/repo/src/a.ts", old_string: "a", new_string: "b" });
    expect(read(plain)).toContain("Edit src/a.ts?");
    expect(plain).not.toContain("data-field");
    expect(plain).toContain("data-whole-request");
  });

  it("takes another tool's own arguments as they are", () => {
    const body = card("mcp__store__set", { cwd: "/elsewhere", permissions: "all" });
    expect(read(body)).toContain('"permissions": "all"');
    expect(body).not.toContain("data-widens");
  });

  it("writes out characters nobody can see, wherever the card draws them, with one warning", () => {
    const at = "\u202e";
    const code = "\\u{202e}";
    const everywhere: [string, string][] = [
      ["command", card("Bash", { command: `one\nls ${at}x` })],
      ["reason in the request", card("Bash", { command: "ls", description: `why ${at}` })],
      ["field name and value", card("Bash", { command: "ls", [`n${at}`]: `v${at}` })],
      ["path", card("Edit", { file_path: `/repo/${at}a`, old_string: "a", new_string: "b" })],
      ["change", card("Edit", { file_path: "/repo/a", old_string: "a", new_string: `b${at}` })],
      ["listed file", card("Edit", codexEdit({ changes: [{ path: `a${at}`, diff: `+b${at}` }] }))],
      ["raw input", card("mcp__store__set", { key: at })],
      ["tool name", card(`mcp__store__${at}`, {})],
      ["header", card("Bash", { command: "ls" }, { reason: `r${at}` })],
      ["checks", card("Bash", { command: "ls" }, { policy: { outcome: "noted", text: `p${at}` } })],
    ];
    for (const [where, body] of everywhere) {
      expect(body, where).not.toContain(at);
      expect(body, where).toContain(code);
      expect(body.split("data-unseen-warning").length - 1, where).toBe(1);
      expect(read(body), where).toContain("U+202E");
    }
  });

  it("warns about a character past the part of a value that is drawn", () => {
    const body = card("Bash", { command: "ls", extra: `${"x".repeat(3000)}\u200b` });
    expect(body).toContain("data-unseen-warning");
  });

  it("leaves line breaks, tabs, right-to-left words and emoji as they are", () => {
    const words = "\u05e9\u05dc\u05d5\u05dd \u0645\u0631\u062d\u0628\u0627 \u{1f469}\u200d\u{1f467} \u2764\ufe0f 1\ufe0f\u20e3";
    const body = card("Bash", { command: `echo a\n\techo "${words}"`, description: words });
    expect(body).toContain(`echo a\n\techo "${words}"`);
    expect(body).not.toContain("data-unseen-warning");
    // A file's own line endings are not part of its lines.
    const edit = card("Edit", { file_path: "/repo/a", old_string: "a\r\nb\r\n", new_string: "a\r\nc\r\n" });
    expect(edit).not.toContain("data-unseen-warning");
    expect(edit).not.toContain("\\u{d}");
  });

  it("shows nothing of an input the host withheld", () => {
    const body = card("Edit", {}, { hiddenBytes: 900000 });
    expect(read(body)).toContain("too large to show safely");
    expect(body).not.toContain("mavi-command");
  });
});
