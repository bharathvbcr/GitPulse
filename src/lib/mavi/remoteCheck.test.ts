// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { checkRemote, offersSaveHost } from "./remoteCheck";

describe("checking an ssh host", () => {
  it("gives the answer, or the error, for the place still shown", async () => {
    const shown = () => ({ host: "staging", dir: "~/app" });
    expect(await checkRemote(shown, async (host, dir) => `${host}:${dir}`)).toEqual({ probe: "staging:~/app" });
    expect(await checkRemote(shown, () => Promise.reject(new Error("no ssh")))).toEqual({ error: "no ssh" });
  });

  it("drops an answer about a host or directory that was changed meanwhile", async () => {
    for (const change of [{ host: "prod" }, { dir: "~/other" }]) {
      for (const fails of [false, true]) {
        let place = { host: "staging", dir: "~/app" };
        const answer = await checkRemote(
          () => place,
          async () => {
            place = { ...place, ...change };
            if (fails) throw new Error("late");
            return "ok";
          },
        );
        expect(answer).toBeNull();
      }
    }
  });

  it("offers to save a host only while no runner is saved for it, whatever the check found", () => {
    expect(offersSaveHost(" staging ", false, true)).toBe(true);
    expect(offersSaveHost("staging", true, true)).toBe(false);
    expect(offersSaveHost("  ", false, true)).toBe(false);
    const form = readFileSync(fileURLToPath(new URL("../components/mavi/MaviNewThread.svelte", import.meta.url)), "utf8");
    expect(form).toContain("offersSaveHost(host, !!matchedRunner, runnersSupported)");
    expect(form).toContain("{#if canSaveHost && savingHost !== host.trim()}");
    expect(form).toContain("{:else if canSaveHost}");
    expect(form).not.toContain('probe?.kind === "host_key"');
  });

  it("does not offer to save a host where that is always refused", () => {
    expect(offersSaveHost("staging", false, false)).toBe(false);
    expect(offersSaveHost("me@staging", false, true)).toBe(false);
    const form = readFileSync(fileURLToPath(new URL("../components/mavi/MaviNewThread.svelte", import.meta.url)), "utf8");
    expect(form).toMatch(/getRunnerStatus\(\)\.then\(\(status\) => \(runnersSupported = status\.platform_supported\)\)/);
  });

  it("is the only way the new-thread form asks a host", () => {
    const form = readFileSync(fileURLToPath(new URL("../components/mavi/MaviNewThread.svelte", import.meta.url)), "utf8");
    expect(form.match(/sshProbe\(/g)).toHaveLength(1);
    expect(form).toMatch(/checkRemote\([\s\S]{0,120}sshProbe\(/);
  });
});
