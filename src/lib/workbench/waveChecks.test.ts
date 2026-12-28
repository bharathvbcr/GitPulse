// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";

const io = vi.hoisted(() => ({ status: vi.fn(), findActiveWave: vi.fn(), startWave: vi.fn(), resumeWave: vi.fn() }));
vi.mock("./autoVerify", () => ({ autoVerifyStatus: io.status }));
vi.mock("./waveStore", () => ({ findActiveWave: io.findActiveWave, createWavePersister: vi.fn(), endWave: vi.fn(), clearUnreadable: vi.fn(), encodeWave: JSON.stringify }));
vi.mock("./waveLaunch", async (importOriginal) => ({ ...(await importOriginal<typeof import("./waveLaunch")>()), startWave: io.startWave, resumeWave: io.resumeWave }));

import { beginWave, resumeLeftover, WAVE_CHECKS_OFF, WaveChecksRefused, type LeftoverWave } from "./waveHost";

const start = () => beginWave({ repositoryId: "repo-1", n: 1, waves: 1 });
const resume = () => resumeLeftover({ record: {}, members: [] } as unknown as LeftoverWave);

beforeEach(() => {
  for (const mock of Object.values(io)) mock.mockReset();
  io.findActiveWave.mockRejectedValue(new Error("the board was read"));
});

describe("a wave whose checks could not be sent", () => {
  it.each(["off", "ask", "unreadable"] as const)("is refused before anything is read or launched (%s)", async (state) => {
    io.status.mockResolvedValue({ answer: null, state, ask: null });
    for (const act of [start, resume]) {
      const refused = await act().then(() => null, (cause: unknown) => cause);
      expect(refused).toBeInstanceOf(WaveChecksRefused);
      expect((refused as WaveChecksRefused).state).toBe(state);
      if (state === "off") expect((refused as Error).message).toBe(WAVE_CHECKS_OFF);
    }
    expect(io.findActiveWave).not.toHaveBeenCalled();
    expect(io.startWave).not.toHaveBeenCalled();
    expect(io.resumeWave).not.toHaveBeenCalled();
  });

  it("is refused while Manvi could not be asked under load, as there may be a question", async () => {
    io.status.mockResolvedValue({ answer: null, state: "busy", ask: null });
    for (const act of [start, resume]) await expect(act()).rejects.toThrow("too busy");
    expect(io.findActiveWave).not.toHaveBeenCalled();
  });

  it("goes on to the board when checks can be sent", async () => {
    io.status.mockResolvedValue({ answer: null, state: "send", ask: null });
    for (const act of [start, resume]) await expect(act()).rejects.toThrow("the board was read");
  });
});
