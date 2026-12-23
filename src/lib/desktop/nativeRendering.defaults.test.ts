// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { describe, expect, it, vi } from "vitest";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("../ipc/invoke", () => ({ invoke }));

import { diagnostics } from "../diagnostics/diagnostics";
import { applyNativeRendering, NATIVE_RENDERING_SOURCE, nativeRenderingStatus } from "./nativeRendering";

describe("applyNativeRendering with its real dependencies", () => {
  it("sends the switches to the backend, publishes the answer and logs a refusal", async () => {
    const warn = vi.spyOn(diagnostics, "warn").mockImplementation(() => {});
    invoke.mockResolvedValue({
      liquid_glass: { requested: true, active: false, reason: "needs a newer system" },
      high_refresh: { requested: false, active: false, reason: null },
    });
    const status = await applyNativeRendering({ liquidGlass: true, highRefresh: false });
    expect(invoke).toHaveBeenCalledExactlyOnceWith("cmd_native_rendering_apply", {
      liquidGlass: true,
      highRefresh: false,
    });
    expect(get(nativeRenderingStatus)).toBe(status);
    expect(warn).toHaveBeenCalledExactlyOnceWith(NATIVE_RENDERING_SOURCE, expect.stringContaining("needs a newer system"));
  });
});
