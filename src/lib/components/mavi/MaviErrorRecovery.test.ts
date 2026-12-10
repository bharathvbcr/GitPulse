/**
 * Error resilience and retry recovery for MaviView, MaviChanges, and the 16
 * Svelte components routed through `describeError`.
 */
import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import MaviView from "./MaviView.svelte";
import MaviChanges from "./MaviChanges.svelte";
import { describeError, INTERNAL_ERROR_COPY } from "../../ui/copy/describeFailure";
import { setProgrammingErrorSink } from "../../ui/formatError";
import { IpcError } from "../../ipc/invoke";
import { emptyThread } from "../../mavi/reduce";
import type { ThreadState } from "../../mavi/types";

const TARGET_COMPONENTS = [
  "src/lib/components/mavi/MaviView.svelte",
  "src/lib/components/mavi/MaviChanges.svelte",
  "src/lib/components/mavi/MaviModePicker.svelte",
  "src/lib/components/mavi/MaviChildTabs.svelte",
  "src/lib/components/mavi/MaviApproval.svelte",
  "src/lib/components/mavi/MaviComposer.svelte",
  "src/lib/components/mavi/MaviPane.svelte",
  "src/lib/components/mavi/MaviAgentsTable.svelte",
  "src/lib/components/mavi/MaviNewThread.svelte",
  "src/lib/components/mavi/MaviQuestion.svelte",
  "src/lib/components/settings/ModsSettingsSection.svelte",
  "src/lib/components/settings/ProfilesSettingsSection.svelte",
  "src/lib/components/CommandPalette.svelte",
  "src/lib/components/OperationBanner.svelte",
  "src/lib/components/TerminalSession.svelte",
  "src/lib/components/health/HostLoadLeases.svelte",
] as const;

afterEach(() => {
  setProgrammingErrorSink(null);
});

describe("describeError masking of runtime faults", () => {
  it("masks TypeError with INTERNAL_ERROR_COPY and reports the raw fault once to the sink", () => {
    const recorded: Array<{ source: string; err: unknown }> = [];
    setProgrammingErrorSink((source, err) => recorded.push({ source, err }));

    const fault = new TypeError("Cannot read properties of undefined (reading 'invoke')");
    expect(describeError(fault, "mavi:init")).toBe(INTERNAL_ERROR_COPY);
    expect(describeError(fault, "mavi:init")).toBe(INTERNAL_ERROR_COPY);
    expect(recorded).toHaveLength(1);
    expect(recorded[0]).toEqual({ source: "mavi:init", err: fault });
  });

  it("preserves backend IpcError and plain Error messages verbatim", () => {
    const ipc = new IpcError("unclassified", "The request timed out after 30 s without an answer");
    expect(describeError(ipc, "mavi:file-diff")).toBe("The request timed out after 30 s without an answer");
    expect(describeError(new Error("Host unreachable"), "mavi:init")).toBe("Host unreachable");
  });

  it("routes all 16 hardened Svelte components through describeError with no raw instanceof Error fallbacks", () => {
    for (const relPath of TARGET_COMPONENTS) {
      const source = readFileSync(new URL(`../../../../${relPath}`, import.meta.url), "utf8");
      expect(source, `${relPath} must import describeError`).toContain("describeError");
      expect(
        source,
        `${relPath} must not bypass describeError with raw instanceof Error ? ... : String(...)`,
      ).not.toMatch(/instanceof Error\s*\?\s*[a-zA-Z_$][\w$]*\.message\s*:\s*String\(/);
    }
  });
});

describe("MaviView init retry recovery", () => {
  it("renders MaviView without crashing and wires retryable initMavi() with disabled state and describeError", () => {
    const { body } = render(MaviView);
    expect(body).toContain('data-testid="mavi-view"');

    const source = readFileSync(new URL("./MaviView.svelte", import.meta.url), "utf8");
    expect(source).toContain("let retryingInit = $state(false);");
    expect(source).toContain("async function initMavi()");
    expect(source).toContain("if (retryingInit) return;");
    expect(source).toContain('initError = describeError(e, "mavi:init");');
    expect(source).toContain('data-testid="mavi-init-retry"');
    expect(source).toContain("disabled={retryingInit}");
    expect(source).toContain("onclick={() => void initMavi()}");
    expect(source).toContain("Try again");
  });
});

describe("MaviChanges diff retry recovery", () => {
  it("renders unattributed changes and wires force-retry loadPatch with Try again ghost button", () => {
    const thread: ThreadState = {
      ...emptyThread(),
      turn: 1,
      turnFiles: {
        1: {
          available: true,
          partial: false,
          reason: null,
          moved: [{ path: "src/charge.ts", code: " M" }],
        },
      },
    };

    const { body } = render(MaviChanges, {
      props: {
        thread,
        root: "/repo",
        sessionId: "mavi-1",
        focus: "src/charge.ts",
        onHide: vi.fn(),
      },
    });
    expect(body).toContain("src/charge.ts");
    expect(body).toContain("Other · Modified");

    const source = readFileSync(new URL("./MaviChanges.svelte", import.meta.url), "utf8");
    expect(source).toContain("async function loadPatch(change: FileChange, force = false)");
    expect(source).toContain('if (existing === "loading") return;');
    expect(source).toContain("if (!force && existing !== undefined) return;");
    expect(source).toContain('fetched[key] = { error: describeError(e, "mavi:file-diff") };');
    expect(source).toContain('data-testid="mavi-change-retry"');
    expect(source).toContain('data-variant="ghost"');
    expect(source).toContain("onclick={() => void loadPatch(change, true)}");
    expect(source).toContain("Try again");
  });
});
