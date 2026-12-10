import { describe, expect, it, vi } from "vitest";
import { createOsc7501Origin } from "./osc7501Origin";
import type { AgentOscStatus } from "./commandBlocks";

const blocked: AgentOscStatus = { state: "blocked", detail: "Approve migration?" };
const working: AgentOscStatus = { state: "working", detail: null };

function deferred() {
  let release: (fg: string | null) => void = () => {};
  const read = vi.fn(() => new Promise<string | null>((resolve) => (release = resolve)));
  return { read, release: (fg: string | null) => release(fg) };
}

describe("createOsc7501Origin", () => {
  it("marks a status local only when a local agent holds the foreground", async () => {
    for (const [fg, local] of [
      ["claude", true],
      ["antigravity", true],
      ["ssh", false],
      ["zsh", false],
      [null, false],
    ] as const) {
      const shown: Array<AgentOscStatus | null> = [];
      const origin = createOsc7501Origin({
        readForeground: async () => fg,
        emit: (s) => shown.push(s),
        isLive: () => true,
      });
      origin.onStatus(blocked);
      await Promise.resolve();
      await Promise.resolve();
      expect(shown, String(fg)).toEqual([{ ...blocked, local }]);
    }
  });

  it("treats a failed foreground read as not local", async () => {
    const shown: Array<AgentOscStatus | null> = [];
    const origin = createOsc7501Origin({
      readForeground: async () => {
        throw new Error("context read timed out");
      },
      emit: (s) => shown.push(s),
      isLive: () => true,
    });
    origin.onStatus(blocked);
    await new Promise((r) => setTimeout(r, 0));
    expect(shown).toEqual([{ ...blocked, local: false }]);
  });

  it("reads once for a burst and shows the newest", async () => {
    const { read, release } = deferred();
    const shown: Array<AgentOscStatus | null> = [];
    const origin = createOsc7501Origin({
      readForeground: read,
      emit: (s) => shown.push(s),
      isLive: () => true,
    });
    origin.onStatus(blocked);
    origin.onStatus(working);
    origin.onStatus(blocked);
    expect(read).toHaveBeenCalledTimes(1);
    release("claude");
    await new Promise((r) => setTimeout(r, 0));
    expect(shown).toEqual([{ ...blocked, local: true }]);
  });

  it("shows a clear at once, and a read still running does not bring the status back", async () => {
    const { read, release } = deferred();
    const shown: Array<AgentOscStatus | null> = [];
    const origin = createOsc7501Origin({
      readForeground: read,
      emit: (s) => shown.push(s),
      isLive: () => true,
    });
    origin.onStatus(blocked);
    origin.onStatus(null);
    expect(shown).toEqual([null]);
    release("claude");
    await new Promise((r) => setTimeout(r, 0));
    expect(shown).toEqual([null]);
  });

  it("shows nothing once the tab is gone", async () => {
    let live = true;
    const shown: Array<AgentOscStatus | null> = [];
    const origin = createOsc7501Origin({
      readForeground: async () => {
        live = false;
        return "claude";
      },
      emit: (s) => shown.push(s),
      isLive: () => live,
    });
    origin.onStatus(blocked);
    await new Promise((r) => setTimeout(r, 0));
    expect(shown).toEqual([]);
  });
});
