import { describe, expect, it } from "vitest";
import { IpcError } from "../ipc/invoke";
import { isSignInRequired, refusalMessage, snapshotRefusal } from "./availability";
import type { SnapshotClient } from "./client";

const SIGN_IN_REQUIRED =
  "Sign in required · Labs feature 'snapshot_import' requires GitHub sign-in (Testing — paywall pending).";

const client = (list: SnapshotClient["list"]): SnapshotClient => ({
  pickBundle: async () => null,
  exportLane: async () => {
    throw new Error("unused");
  },
  importBundle: async () => {
    throw new Error("unused");
  },
  list,
  review: async () => {
    throw new Error("unused");
  },
  accept: async () => {
    throw new Error("unused");
  },
  reject: async () => {},
});

describe("snapshotRefusal", () => {
  it("is null only when the backend answered the gated read", async () => {
    expect(await snapshotRefusal(client(async () => []), "/repo")).toBeNull();
  });

  it("passes the backend's own words through, whatever shape the rejection has", async () => {
    expect(await snapshotRefusal(client(() => Promise.reject({ kind: "error", message: SIGN_IN_REQUIRED })), "/r")).toBe(
      SIGN_IN_REQUIRED,
    );
    expect(await snapshotRefusal(client(() => Promise.reject(new Error(SIGN_IN_REQUIRED))), "/r")).toBe(
      SIGN_IN_REQUIRED,
    );
    expect(await snapshotRefusal(client(() => Promise.reject("untrusted")), "/r")).toBe("untrusted");
  });

  it("asks about the repository it was given", async () => {
    const seen: string[] = [];
    await snapshotRefusal(client(async (path) => (seen.push(path), [])), "/some/repo");
    expect(seen).toEqual(["/some/repo"]);
  });

  it("a failure to ask is a refusal, never a pass", async () => {
    expect(refusalMessage({})).not.toBe("");
    expect(await snapshotRefusal(client(() => Promise.reject(undefined)), "/r")).toBe("undefined");
  });

  it("identifies sign_in_required structurally without string matching", () => {
    expect(isSignInRequired({ kind: "sign_in_required", message: SIGN_IN_REQUIRED })).toBe(true);
    expect(isSignInRequired(new Error(SIGN_IN_REQUIRED))).toBe(false);
    expect(isSignInRequired(new IpcError("unclassified", SIGN_IN_REQUIRED))).toBe(false);
  });
});
