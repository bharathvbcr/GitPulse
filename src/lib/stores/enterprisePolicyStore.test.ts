// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { policyStatus } from "../enterprise/testStatus";
import {
  enterprisePolicyStore,
  loadEnterprisePolicy,
  openEnterpriseConsole,
  resetEnterprisePolicyStore,
} from "./enterprisePolicyStore";

const invoke = vi.hoisted(() => vi.fn());
const host = vi.hoisted(() => ({ tauri: true }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("../platform", () => ({ isTauri: () => host.tauri }));

describe("enterprisePolicyStore", () => {
  beforeEach(() => {
    host.tauri = true;
    invoke.mockReset();
    resetEnterprisePolicyStore();
  });

  it("holds what Rust answered, and shares one read between callers", async () => {
    invoke.mockResolvedValue(policyStatus({ state: "managed" }));
    const both = Promise.all([loadEnterprisePolicy(), loadEnterprisePolicy()]);
    expect(get(enterprisePolicyStore).loading).toBe(true);
    await both;
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke.mock.calls[0]![0]).toBe("cmd_enterprise_policy_status");
    expect(get(enterprisePolicyStore)).toMatchObject({ loading: false, error: null, status: { state: "managed" } });
    await loadEnterprisePolicy();
    expect(invoke).toHaveBeenCalledTimes(2);
  });

  it("reports a failed read as an error, and drops the answer it can no longer vouch for", async () => {
    invoke.mockResolvedValueOnce(policyStatus());
    await loadEnterprisePolicy();
    invoke.mockRejectedValueOnce(new Error("reader stopped"));
    await loadEnterprisePolicy();
    expect(get(enterprisePolicyStore)).toEqual({ status: null, loading: false, error: "reader stopped" });
  });

  it.each([null, policyStatus({ state: "paused" as never })])(
    "reports an answer it does not understand as an error, not as no policy",
    async (answer) => {
      invoke.mockResolvedValueOnce(answer);
      await loadEnterprisePolicy();
      expect(get(enterprisePolicyStore).status).toBeNull();
      expect(get(enterprisePolicyStore).error).toContain("did not get an answer");
    },
  );

  it("asks nothing outside the app", async () => {
    host.tauri = false;
    await loadEnterprisePolicy();
    expect(invoke).not.toHaveBeenCalled();
  });

  it("opens the policy console, and passes on why it could not", async () => {
    invoke.mockResolvedValueOnce(null);
    await openEnterpriseConsole();
    expect(invoke.mock.calls).toEqual([["cmd_enterprise_console_open"]]);
    invoke.mockRejectedValueOnce(new Error("no browser"));
    await expect(openEnterpriseConsole()).rejects.toThrow("no browser");
  });
});
