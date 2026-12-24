// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

type Listener = (event: { payload: unknown }) => void;
const listen = vi.hoisted(() => vi.fn<(event: string, handler: Listener) => Promise<() => void>>());
vi.mock("@tauri-apps/api/event", () => ({ listen }));

import { onUpdaterStatusChanged, resetUpdaterStateForTests, updaterStatusEvent } from "./updaterClient";

beforeEach(() => {
  listen.mockReset();
  resetUpdaterStateForTests();
});
afterEach(() => resetUpdaterStateForTests());

describe("updater status where there is no event bridge", () => {
  it("answers a stop function all the same, and the next subscriber is heard", async () => {
    listen.mockRejectedValueOnce(new Error("not in the desktop app"));
    const handler = vi.fn();
    const stop = await onUpdaterStatusChanged(handler);
    expect(stop()).toBeUndefined();
    expect(handler).not.toHaveBeenCalled();
    expect(get(updaterStatusEvent)).toBeNull();

    const unlisten = vi.fn();
    listen.mockResolvedValueOnce(unlisten);
    expect(await onUpdaterStatusChanged(handler)).toBe(unlisten);
    const event = { phase: "checking" };
    listen.mock.calls[1][1]({ payload: event });
    expect(handler).toHaveBeenCalledExactlyOnceWith(event);
    expect(get(updaterStatusEvent)).toEqual(event);
  });
});
