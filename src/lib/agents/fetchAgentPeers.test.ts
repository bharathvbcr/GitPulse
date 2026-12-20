// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";

const { invokeMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(async (_cmd: string, _args?: Record<string, unknown>) => ({
    ok: true,
    repo_path: "/repo",
    peers: [],
    handoffs: [],
  })),
}));
vi.mock("../ipc/invoke", () => ({ invoke: invokeMock }));

import { fetchAgentPeers } from "./collaboration";

describe("fetchAgentPeers", () => {
  beforeEach(() => invokeMock.mockClear());

  it("asks for the default listing unless told to include hidden peers", async () => {
    await fetchAgentPeers("/repo");
    expect(invokeMock).toHaveBeenCalledWith("cmd_agent_peers", { repoPath: "/repo", includeHidden: false });
  });

  it("asks for every peer when the person chose to see hidden ones", async () => {
    await fetchAgentPeers("/repo", { includeHidden: true });
    expect(invokeMock).toHaveBeenCalledWith("cmd_agent_peers", { repoPath: "/repo", includeHidden: true });
  });
});
