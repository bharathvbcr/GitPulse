import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { stripTypeScriptTypes } from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { compileModule } from "svelte/compiler";
import { afterAll, describe, expect, it, vi } from "vitest";
import { ACTIVITY_PUBLISH_MS, createSessionActivity } from "./sessionActivity";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..", "..", "..");
const scratch = join(ROOT, "tmp");
mkdirSync(scratch, { recursive: true });
const work = mkdtempSync(join(scratch, "session-activity-reactivity-"));
afterAll(() => rmSync(work, { recursive: true, force: true }));

function compileCellsHelper(): string {
  const source = readFileSync(join(ROOT, "src/lib/terminal/sessionActivity.svelte.ts"), "utf8");
  const js = stripTypeScriptTypes(source, { mode: "strip" });
  const compiled = compileModule(js, {
    generate: "client",
    filename: "sessionActivity.svelte.js",
  });
  const helperPath = join(work, "sessionActivityCells.mjs");
  writeFileSync(helperPath, compiled.js.code);
  return helperPath;
}

const cellsHelperPath = compileCellsHelper();

function runClientReactivity(name: string, source: string): Record<string, unknown> {
  const compiled = compileModule(source, { generate: "client", filename: `${name}.svelte.js` });
  const file = join(work, `${name}.mjs`);
  writeFileSync(file, compiled.js.code);
  const out = execFileSync(process.execPath, ["--conditions=browser", file], {
    cwd: ROOT,
    encoding: "utf8",
    timeout: 60_000,
  });
  return JSON.parse(out.trim().split("\n").at(-1) ?? "{}");
}

describe("sessionActivity fine-grained Svelte 5 reactivity", () => {
  it("isolates session B deriveds when session A updates lastOutputAt or title across TerminalSession, TerminalPanel, and TaskBoard shapes", () => {
    const result = runClientReactivity(
      "isolation",
      `
      import { flushSync } from "svelte";
      import { createSessionActivityCells } from ${JSON.stringify(cellsHelperPath)};

      const cells = createSessionActivityCells();
      const ui = $state({ visible: true, section: "shell" });
      const counts = {
        terminalSessionA: 0,
        terminalSessionB: 0,
        terminalPanelB: 0,
        taskBoardB: 0,
        agentsViewAOutput: 0,
      };

      const stop = $effect.root(() => {
        // TerminalSession A structural derived
        const sessionA = $derived.by(() => {
          counts.terminalSessionA += 1;
          return cells.getStructural("pty-a")?.title ?? null;
        });
        // TerminalSession B structural derived
        const sessionB = $derived.by(() => {
          counts.terminalSessionB += 1;
          return cells.getStructural("pty-b")?.title ?? null;
        });
        // TerminalPanel B derived (reads structural + output only when visible && section === "agents")
        const panelB = $derived.by(() => {
          counts.terminalPanelB += 1;
          const act = cells.getStructural("pty-b");
          const outAt = ui.visible && ui.section === "agents" ? cells.getLastOutputAt("pty-b") : null;
          return { title: act?.title ?? null, outAt };
        });
        // TaskBoard derived watching session B only
        const boardB = $derived.by(() => {
          counts.taskBoardB += 1;
          return cells.getStructural("pty-b")?.attention ?? null;
        });
        // Agents lens output reader for session A (only active when section === "agents")
        const agentsA = $derived.by(() => {
          counts.agentsViewAOutput += 1;
          return ui.visible && ui.section === "agents" ? cells.getLastOutputAt("pty-a") : null;
        });

        $effect(() => { void sessionA; void sessionB; void panelB; void boardB; void agentsA; });
      });

      flushSync();
      const afterMount = { ...counts };

      // 1) Session A prints 10 times: ZERO structural re-runs anywhere, ZERO session B re-runs.
      for (let i = 1; i <= 10; i++) {
        cells.writeLastOutputAt("pty-a", 1000 + i * 1000);
        flushSync();
      }
      const afterOutputA = { ...counts };

      // 2) Session A changes title: ONLY terminalSessionA re-runs; session B deriveds stay at mount count.
      cells.writeStructural("pty-a", { lastOutputAt: null, title: "Running tests", attention: null });
      flushSync();
      const afterTitleA = { ...counts };

      // 3) Opening Agents lens subscribes agentsViewAOutput to session A's lastOutputAt; session B still untouched on A output.
      ui.section = "agents";
      flushSync();
      const beforeAgentsOutputA = { ...counts };
      cells.writeLastOutputAt("pty-a", 99_000);
      flushSync();
      const afterAgentsOutputA = { ...counts };

      console.log(JSON.stringify({
        afterMount,
        afterOutputA,
        afterTitleA,
        beforeAgentsOutputA,
        afterAgentsOutputA,
      }));
      stop();
      `,
    );

    expect(result.afterMount).toEqual({
      terminalSessionA: 1,
      terminalSessionB: 1,
      terminalPanelB: 1,
      taskBoardB: 1,
      agentsViewAOutput: 1,
    });
    // 10 output ticks on session A trigger ZERO re-runs for any structural reader or hidden Agents view.
    expect(result.afterOutputA).toEqual(result.afterMount);
    // Title change on session A re-runs ONLY terminalSessionA; all session B deriveds stay at 1.
    expect(result.afterTitleA).toEqual({
      terminalSessionA: 2,
      terminalSessionB: 1,
      terminalPanelB: 1,
      taskBoardB: 1,
      agentsViewAOutput: 1,
    });
    // With Agents lens visible, output on session A re-runs ONLY agentsViewAOutput — zero re-runs on session B.
    expect((result.afterAgentsOutputA as Record<string, number>).agentsViewAOutput).toBe(
      (result.beforeAgentsOutputA as Record<string, number>).agentsViewAOutput + 1,
    );
    expect((result.afterAgentsOutputA as Record<string, number>).terminalSessionB).toBe(1);
    expect((result.afterAgentsOutputA as Record<string, number>).terminalPanelB).toBe(
      (result.beforeAgentsOutputA as Record<string, number>).terminalPanelB,
    );
    expect((result.afterAgentsOutputA as Record<string, number>).taskBoardB).toBe(1);
  });

  it("performs zero full-map clones on throttled output ticks", () => {
    vi.useFakeTimers();
    try {
      let now = 10_000;
      const activity = createSessionActivity(() => now);
      activity.output("pty-a");
      activity.output("pty-b");
      now += ACTIVITY_PUBLISH_MS;
      vi.advanceTimersByTime(ACTIVITY_PUBLISH_MS);

      const snapshots: ReadonlyMap<string, unknown>[] = [];
      const stop = activity.subscribe((map) => snapshots.push(map));
      const initialRef = snapshots[0];

      for (let i = 0; i < 5; i += 1) {
        now += ACTIVITY_PUBLISH_MS;
        activity.output("pty-a");
        vi.advanceTimersByTime(ACTIVITY_PUBLISH_MS);
      }

      // Compatibility subscribers receive the backing map directly without cloning per tick.
      expect(snapshots.length).toBeGreaterThan(1);
      for (const ref of snapshots) {
        expect(ref).toBe(initialRef);
      }
      expect(activity.getLastOutputAt("pty-a")).toBe(now);
      stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("wires TerminalPanel, TerminalSession, and TaskBoard to fine-grained getters instead of whole-map $sessionActivity", () => {
    const panel = readFileSync(join(ROOT, "src/lib/components/TerminalPanel.svelte"), "utf8");
    const session = readFileSync(join(ROOT, "src/lib/components/TerminalSession.svelte"), "utf8");
    const board = readFileSync(join(ROOT, "src/lib/components/TaskBoard.svelte"), "utf8");

    expect(panel).not.toContain("$sessionActivity");
    expect(panel).toContain("sessionActivity.getStructural(");
    expect(panel).toContain("sessionActivity.getLastOutputAt(");

    expect(session).not.toContain("$sessionActivity");
    expect(session).toContain("sessionActivity.getStructural(");
    expect(session).toContain("sessionActivity.peek(");

    expect(board).not.toContain("$sessionActivity");
    expect(board).toContain("sessionActivity.getStructural(");
  });
});
