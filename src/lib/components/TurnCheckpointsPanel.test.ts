import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";

const invoke = vi.fn();
vi.mock("../ipc/invoke", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));
vi.mock("../platform", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../platform")>();
  return {
    ...actual,
    isTauri: () => true,
  };
});

const {
  loadTurnCheckpointSettings,
  resetTurnCheckpointsStoreForTests,
  setTurnCheckpointsEnabled,
} = await import("../stores/turnCheckpointsStore");
const { default: TurnCheckpointsPanel } = await import("./TurnCheckpointsPanel.svelte");

const source = readFileSync(new URL("./TurnCheckpointsPanel.svelte", import.meta.url), "utf8");

beforeEach(() => {
  invoke.mockReset();
  resetTurnCheckpointsStoreForTests();
});

describe("TurnCheckpointsPanel", () => {
  it("compiles cleanly without Svelte warnings", () => {
    const { warnings } = compile(source, {
      generate: "client",
      filename: "TurnCheckpointsPanel.svelte",
    });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
  });

  it("wires capture toggle, inline restore confirmation, dirty-tree force retry, repo refresh, and undo", () => {
    expect(source).toContain("restoreTurnCheckpoint");
    expect(source).toContain("undoTurnCheckpointRestore");
    expect(source).toContain("repoStore.refresh");
    expect(source).toContain("Overwrite uncommitted changes");
    expect(source).toContain("Confirm restore");
    expect(source).toContain("Undo restore");
    expect(source).toContain("op_snapshot_seq");
    expect(source).toContain("isDirtyWorktreeError");
  });

  it("renders inline capture toggle row synchronized with turnCheckpointsStore", async () => {
    const offHtml = render(TurnCheckpointsPanel, { props: { repoPath: "/tmp/repo" } }).body;
    expect(offHtml).toContain("Capture turn checkpoints");
    expect(offHtml).toContain('aria-checked="false"');
    expect(offHtml).toContain("Turn checkpoint capture is off.");

    invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "cmd_turn_checkpoint_settings") return { enabled: true };
      if (cmd === "cmd_turn_checkpoint_settings_save") {
        return { enabled: (args?.settings as { enabled: boolean })?.enabled ?? false };
      }
      return undefined;
    });

    await loadTurnCheckpointSettings();
    const onHtml = render(TurnCheckpointsPanel, { props: { repoPath: "/tmp/repo" } }).body;
    expect(onHtml).toContain('aria-checked="true"');
    expect(onHtml).toContain("No turn checkpoints recorded yet.");

    await setTurnCheckpointsEnabled(false);
    const backOffHtml = render(TurnCheckpointsPanel, { props: { repoPath: "/tmp/repo" } }).body;
    expect(backOffHtml).toContain('aria-checked="false"');
  });
});
