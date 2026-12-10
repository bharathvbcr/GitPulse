import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { diagnostics } from "../diagnostics/diagnostics";
import { IpcError } from "../ipc/invoke";
import { INTERNAL_ERROR_COPY } from "../ui/formatError";
import {
  MAVI_STARTUP_BASE_DELAY_MS,
  MAVI_STARTUP_MAX_RETRIES,
  MaviError,
  classifyMaviError,
  createMaviFailure,
  formatMaviError,
  formatMaviFailureLine,
  openMaviDiagnostics,
  shouldAutoRetryStartup,
  startupRetryDelayMs,
  toMaviError,
} from "./errors";

beforeEach(() => {
  diagnostics.clear();
});

describe("classifyMaviError", () => {
  it("classifies transient, host_unavailable, action_failed, and internal_fault errors", () => {
    expect(classifyMaviError(new TypeError("Cannot read properties of undefined"))).toBe("internal_fault");
    expect(classifyMaviError(new ReferenceError("missingVar is not defined"))).toBe("internal_fault");
    expect(classifyMaviError(new RangeError("Maximum call stack size exceeded"))).toBe("internal_fault");
    expect(classifyMaviError(new SyntaxError("Unexpected token"))).toBe("internal_fault");

    expect(classifyMaviError(new IpcError("deferred_under_load", "Busy right now"))).toBe("transient");
    expect(classifyMaviError(new Error("Request timed out after 30s"))).toBe("transient");
    expect(classifyMaviError(new Error("A turn is still running; send this when it ends."))).toBe("transient");

    expect(classifyMaviError(new Error("Connection refused"))).toBe("host_unavailable");
    expect(classifyMaviError("SSH unreachable: host closed connection")).toBe("host_unavailable");
    expect(classifyMaviError("Host daemon not running", "cmd_mavi_list")).toBe("host_unavailable");

    expect(classifyMaviError(new Error("The agent has ended."))).toBe("action_failed");
    expect(classifyMaviError({ message: "Permission denied for path" })).toBe("action_failed");
  });
});

describe("bounded startup backoff", () => {
  it("caps automatic startup retries at 3 attempts with exponential backoff", () => {
    expect(MAVI_STARTUP_MAX_RETRIES).toBe(3);
    expect(startupRetryDelayMs(0)).toBeNull();
    expect(startupRetryDelayMs(1)).toBe(MAVI_STARTUP_BASE_DELAY_MS);
    expect(startupRetryDelayMs(2)).toBe(MAVI_STARTUP_BASE_DELAY_MS * 2);
    expect(startupRetryDelayMs(3)).toBe(MAVI_STARTUP_BASE_DELAY_MS * 4);
    expect(startupRetryDelayMs(4)).toBeNull();
    expect(startupRetryDelayMs(-1)).toBeNull();
  });

  it("only auto-retries transient and host_unavailable failures while under the cap", () => {
    expect(shouldAutoRetryStartup("host_unavailable", 0)).toBe(true);
    expect(shouldAutoRetryStartup("transient", 2)).toBe(true);
    expect(shouldAutoRetryStartup("host_unavailable", 3)).toBe(false);
    expect(shouldAutoRetryStartup("transient", 3)).toBe(false);
    expect(shouldAutoRetryStartup("action_failed", 0)).toBe(false);
    expect(shouldAutoRetryStartup("internal_fault", 0)).toBe(false);
  });
});

describe("Diagnostics single-entry logging & UI_RULES §3 copy", () => {
  it("records a JavaScript runtime fault in Diagnostics under 'mavi' exactly once even when formatted multiple times", () => {
    const fault = new TypeError("Cannot read properties of undefined (reading 'invoke')");

    const maviErr = toMaviError(fault, "cmd_mavi_events");
    expect(maviErr).toBeInstanceOf(MaviError);
    expect(maviErr.kind).toBe("internal_fault");
    expect(maviErr.message).toBe(INTERNAL_ERROR_COPY);

    // Passing the same fault or wrapped MaviError again must never add a second Diagnostics entry.
    expect(toMaviError(maviErr)).toBe(maviErr);
    expect(formatMaviError(fault, "cmd_mavi_events")).toBe(INTERNAL_ERROR_COPY);
    const failure = createMaviFailure({ verb: "load", object: "the conversation" }, fault, {
      retryKey: "replay",
      command: "cmd_mavi_events",
    });
    expect(failure.copy.headline).toBe("Couldn't load the conversation.");
    expect(failure.copy.detail).toBe(INTERNAL_ERROR_COPY);
    expect(failure.copy.retryLabel).toBe("Try again");

    const line = formatMaviFailureLine({ verb: "load", object: "the conversation" }, fault, "cmd_mavi_events");
    expect(line).toContain("Couldn't load the conversation.");
    expect(line).toContain("Diagnostics");

    const entries = get(diagnostics).filter((entry) => entry.source === "mavi");
    expect(entries).toHaveLength(1);
    expect(entries[0]!.severity).toBe("error");
    expect(entries[0]!.message).toContain("Cannot read properties of undefined");
  });

  it("formats object-shaped IPC rejections without [object Object]", () => {
    const formatted = formatMaviError({ code: "E_DIFF", message: "git diff timed out" }, "cmd_mavi_file_diff");
    expect(formatted).toBe("git diff timed out");
    expect(formatted).not.toContain("[object Object]");
  });

  it("dispatches gitpulse:diagnostics when openMaviDiagnostics is called", () => {
    const dispatchEvent = vi.fn();
    vi.stubGlobal("window", { dispatchEvent });
    openMaviDiagnostics();
    expect(dispatchEvent).toHaveBeenCalledTimes(1);
    expect((dispatchEvent.mock.calls[0]![0] as CustomEvent).type).toBe("gitpulse:diagnostics");
    vi.unstubAllGlobals();
  });
});
