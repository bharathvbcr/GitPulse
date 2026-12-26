// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { checkRemote } from "./remoteCheck";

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

  it("is the only way the new-thread form asks a host", () => {
    const form = readFileSync(fileURLToPath(new URL("../components/mavi/MaviNewThread.svelte", import.meta.url)), "utf8");
    expect(form.match(/sshProbe\(/g)).toHaveLength(1);
    expect(form).toMatch(/checkRemote\([\s\S]{0,120}sshProbe\(/);
  });
});
