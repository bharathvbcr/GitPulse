// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import { readFileSync } from "node:fs";

const wave = vi.hoisted(() => ({ record: null as unknown }));
vi.mock("../workbench/waveHost", () => ({
  beginWave: vi.fn(), resumeLeftover: vi.fn(), stopLeftover: vi.fn(), stopUnreadable: vi.fn(), leftoverWave: vi.fn(async () => ({ left: null, unreadable: [], complete: true })),
  currentWave: () => (wave.record ? { record: () => wave.record, finished: new Promise(() => {}), cancel: async () => {} } : null),
}));
const { default: WavePanel } = await import("./WavePanel.svelte");

const html = (repositoryId: string | null) => render(WavePanel, { props: { repositoryId } }).body;
const running = (members: unknown[], over: Record<string, unknown> = {}) => ({ v: 1, id: "w", repositoryId: "repo-1", n: 3, batchesLeft: 1, batch: 1, state: "running", members, attempted: [], note: "", seq: 1, ...over });
const member = (phase: string, detail = "") => ({ taskId: "a", title: "Fix the crash", phase, runId: "r", requestId: "q", cwd: null, head: null, detail, startedAt: 1 });

describe("WavePanel", () => {
  it("offers Start with the default size, bounded, and says why it is off without a repository board", () => {
    wave.record = null;
    const on = html("repo-1");
    expect(on).toContain('data-testid="wave-start"');
    expect(on).toMatch(/data-testid="wave-size"[^>]*max="5"|max="5"[^>]*data-testid="wave-size"/);
    expect(on).not.toMatch(/data-testid="wave-start"[^>]*disabled/);
    const off = html(null);
    expect(off).toMatch(/disabled[^>]*data-testid="wave-start"|data-testid="wave-start"[^>]*disabled/);
    expect(off).toContain("Choose a repository board");
  });

  it("shows Stop, not Start, while a wave runs, and says nothing is pushed", () => {
    wave.record = running([member("running")]);
    const body = html("repo-1");
    expect(body).toContain('data-testid="wave-stop"');
    expect(body).not.toContain('data-testid="wave-start"');
    expect(body).toContain("Nothing is pushed.");
  });

  it("shows a held task with its reason, so a degraded verdict or a conflict is never hidden", () => {
    wave.record = running([member("held", "Verification degraded; this is not a pass, so it is left for review.")], { state: "done" });
    const body = html("repo-1");
    expect(body).toContain('data-phase="held"');
    expect(body).toContain("Held for review");
    expect(body).toContain("this is not a pass");
  });

  it("names the repository it is for, and never shows another repository's wave as this one's", () => {
    wave.record = running([member("running")], { repositoryId: "repo-other" });
    const body = html("repo-1");
    expect(body).toContain('data-testid="wave-repo"');
    expect(body).toContain("in repo-1");
    expect(body).toContain('data-testid="wave-foreign"');
    expect(body).toMatch(/running in repo-other, not in repo-1/);
    expect(body).not.toContain('data-testid="wave-member"');
    expect(body).not.toContain('data-testid="wave-state"');
    // Its own repository still shows it plainly.
    expect(html("repo-other")).toContain('data-testid="wave-member"');
    // With no repository board chosen, nothing is claimed for a wave elsewhere.
    expect(html(null)).toContain('data-testid="wave-foreign"');
  });

  it("shows why a wave refused to start from a partial board, and offers the unchecked-ranking opt-in", () => {
    wave.record = running([], { state: "refused", batch: 0, note: "Nothing was launched: 385 open tasks' links were not read, so a blocker may be among what was not read." });
    const body = html("repo-1");
    expect(body).toContain("Refused to start from a partial ranking");
    expect(body).toMatch(/385 open tasks(&#39;|') links were not read/);
    expect(body).toContain('data-testid="wave-accept-unchecked"');
    // The box's accessible name also contains "checked", so match the attribute itself.
    expect(body).not.toMatch(/data-testid="wave-accept-unchecked"[^>]*\schecked[\s=>/]/);
  });

  it("does not call a wave that refused its second batch one that never started", () => {
    wave.record = running([member("merged")], { state: "refused", batch: 1, batchesLeft: 1, note: "Nothing was launched: the board was only partly read." });
    const body = html("repo-1");
    expect(body).not.toContain("Not started");
    expect(body).toContain("Refused to start from a partial ranking: batch 1");
  });

  it("says which priority filter the wave asks with, and labels a member whose merge is being re-verified", () => {
    wave.record = running([member("verifying_merge")]);
    const any = html("repo-1");
    expect(any).toContain("Verifying the merge");
    expect(any).toMatch(/data-testid="wave-priority"[^>]*>Asks for tasks of any priority/);
    const urgent = render(WavePanel, { props: { repositoryId: "repo-1", maxPriority: 0 } }).body;
    expect(urgent).toMatch(/data-testid="wave-priority"[^>]*>Asks for tasks at priority Urgent or higher/);
  });

  it("begins a wave only in answer to a click: Start, or Resume on one left running", () => {
    const panel = readFileSync(new URL("./WavePanel.svelte", import.meta.url), "utf8");
    // Each call that begins a wave has one place, in the function its button calls, and nothing else calls that function.
    for (const [call, handler, button] of [["await beginWave(", "start", "wave-start"], ["await resumeLeftover(", "resume", "wave-left-resume"], ["await stopLeftover(", "stopLeft", "wave-left-stop"], ["await stopUnreadable(", "clear", "wave-unreadable-stop"]]) {
      expect(panel.split(call), call).toHaveLength(2);
      const body = panel.slice(panel.indexOf(`async function ${handler}()`));
      expect(body.slice(0, body.indexOf("\n  }\n")), call).toContain(call);
      expect(panel.match(new RegExp(`\\b${handler}\\(\\)`, "g")), handler).toHaveLength(2);
      expect(panel).toMatch(new RegExp(`onclick=\\{\\(\\) => void ${handler}\\(\\)\\}[^>]*data-testid="${button}"|onclick=\\{\\(\\) => void ${handler}\\(\\)\\}[\\s\\S]{0,400}?data-testid="${button}"`));
    }
  });

  it("is mounted on the board beside Suggest next, scoped to the repository board only", () => {
    const board = readFileSync(new URL("./TaskBoard.svelte", import.meta.url), "utf8");
    // And bounded by the priority ceiling Suggest next is set to, which its note and its asks read.
    expect(board).toContain('<WavePanel {active} repositoryId={scope.kind === "repository" ? scope.id : null} maxPriority={suggestPriority} />');
  });
});
