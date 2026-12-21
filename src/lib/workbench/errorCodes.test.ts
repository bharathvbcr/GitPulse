// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";

const native = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke: native }));

import { WorkbenchError, request } from "./client";
import { hostRequest } from "./hostRequest";
import { SERVE_ERROR_CODE_RENAMES, canonicalWorkbenchCode } from "./errorCodes";
import { isBusy } from "./busyGrace";
import { classifyDeleteError } from "./taskDelete";

beforeEach(() => native.mockReset());

/** Manvi PR #479's table (`canonicalWorkbenchError` in manvi/serve/workbench.go), written out so a drift in either copy fails here. */
const MANVI_479: ReadonlyArray<readonly [string, string]> = [
  ["invalid_input", "E_BAD_REQUEST"],
  ["busy", "E_BUSY"],
  ["closed", "E_CLOSED"],
  ["not_found", "E_NOT_FOUND"],
  ["request_conflict", "E_REQUEST_CONFLICT"],
  ["revision_conflict", "E_REVISION_CONFLICT"],
  ["unavailable", "E_UNAVAILABLE"],
  ["unreadable_remainder", "E_UNREADABLE_REMAINDER"],
  ["budget_exceeded", "E_BUDGET_EXCEEDED"],
  ["budget_refused", "E_BUDGET_REFUSED"],
  ["store_error", "E_STORE_ERROR"],
];

describe("canonicalWorkbenchCode", () => {
  it("carries exactly Manvi's rename table", () => {
    expect([...SERVE_ERROR_CODE_RENAMES].sort()).toEqual([...MANVI_479].sort());
    expect(new Set(SERVE_ERROR_CODE_RENAMES.map(([, serve]) => serve)).size).toBe(SERVE_ERROR_CODE_RENAMES.length);
  });

  it.each(MANVI_479)("reads %s and %s as the same code", (legacy, serve) => {
    expect(canonicalWorkbenchCode(legacy)).toBe(legacy);
    expect(canonicalWorkbenchCode(serve)).toBe(legacy);
  });

  it("keeps every code outside the table exactly as it came", () => {
    for (const code of ["E_INTERNAL", "E_DEPENDENCY", "E_PROVIDER_AUTH", "protocol_error", "transport_error", "worker_error", "field_locked", "checkout_busy", "", "e_busy", "E_BUSY ", "constructor", "__proto__", "toString"]) {
      expect(canonicalWorkbenchCode(code)).toBe(code);
    }
  });
});

describe("WorkbenchError folds both spellings at construction", () => {
  it.each(MANVI_479)("%s / %s", (legacy, serve) => {
    const old = new WorkbenchError(legacy, "m"), renamed = new WorkbenchError(serve, "m");
    expect(old.code).toBe(legacy);
    expect(renamed.code).toBe(legacy);
    expect(renamed.message).toBe("m");
    expect(renamed).toBeInstanceOf(Error);
  });
});

describe("call sites see one spelling", () => {
  it("isBusy is true for busy and E_BUSY, and for nothing else in the table", () => {
    for (const [legacy, serve] of MANVI_479) {
      expect(isBusy(new WorkbenchError(legacy, "m"))).toBe(legacy === "busy");
      expect(isBusy(new WorkbenchError(serve, "m"))).toBe(legacy === "busy");
    }
  });

  it("a delete refused as not_found or E_NOT_FOUND is final, and E_STORE_ERROR stays retryable like store_error", () => {
    expect(classifyDeleteError(new WorkbenchError("E_NOT_FOUND", "gone"))).toEqual({ code: "not_found", message: "gone", retryable: false });
    expect(classifyDeleteError(new WorkbenchError("not_found", "gone"))).toEqual({ code: "not_found", message: "gone", retryable: false });
    expect(classifyDeleteError(new WorkbenchError("E_STORE_ERROR", "disk")).retryable).toBe(true);
    expect(classifyDeleteError(new WorkbenchError("store_error", "disk")).retryable).toBe(true);
  });

  it.each(MANVI_479)("request() surfaces a %s / %s rejection from the host under one code", async (legacy, serve) => {
    for (const code of [legacy, serve]) {
      native.mockRejectedValueOnce({ code, message: "refused" });
      await expect(request("items.get", { id: "t" })).rejects.toMatchObject({ code: legacy, message: "refused" });
    }
  });

  it.each(MANVI_479)("hostRequest() surfaces an ok:false %s / %s reply under one code", async (legacy, serve) => {
    for (const code of [legacy, serve]) {
      native.mockResolvedValueOnce(JSON.stringify({ ok: false, code, message: "refused" }));
      await expect(hostRequest("items.readiness", {})).rejects.toMatchObject({ code: legacy, message: "refused" });
    }
  });
});
