// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { IpcError } from "../../ipc/invoke";
import { isValidHostPublicKeyFormat, type RunnerProbe } from "../../runners/client";
import RunnerReach from "./RunnerReach.svelte";
import { checkedAgo, offersSignin, pinInputError, reachFailure, reachLabel, runLimited, runnerErrorCode, settledRunners, suggestedHosts } from "./reach";

const refusal = (code: string) => new IpcError("unclassified", `[${code}] The host said no.`);
const probe = (at: string): RunnerProbe => ({ at, ready: true, checks: [], os: null, arch: null, free_bytes: null });

describe("a runner's reachability", () => {
  it("reads the code only from an IPC refusal's leading brackets", () => {
    expect(runnerErrorCode(refusal("runner_unreachable"))).toBe("runner_unreachable");
    expect(runnerErrorCode({ kind: "unclassified", message: "[ssh_auth_failed] x" })).toBe("ssh_auth_failed");
    expect(runnerErrorCode(new IpcError("unclassified", "ssh said [runner_unreachable] here"))).toBeNull();
    expect(runnerErrorCode(new Error("[runner_unreachable] x"))).toBeNull();
  });

  it("names the failures a person can act on and falls back to a generic one", () => {
    expect(["runner_unreachable", "ssh_auth_failed", "host_key_changed", "remote_failed", null].map(reachLabel))
      .toEqual(["Unreachable", "Sign-in failed", "Host key changed", "Check failed", "Check failed"]);
  });

  it("offers a sign-in when the login was turned down or nothing was checked yet, and not for other failures", () => {
    const checked = { last_probe: probe(new Date().toISOString()) };
    const unchecked = { last_probe: null };
    expect(offersSignin(checked, undefined)).toBe(false);
    expect(offersSignin(unchecked, undefined)).toBe(true);
    for (const runner of [checked, unchecked]) {
      expect(offersSignin(runner, reachFailure(refusal("ssh_auth_failed")))).toBe(true);
      expect(offersSignin(runner, reachFailure(refusal("host_key_changed")))).toBe(false);
      expect(offersSignin(runner, reachFailure(refusal("runner_unreachable")))).toBe(false);
    }
  });

  it("shows a failed check in place of Ready, with the reason and the last good check", () => {
    const at = new Date(Date.now() - 21 * 86_400_000).toISOString();
    const { body } = render(RunnerReach, { props: { failure: reachFailure(refusal("runner_unreachable")), probe: probe(at) } });
    expect(body).toContain("Unreachable");
    expect(body).not.toContain("Ready");
    expect(body).toContain("The host said no.");
    expect(body).toContain("last checked 21d ago");
    expect(body).toContain("tried just now");
  });

  it("dates a Ready, and lets a later good probe outrank an earlier failure", () => {
    const at = new Date().toISOString();
    expect(render(RunnerReach, { props: { failure: null, probe: probe(at) } }).body).toContain("checked just now");
    const { body } = render(RunnerReach, { props: { failure: reachFailure(refusal("runner_unreachable"), Date.now() - 60_000), probe: probe(at) } });
    expect(body).toContain("Ready");
    expect(body).not.toContain("Unreachable");
  });

  it("reads the rows again only when one changed during a slow refresh", async () => {
    expect(await settledRunners("old", false, async () => "new")).toBe("old");
    expect(await settledRunners("old", true, async () => "new")).toBe("new");
  });

  it("dates nothing from a timestamp it cannot read", () => {
    expect(checkedAgo("soon")).toBe("");
  });

  it("runs every check, never more than the limit at once", async () => {
    let running = 0;
    let most = 0;
    const seen: number[] = [];
    await runLimited([0, 1, 2, 3, 4, 5, 6, 7, 8, 9], 4, async (item) => {
      most = Math.max(most, ++running);
      await new Promise((resolve) => setTimeout(resolve, 1));
      seen.push(item);
      running--;
    });
    expect(most).toBe(4);
    expect(seen.sort()).toEqual([0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
  });
});

describe("the add form", () => {
  const check = (key: string, ca: string) => pinInputError(key, ca, isValidHostPublicKeyFormat);

  it("takes no pin, either pin, but not both or a malformed key", () => {
    expect(check("", " ")).toBeNull();
    expect(check("ssh-ed25519 AAAA", "")).toBeNull();
    expect(check("", "@cert-authority *.lan ssh-ed25519 AAAA")).toBeNull();
    expect(check("nonsense", "")).toContain("<type> <base64>");
    expect(check("ssh-ed25519 AAAA", "@cert-authority *.lan ssh-ed25519 AAAA")).toContain("not both");
  });

  it("suggests only hosts that are not runners yet", () => {
    expect(suggestedHosts(["a", "b"], [{ alias: "a" }])).toEqual(["b"]);
  });
});
