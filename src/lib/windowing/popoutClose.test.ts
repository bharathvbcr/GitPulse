import { describe, expect, it, vi } from "vitest";
import {
  handlePopoutCloseRequest,
  parsePopoutClosePayload,
  popoutClosePrompt,
} from "./popoutClose";

describe("popoutClose", () => {
  it("validates popout-close-requested payloads at the boundary", () => {
    expect(
      parsePopoutClosePayload({ liveCount: 2, protectedCount: 1, unprotectedCount: 1 }),
    ).toEqual({ liveCount: 2, protectedCount: 1, unprotectedCount: 1 });
    expect(parsePopoutClosePayload(null)).toBeNull();
    expect(parsePopoutClosePayload({ liveCount: -1, protectedCount: 0, unprotectedCount: 0 })).toBeNull();
    expect(parsePopoutClosePayload({ liveCount: "2", protectedCount: 0, unprotectedCount: 2 })).toBeNull();
  });

  it("formats singular, plural, and protected-session confirmation copy", () => {
    const single = popoutClosePrompt({ liveCount: 1, protectedCount: 0, unprotectedCount: 1 });
    expect(single.title).toBe("Close detached terminal?");
    expect(single.message).toContain("1 active terminal session is running");
    expect(single.confirmLabel).toBe("Keep running");
    expect(single.alternateLabel).toBe("Stop and close");

    const multiProtected = popoutClosePrompt({ liveCount: 3, protectedCount: 1, unprotectedCount: 2 });
    expect(multiProtected.title).toBe("Close 3 detached terminals?");
    expect(multiProtected.message).toContain("3 active terminal sessions are running");
    expect(multiProtected.message).toContain("1 protected session will stay running");
  });

  it("invokes cmd_terminal_detach_window when the user chooses Keep running", async () => {
    const invoke = vi.fn().mockResolvedValue(2);
    const choose = vi.fn().mockResolvedValue("confirm");

    const outcome = await handlePopoutCloseRequest(
      { liveCount: 2, protectedCount: 0, unprotectedCount: 2 },
      { invoke, choose },
    );

    expect(outcome).toBe("detached");
    expect(choose).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith("cmd_terminal_detach_window");
  });

  it("invokes cmd_terminal_close_window_sessions when the user chooses Stop and close", async () => {
    const invoke = vi.fn().mockResolvedValue({ stopped: 1, detachedProtected: 1 });
    const choose = vi.fn().mockResolvedValue("alternate");

    const outcome = await handlePopoutCloseRequest(
      { liveCount: 2, protectedCount: 1, unprotectedCount: 1 },
      { invoke, choose },
    );

    expect(outcome).toBe("stopped");
    expect(choose).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith("cmd_terminal_close_window_sessions");
  });

  it("does not invoke any backend command when the user cancels or when zero sessions are live", async () => {
    const invoke = vi.fn();
    const choose = vi.fn().mockResolvedValue(null);

    expect(
      await handlePopoutCloseRequest(
        { liveCount: 1, protectedCount: 0, unprotectedCount: 1 },
        { invoke, choose },
      ),
    ).toBe("cancelled");
    expect(invoke).not.toHaveBeenCalled();

    expect(
      await handlePopoutCloseRequest(
        { liveCount: 0, protectedCount: 0, unprotectedCount: 0 },
        { invoke, choose },
      ),
    ).toBe("cancelled");
    expect(choose).toHaveBeenCalledTimes(1);
    expect(invoke).not.toHaveBeenCalled();
  });
});
