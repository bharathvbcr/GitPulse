import { describe, expect, it, vi } from "vitest";
import {
  createSelectToCopyController,
  formatSelectionForAgent,
  formatTerminalMarkdownBlock,
  MAX_AGENT_SELECTION_BYTES,
  MAX_OSC52_BASE64_BYTES,
  createOsc52Gate,
  isLocalLauncher,
  newOsc52TabState,
  normalizeSelectedText,
  osc52WriteDecision,
  parseOsc52,
  recordOsc52Answer,
  type Osc52Foreground,
} from "./copyActions";
import { foregroundName, foregroundProgram, parseTerminalContext } from "./sessionContext";

describe("normalizeSelectedText", () => {
  it("strips trailing spaces/tabs per line and end of selection while keeping indentation", () => {
    const raw = "  indented line   \t\nnext line  \r\n   last   ";
    expect(normalizeSelectedText(raw)).toBe("  indented line\nnext line\r\n   last");
  });

  it("handles empty strings cleanly", () => {
    expect(normalizeSelectedText("")).toBe("");
  });
});

describe("createSelectToCopyController", () => {
  it("coalesces multiple selection changes during a left-button drag until pointer release", async () => {
    let selection = "";
    const copied: string[] = [];
    const onCopied: string[] = [];
    const copy = vi.fn(async (text: string) => {
      copied.push(text);
      return true;
    });

    const controller = createSelectToCopyController({
      enabled: () => true,
      hasSelection: () => selection.length > 0,
      getSelection: () => selection,
      copy,
      onCopied: (text) => onCopied.push(text),
    });

    controller.onPointerDown(0);
    for (let i = 1; i <= 10; i++) {
      selection = `line ${i}   `;
      controller.onSelectionChange();
    }
    expect(copy).not.toHaveBeenCalled();

    controller.onPointerUp();
    await Promise.resolve();
    await Promise.resolve();

    expect(copy).toHaveBeenCalledTimes(1);
    expect(copied).toEqual(["line 10"]);
    expect(onCopied).toEqual(["line 10"]);
  });

  it("copies immediately on non-drag selection changes (double/triple click or Select Last Output)", async () => {
    let selection = "hello world  ";
    const copy = vi.fn(async () => true);
    const controller = createSelectToCopyController({
      enabled: () => true,
      hasSelection: () => selection.length > 0,
      getSelection: () => selection,
      copy,
    });

    controller.onSelectionChange();
    await Promise.resolve();
    expect(copy).toHaveBeenCalledTimes(1);
    expect(copy).toHaveBeenCalledWith("hello world");

    // Identical selection change does not duplicate clipboard writes.
    controller.onSelectionChange();
    expect(copy).toHaveBeenCalledTimes(1);

    // Clearing selection resets deduplication so selecting the same text again copies.
    selection = "";
    controller.onSelectionChange();
    selection = "hello world";
    controller.onSelectionChange();
    expect(copy).toHaveBeenCalledTimes(2);
  });

  it("refuses whitespace-only selections and respects enabled() === false", () => {
    let enabled = false;
    let selection = "   \t\n   ";
    const copy = vi.fn(async () => true);
    const controller = createSelectToCopyController({
      enabled: () => enabled,
      hasSelection: () => selection.length > 0,
      getSelection: () => selection,
      copy,
    });

    selection = "real text";
    controller.onSelectionChange();
    expect(copy).not.toHaveBeenCalled();

    enabled = true;
    selection = "   \t  \n  ";
    controller.onSelectionChange();
    expect(copy).not.toHaveBeenCalled();
  });

  it("does not swallow drag state for non-primary mouse buttons", () => {
    let selection = "double-clicked";
    const copy = vi.fn(async () => true);
    const controller = createSelectToCopyController({
      enabled: () => true,
      hasSelection: () => selection.length > 0,
      getSelection: () => selection,
      copy,
    });

    controller.onPointerDown(2);
    controller.onSelectionChange();
    expect(copy).toHaveBeenCalledWith("double-clicked");
  });
});

describe("parseOsc52", () => {
  const toB64 = (text: string) => Buffer.from(text, "utf8").toString("base64");

  it("decodes valid c; and empty-target ; UTF-8 clipboard payloads", () => {
    expect(parseOsc52(`c;${toB64("cargo test 🚀")}`)).toBe("cargo test 🚀");
    expect(parseOsc52(`;${toB64("plain text")}`)).toBe("plain text");
    expect(parseOsc52(`cp;${toB64("multi target")}`)).toBe("multi target");
  });

  it("refuses clipboard read probes (?) and empty/malformed/NUL/oversized payloads", () => {
    expect(parseOsc52("c;?")).toBeNull();
    expect(parseOsc52(";?")).toBeNull();
    expect(parseOsc52("c;")).toBeNull();
    expect(parseOsc52("no-semicolon")).toBeNull();
    expect(parseOsc52(`invalid_target;${toB64("hi")}`)).toBeNull();
    expect(parseOsc52("c;!!!")).toBeNull();
    expect(parseOsc52("c;a")).toBeNull();
    expect(parseOsc52(`c;${toB64("bad\0nul")}`)).toBeNull();
    expect(parseOsc52(`c;${"A".repeat(MAX_OSC52_BASE64_BYTES + 4)}`)).toBeNull();
  });
});

describe("Markdown and agent formatting", () => {
  it("formats fenced Markdown block with command, cwd, and exit code metadata", () => {
    const md = formatTerminalMarkdownBlock({
      command: "cargo test",
      cwd: "src-tauri",
      exitCode: 101,
      text: "test failed   \nline 2  ",
    });
    expect(md).toBe(
      "```text\n# cwd: src-tauri\n$ cargo test\n# exit 101\ntest failed\nline 2\n```",
    );
  });

  it("uses longer backtick fence if body already contains triple backticks", () => {
    const md = formatTerminalMarkdownBlock({
      text: "before\n```js\n1\n```\nafter",
    });
    expect(md.startsWith("````text\n")).toBe(true);
    expect(md.endsWith("\n````")).toBe(true);
  });

  it("formats and bounds selected output for an agent", () => {
    const short = formatSelectionForAgent({ text: "panic at main.rs:42   ", cwd: "src-tauri" });
    expect(short).toBe("Terminal output (in `src-tauri`):\n```text\npanic at main.rs:42\n```");

    const huge = "x".repeat(MAX_AGENT_SELECTION_BYTES + 500);
    const bounded = formatSelectionForAgent({ text: huge });
    expect(bounded).toContain("… [truncated]");
  });
});

describe("osc52WriteDecision", () => {
  it("allows a write from a known local launcher without asking or remembering anything", () => {
    // Every kind the backend's classifier names, grok included since it classifies
    // `grok` (spec 004 T-41 review: an agent it cannot name asks).
    for (const fg of ["claude", "codex", "agy", "manvi", "grok", "/opt/homebrew/bin/Claude"]) {
      const out = osc52WriteDecision(newOsc52TabState(), fg);
      expect(out.decision).toBe("allow");
      expect(out.state).toEqual(newOsc52TabState());
    }
  });

  it("asks on the first write from anything else, including an unknown or missing foreground", () => {
    for (const fg of ["ssh", "zsh", "cat", "", null]) {
      expect(osc52WriteDecision(newOsc52TabState(), fg).decision).toBe("ask");
    }
  });

  it("keeps asking until the question is answered, then follows that tab's answer", () => {
    const fresh = newOsc52TabState();
    expect(osc52WriteDecision(fresh, "ssh").decision).toBe("ask");
    expect(osc52WriteDecision(fresh, "ssh").decision).toBe("ask");

    const allowed = recordOsc52Answer("allow");
    expect(osc52WriteDecision(allowed, "ssh").decision).toBe("allow");
    expect(osc52WriteDecision(allowed, "ssh").decision).toBe("allow");

    const denied = recordOsc52Answer("deny");
    expect(osc52WriteDecision(denied, "ssh").decision).toBe("deny");
  });

  it("remembers per tab: one tab's answer never reaches another, and the input state is not mutated", () => {
    const tabA = newOsc52TabState();
    const tabB = newOsc52TabState();
    const answeredA = recordOsc52Answer("allow");
    expect(tabA).toEqual(newOsc52TabState());
    expect(osc52WriteDecision(answeredA, "ssh").decision).toBe("allow");
    expect(osc52WriteDecision(tabB, "ssh").decision).toBe("ask");
    expect(newOsc52TabState()).not.toBe(newOsc52TabState());
  });

  it("a remembered answer does not outrank the launcher allow-list, and a deny never blocks a local launcher", () => {
    const denied = recordOsc52Answer("deny");
    expect(osc52WriteDecision(denied, "claude").decision).toBe("allow");
  });

  it("respects structured Osc52Foreground and explicit localLauncher override for spoofed binaries", () => {
    const fresh = newOsc52TabState();
    const denied = recordOsc52Answer("deny");
    const allowed = recordOsc52Answer("allow");

    // Spoofed binary named "claude" with agent: null -> localLauncher: false must stay untrusted.
    expect(osc52WriteDecision(fresh, { program: "claude", localLauncher: false }).decision).toBe("ask");
    expect(osc52WriteDecision(denied, { program: "claude", localLauncher: false }).decision).toBe("deny");
    expect(osc52WriteDecision(fresh, "claude", false).decision).toBe("ask");
    expect(osc52WriteDecision(denied, "claude", false).decision).toBe("deny");

    // Non-agent program follows tab memory.
    expect(osc52WriteDecision(fresh, { program: "nvim", localLauncher: false }).decision).toBe("ask");
    expect(osc52WriteDecision(allowed, { program: "nvim", localLauncher: false }).decision).toBe("allow");
    expect(osc52WriteDecision(denied, { program: "nvim", localLauncher: false }).decision).toBe("deny");

    // Trusted local launcher overrides deny.
    expect(osc52WriteDecision(denied, { program: "claude", localLauncher: true }).decision).toBe("allow");
  });
});

describe("isLocalLauncher", () => {
  it("knows the local launchers by name or path, case-insensitively", () => {
    for (const fg of ["claude", "codex", "agy", "antigravity", "manvi", "cursor", "devcouncil", "grok", "/usr/local/bin/claude", "Claude"]) {
      expect(isLocalLauncher(fg)).toBe(true);
    }
  });

  it("is false for shells, ssh, a version number and an unknown foreground", () => {
    // Claude Code's own process name is its version; the backend's `agent` says it is Claude.
    for (const fg of ["zsh", "ssh", "2.1.332", "node", "gemini", "", "   ", null, undefined]) {
      expect(isLocalLauncher(fg)).toBe(false);
    }
  });
});

describe("createOsc52Gate", () => {
  function gate(foregrounds: Array<string | null | Error>, live = () => true) {
    const copied: string[] = [];
    const asks: boolean[] = [];
    const g = createOsc52Gate({
      readForeground: async () => {
        const next = foregrounds.length > 1 ? foregrounds.shift()! : foregrounds[0];
        if (next instanceof Error) throw next;
        return next;
      },
      copy: (text) => copied.push(text),
      onAskChange: (asking) => asks.push(asking),
      isLive: live,
    });
    return { g, copied, asks };
  }

  it("copies a local launcher's write without asking", async () => {
    const { g, copied, asks } = gate(["claude"]);
    await g.write("from claude");
    expect(copied).toEqual(["from claude"]);
    expect(asks).toEqual([]);
  });

  it("holds a write from anything else and copies it only after Allow", async () => {
    const { g, copied, asks } = gate(["ssh"]);
    await g.write("from a remote host");
    expect(copied).toEqual([]);
    expect(g.asking).toBe(true);
    expect(asks).toEqual([true]);
    g.answer("allow");
    expect(copied).toEqual(["from a remote host"]);
    expect(g.asking).toBe(false);
    await g.write("again");
    expect(copied).toEqual(["from a remote host", "again"]);
    expect(asks).toEqual([true, false]);
  });

  it("drops the held write on Block and every later one from this tab", async () => {
    const { g, copied } = gate(["ssh"]);
    await g.write("one");
    g.answer("deny");
    await g.write("two");
    expect(copied).toEqual([]);
    expect(g.asking).toBe(false);
  });

  it("keeps only the latest write while the question is open", async () => {
    const { g, copied, asks } = gate(["zsh"]);
    await g.write("first");
    await g.write("second");
    await g.write("third");
    expect(asks).toEqual([true]);
    g.answer("allow");
    expect(copied).toEqual(["third"]);
  });

  it("asks, never allows, when the foreground cannot be read", async () => {
    for (const fg of [null, new Error("context read timed out")]) {
      const { g, copied } = gate([fg]);
      await g.write("unknown writer");
      expect(copied).toEqual([]);
      expect(g.asking).toBe(true);
    }
  });

  it("drops a write that resolves after the tab is gone", async () => {
    let live = true;
    const copied: string[] = [];
    const g = createOsc52Gate({
      readForeground: async () => {
        live = false;
        return "claude";
      },
      copy: (text) => copied.push(text),
      onAskChange: () => {},
      isLive: () => live,
    });
    await g.write("late");
    expect(copied).toEqual([]);
  });

  it("still copies a launcher's write after this tab was blocked", async () => {
    const { g, copied } = gate(["ssh", "ssh", "claude"]);
    await g.write("remote");
    g.answer("deny");
    await g.write("remote again");
    await g.write("from claude");
    expect(copied).toEqual(["from claude"]);
  });

  it("reads the foreground once for a burst of writes and decides the newest", async () => {
    let release: (fg: string | null) => void = () => {};
    const reads = vi.fn(() => new Promise<string | null>((resolve) => (release = resolve)));
    const copied: string[] = [];
    const asks: boolean[] = [];
    const g = createOsc52Gate({ readForeground: reads, copy: (t) => copied.push(t), onAskChange: (a) => asks.push(a), isLive: () => true });
    const writes = ["one", "two", "three", "four", "five"].map((t) => g.write(t));
    expect(reads).toHaveBeenCalledTimes(1);
    release("ssh");
    await Promise.all(writes);
    expect(asks).toEqual([true]);
    g.answer("allow");
    expect(copied).toEqual(["five"]);
    // The next write after the burst starts a fresh read.
    const next = g.write("six");
    expect(reads).toHaveBeenCalledTimes(2);
    release("ssh");
    await next;
    expect(copied).toEqual(["five", "six"]);
  });

  it("ignores an answer when no question is open", () => {
    const { g, copied, asks } = gate(["ssh"]);
    g.answer("allow");
    expect(copied).toEqual([]);
    expect(asks).toEqual([]);
  });

  it("surfaces non-agent program names from Osc52Foreground and remembers Allow/Block per tab", async () => {
    const base = { busy: true, jobs: true, cwd: "/repo", repo_dir: "" };
    const ctx = parseTerminalContext({ ...base, process: "nvim", agent: null });
    const fg: Osc52Foreground = {
      program: foregroundProgram(ctx),
      localLauncher: isLocalLauncher(foregroundName(ctx)),
    };
    const copied: Array<{ text: string; program?: string | null }> = [];
    const asks: Array<{ asking: boolean; program?: string | null }> = [];
    const g = createOsc52Gate({
      readForeground: async () => fg,
      copy: (text, program) => copied.push({ text, program }),
      onAskChange: (asking, program) => asks.push({ asking, program }),
      isLive: () => true,
    });

    await g.write("yanked from nvim");
    expect(copied).toEqual([]);
    expect(asks).toEqual([{ asking: true, program: "nvim" }]);

    g.answer("allow");
    expect(copied).toEqual([{ text: "yanked from nvim", program: "nvim" }]);
    expect(asks).toEqual([
      { asking: true, program: "nvim" },
      { asking: false, program: null },
    ]);

    await g.write("second yank");
    expect(copied).toEqual([
      { text: "yanked from nvim", program: "nvim" },
      { text: "second yank", program: "nvim" },
    ]);
  });

  it("keeps a spoofed binary named claude untrusted when agent is null", async () => {
    const base = { busy: true, jobs: true, cwd: "/repo", repo_dir: "" };
    const ctx = parseTerminalContext({ ...base, process: "claude", agent: null });
    const fg: Osc52Foreground = {
      program: foregroundProgram(ctx),
      localLauncher: isLocalLauncher(foregroundName(ctx)),
    };
    expect(fg).toEqual({ program: "claude", localLauncher: false });

    const copied: Array<{ text: string; program?: string | null }> = [];
    const asks: Array<{ asking: boolean; program?: string | null }> = [];
    const g = createOsc52Gate({
      readForeground: async () => fg,
      copy: (text, program) => copied.push({ text, program }),
      onAskChange: (asking, program) => asks.push({ asking, program }),
      isLive: () => true,
    });

    await g.write("spoofed payload");
    expect(copied).toEqual([]);
    expect(g.asking).toBe(true);
    expect(asks).toEqual([{ asking: true, program: "claude" }]);

    g.answer("deny");
    await g.write("second spoofed payload");
    expect(copied).toEqual([]);
    expect(g.asking).toBe(false);
  });

  it("updates the displayed program name when another untrusted program writes while a prompt is open", async () => {
    const seq: Osc52Foreground[] = [
      { program: "nvim", localLauncher: false },
      { program: "tmux", localLauncher: false },
    ];
    const copied: Array<{ text: string; program?: string | null }> = [];
    const asks: Array<{ asking: boolean; program?: string | null }> = [];
    const g = createOsc52Gate({
      readForeground: async () => (seq.length > 1 ? seq.shift()! : seq[0]),
      copy: (text, program) => copied.push({ text, program }),
      onAskChange: (asking, program) => asks.push({ asking, program }),
      isLive: () => true,
    });

    await g.write("from nvim");
    await g.write("from tmux");
    expect(asks).toEqual([
      { asking: true, program: "nvim" },
      { asking: true, program: "tmux" },
    ]);
    g.answer("allow");
    expect(copied).toEqual([{ text: "from tmux", program: "tmux" }]);
  });
});

describe("createOsc52Gate across a restart", () => {
  it("drops a held write without answering, and keeps an answer already given", async () => {
    const copied: string[] = [];
    const asks: boolean[] = [];
    const g = createOsc52Gate({ readForeground: async () => "ssh", copy: (t) => copied.push(t), onAskChange: (a) => asks.push(a), isLive: () => true });
    await g.write("from the old process");
    expect(g.asking).toBe(true);
    g.discardHeld();
    expect(g.asking).toBe(false);
    expect(asks).toEqual([true, false]);
    g.answer("allow");
    expect(copied).toEqual([]);
    await g.write("new");
    g.answer("deny");
    g.discardHeld();
    await g.write("after restart");
    expect(copied).toEqual([]);
    expect(g.asking).toBe(false);
  });
});
