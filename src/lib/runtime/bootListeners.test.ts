// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { registerBootListenersPromise, waitForBootListeners } from "./bootListeners";

const flush = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

describe("waiting for boot listeners", () => {
  it("does not resolve until the registered listeners have attached", async () => {
    let attached: () => void = () => {};
    registerBootListenersPromise(new Promise<void>((resolve) => (attached = resolve)));
    let ready = false;
    void waitForBootListeners().then(() => (ready = true));
    await flush();
    expect(ready).toBe(false);
    attached();
    await flush();
    expect(ready).toBe(true);
  });

  it("still lets startup continue when attaching failed", async () => {
    const failing = Promise.reject(new Error("no bridge"));
    registerBootListenersPromise(failing);
    await expect(waitForBootListeners()).resolves.toBeUndefined();
  });
});
