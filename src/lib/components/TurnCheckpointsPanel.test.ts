import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import TurnCheckpointsPanel from "./TurnCheckpointsPanel.svelte";

const source = readFileSync(new URL("./TurnCheckpointsPanel.svelte", import.meta.url), "utf8");

describe("TurnCheckpointsPanel", () => {
  it("compiles cleanly without Svelte warnings and wires restore + enable flows", () => {
    const { warnings } = compile(source, {
      generate: "client",
      filename: "TurnCheckpointsPanel.svelte",
    });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
    expect(source).toContain("getTurnCheckpointSettings");
    expect(source).toContain("saveTurnCheckpointSettings(true)");
    expect(source).toContain("waylode:open-settings");
    expect(source).toContain("restoreTurnCheckpoint");
    expect(source).toContain("isDirtyWorkingTreeRestoreError");
    // Guardrail: first confirmation always invokes force: false; force: true is
    // only reachable from the separate dirty-tree overwrite confirmation button.
    expect(source).toContain("runRestore(false)");
    expect(source).toContain("runRestore(true)");
    expect(source).toContain("Overwrite uncommitted changes");
    expect(source).toContain("restoreResult.op_snapshot_ref");
  });

  it("renders off-by-default empty state with Enable turn checkpoints and Open Settings CTAs when capture is off", () => {
    const { body } = render(TurnCheckpointsPanel, {
      props: {
        repoPath: "/tmp/repo",
        initialSettings: { enabled: false, supported: true, direct: true, mavi: false },
      },
    });
    expect(body).toContain('data-testid="turn-checkpoints-disabled-empty"');
    expect(body).toContain("Turn checkpoint capture is off by default.");
    expect(body).toContain("Enable turn checkpoints");
    expect(body).toContain("Open Settings");
    expect(body).not.toMatch(/data-testid="turn-checkpoints-enable-btn"[^>]*disabled/);
  });

  it("disables the inline Enable CTA with a note on hosts capture is not built for", () => {
    const { body } = render(TurnCheckpointsPanel, {
      props: {
        repoPath: "/tmp/repo",
        initialSettings: { enabled: false, supported: false, direct: true, mavi: false },
      },
    });
    expect(body).toContain('data-testid="turn-checkpoints-disabled-empty"');
    expect(body).toContain("available on macOS, Linux and Windows only");
    expect(body).toMatch(/data-testid="turn-checkpoints-enable-btn"[^>]*disabled/);
  });

  it("renders waiting-for-next-turn empty state when capture is enabled", () => {
    const { body } = render(TurnCheckpointsPanel, {
      props: {
        repoPath: "/tmp/repo",
        initialSettings: { enabled: true, supported: true, direct: false, mavi: false },
      },
    });
    expect(body).toContain('data-testid="turn-checkpoints-enabled-empty"');
    expect(body).toContain("No turn checkpoints recorded yet.");
    expect(body).toContain("Waiting for the next agent turn snapshot");
  });
});
