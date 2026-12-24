// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";

const fetch = vi.hoisted(() => vi.fn());
vi.mock("./menuCommands", () => ({ createMenuCommands: () => ({ fetch }), checkUpdatesFromMenu: vi.fn() }));

import { createLazyMenuCommands } from "./menuCommandsLazy";

describe("createLazyMenuCommands with its default loader", () => {
  it("loads the menu commands on the first pick and runs the one picked", async () => {
    const commands = createLazyMenuCommands();
    expect(fetch).not.toHaveBeenCalled();
    commands.fetch();
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(1));
  });
});
