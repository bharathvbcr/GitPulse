import { afterEach, describe, expect, it } from "vitest";
import { get } from "svelte/store";
import {
  closePushRecovery,
  isProtectedBranchName,
  isPushRecoveryOpen,
  openForcePushConfirm,
  openPushRejected,
  parsePushNonFastForwardDetail,
  pushRecoveryState,
  recordPushRecoveryRefusal,
} from "./pushRecoveryStore";

describe("pushRecoveryStore", () => {
  afterEach(() => {
    closePushRecovery();
  });

  it("parses structured PushNonFastForward detail without inspecting stderr strings", () => {
    expect(
      parsePushNonFastForwardDetail({
        branch: "feat/amend",
        remote: "upstream",
        is_default: false,
        is_protected: false,
        stale_lease: false,
      }),
    ).toEqual({
      branch: "feat/amend",
      remote: "upstream",
      is_default: false,
      is_protected: false,
      stale_lease: false,
    });

    // is_default implies is_protected even if is_protected was omitted.
    expect(
      parsePushNonFastForwardDetail({
        branch: "main",
        remote: "origin",
        is_default: true,
        is_protected: false,
        stale_lease: true,
      }),
    ).toEqual({
      branch: "main",
      remote: "origin",
      is_default: true,
      is_protected: true,
      stale_lease: true,
    });

    // Non-object detail falls back safely.
    expect(
      parsePushNonFastForwardDetail(null, { branch: "feat/x", remote: "origin" }),
    ).toEqual({
      branch: "feat/x",
      remote: "origin",
      is_default: false,
      is_protected: false,
      stale_lease: false,
    });
  });

  it("identifies default and protected branch names", () => {
    expect(isProtectedBranchName("main")).toBe(true);
    expect(isProtectedBranchName("MASTER")).toBe(true);
    expect(isProtectedBranchName("develop")).toBe(true);
    expect(isProtectedBranchName("production")).toBe(true);
    expect(isProtectedBranchName("feat/custom", true)).toBe(true);
    expect(isProtectedBranchName("feat/custom", false)).toBe(false);
  });

  it("opens rejected recovery preserving the exact MutationTarget", () => {
    const target = { tabId: "tab-1", path: "/r/a" };
    openPushRejected(
      {
        branch: "feat/amend",
        remote: "origin",
        is_default: false,
        is_protected: false,
        stale_lease: false,
      },
      { target, remote: undefined, branch: "feat/amend" },
    );

    expect(isPushRecoveryOpen()).toBe(true);
    const state = get(pushRecoveryState);
    expect(state?.mode).toBe("rejected");
    expect(state?.branch).toBe("feat/amend");
    expect(state?.remote).toBe("origin");
    expect(state?.target).toEqual(target);
    expect(state?.staleLease).toBe(false);
    expect(state?.isProtected).toBe(false);
  });

  it("opens confirm-force and marks protected branches", () => {
    openForcePushConfirm({
      branch: "main",
      remote: "origin",
      isDefault: true,
      target: { tabId: "tab-2", path: "/r/b" },
    });

    const state = get(pushRecoveryState);
    expect(state?.mode).toBe("confirm-force");
    expect(state?.isDefault).toBe(true);
    expect(state?.isProtected).toBe(true);
  });

  it("records policy denial refusal on the active request and ignores stale ids", () => {
    openForcePushConfirm({
      branch: "feat/x",
      target: { tabId: "tab-1", path: "/r/a" },
    });
    const first = get(pushRecoveryState)!;

    recordPushRecoveryRefusal(first.id + 99, "stale");
    expect(get(pushRecoveryState)?.forceBlocked).toBeUndefined();

    recordPushRecoveryRefusal(first.id, "command.force_push: Force pushes are not allowed.");
    const updated = get(pushRecoveryState);
    expect(updated?.forceBlocked).toBe(true);
    expect(updated?.refusalMessage).toContain("command.force_push");
  });
});
