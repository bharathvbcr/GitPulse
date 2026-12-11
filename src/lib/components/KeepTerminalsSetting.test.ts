import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));
vi.mock("../platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../platform")>()),
  isTauri: () => true,
}));

const { loadAgentDefaults, resetAgentDefaultsForTests } = await import("../stores/agentDefaultsStore");
const { resetHostPlatformForTests } = await import("../stores/platformStore");
const { keepsTerminalsRunning, withKeepTerminalsRunning } = await import("../terminal/agentDefaults");
const { default: KeepTerminalsSetting } = await import("./KeepTerminalsSetting.svelte");

const source = readFileSync(new URL("./KeepTerminalsSetting.svelte", import.meta.url), "utf8");

beforeEach(() => {
  invoke.mockReset();
  resetAgentDefaultsForTests();
  resetHostPlatformForTests();
});

describe("KeepTerminalsSetting", () => {
  it("compiles cleanly without Svelte warnings and wires through agentDefaults helpers", () => {
    const { warnings } = compile(source, { generate: "client", filename: "KeepTerminalsSetting.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
    expect(source).toContain("keepsTerminalsRunning(view.defaults)");
    expect(source).toContain("withKeepTerminalsRunning(view.defaults, next)");
  });

  it("renders checked by default when keep_terminals_running is absent alongside host and managed status", async () => {
    invoke.mockResolvedValue({
      defaults: { permission: {} },
      modes: ["edit"],
      launchers: ["claude"],
    });
    await loadAgentDefaults();

    const { body } = render(KeepTerminalsSetting, {
      props: {
        active: false,
        initialBackend: {
          backend: "host",
          trouble: [],
          managed: {
            requested: true,
            hosted: true,
            detail: "Managed agent runs are kept running when Waylode quits, and the next launch picks them up.",
          },
        },
      },
    });

    expect(body).toContain("Keep managed agent runs running when Waylode quits");
    expect(body).toContain('aria-checked="true"');
    expect(body).toContain('data-testid="keep-terminals-note"');
    expect(body).toContain("held by the terminal host (survive quit and crash)");
    expect(body).toContain('data-testid="keep-managed-status"');
    expect(body).toContain("Managed agent runs are kept running when Waylode quits");
    expect(body).not.toContain('data-testid="keep-terminals-trouble"');
    expect(body).not.toContain('data-testid="keep-terminals-backend-error"');
  });

  it("renders unchecked when keep_terminals_running is explicitly false and saves opt-out/opt-in payloads cleanly", async () => {
    invoke.mockResolvedValue({
      defaults: { permission: { claude: "edit" }, keep_terminals_running: false },
      modes: ["edit"],
      launchers: ["claude"],
    });
    await loadAgentDefaults();

    const { body } = render(KeepTerminalsSetting, {
      props: {
        active: false,
        initialBackend: {
          backend: "host",
          trouble: [],
          managed: {
            requested: false,
            hosted: false,
            detail: "Managed agent runs end when Waylode quits.",
          },
        },
      },
    });

    expect(body).toContain('aria-checked="false"');
    expect(body).toContain("Managed agent runs end when Waylode quits.");

    const optOut = withKeepTerminalsRunning({ permission: { claude: "edit" } }, false);
    expect(optOut).toEqual({ permission: { claude: "edit" }, keep_terminals_running: false });
    expect(keepsTerminalsRunning(optOut)).toBe(false);

    const optIn = withKeepTerminalsRunning(optOut, true);
    expect(optIn).toEqual({ permission: { claude: "edit" } });
    expect(keepsTerminalsRunning(optIn)).toBe(true);
  });

  it("renders host trouble notices and backend read errors without summarizing them away", () => {
    const withTrouble = render(KeepTerminalsSetting, {
      props: {
        active: false,
        initialBackend: {
          backend: "host",
          trouble: ["Another version's terminal host holds 2 sessions (build 1.98.0)."],
        },
      },
    }).body;
    expect(withTrouble).toContain('data-testid="keep-terminals-trouble"');
    expect(withTrouble).toContain("Another version's terminal host holds 2 sessions (build 1.98.0).");

    const withError = render(KeepTerminalsSetting, {
      props: {
        active: false,
        initialBackendError: "host timed out",
      },
    }).body;
    expect(withError).toContain('data-testid="keep-terminals-backend-error"');
    expect(withError).toContain("Couldn't read which process holds the terminals. host timed out");
  });

  it("explains in-process behavior cleanly on Windows without claiming terminals run in waylode-ptyd", () => {
    resetHostPlatformForTests({
      os: "windows",
      dock_hiding: false,
      browser_sessions: false,
      native_material: false,
      liquid_glass: false,
      high_refresh: false,
    });
    const { body } = render(KeepTerminalsSetting, {
      props: {
        active: false,
        initialBackend: { backend: "in-process", trouble: [] },
      },
    });
    expect(body).toContain("On Windows, terminal sessions run inside Waylode and end when Waylode quits.");
    expect(body).toContain("held in-process (end when Waylode quits)");
    expect(body).not.toContain("Terminal sessions run in a separate host process");
    expect(body).not.toContain("gitpulse-ptyd");
  });

  it("keeps waylode-ptyd out of the primary note and inside a collapsed Technical details disclosure", () => {
    const { body } = render(KeepTerminalsSetting, {
      props: {
        active: false,
        initialBackend: { backend: "host", trouble: [] },
      },
    });
    const noteMatch = body.match(/data-testid="keep-terminals-note"[^>]*>([\s\S]*?)<\/p>/);
    expect(noteMatch).not.toBeNull();
    expect(noteMatch![1]).not.toContain("waylode-ptyd");

    const detailsMatch = body.match(/<details[^>]*data-testid="keep-terminals-technical-details"[^>]*>([\s\S]*?)<\/details>/);
    expect(detailsMatch).not.toBeNull();
    expect(detailsMatch![0]).not.toMatch(/<details[^>]*\bopen\b/);
    expect(detailsMatch![1]).toContain("Technical details");
    expect(detailsMatch![1]).toContain("waylode-ptyd");
  });
});
