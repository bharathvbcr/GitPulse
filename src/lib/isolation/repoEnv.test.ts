// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { render } from "svelte/server";
import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.hoisted(() => vi.fn());
vi.mock("../ipc/invoke", () => ({ invoke: invokeMock }));
vi.mock("../platform", () => ({ isTauri: () => true }));

import IsolationSettingsSection from "../components/IsolationSettingsSection.svelte";
import {
  DEFAULT_ISOLATION_POLICY,
  isolationStore,
  readRepoCommonDir,
  resetIsolationStore,
  saveIsolationPolicy,
} from "../stores/isolationStore";
import { mayReadRepoEnv, withRepoEnvReadable } from "./repoEnv";
import type { IsolationPolicy } from "./types";

const contained: IsolationPolicy = { ...DEFAULT_ISOLATION_POLICY, posture: "contained" };

/** The section with `policy` saved, and each switch by its label. */
async function section(policy: IsolationPolicy) {
  invokeMock.mockImplementation(async () => ({
    saved_policy: policy,
    policy,
    violations: [],
    trust_level: "none",
  }));
  await saveIsolationPolicy(policy);
  const { body } = render(IsolationSettingsSection, { props: { repoPath: "/work/app" } });
  const on = (label: string) => {
    const at = body.indexOf(`aria-label="${label}"`);
    expect(at, label).toBeGreaterThan(-1);
    return body.slice(body.lastIndexOf("<", at), body.indexOf(">", at)).includes('aria-checked="true"');
  };
  return { body, on };
}

const HIDE = "Hide .env files from Contained sessions";
const TOKENS = "Do not pass my tokens to Claude, Codex and Antigravity";

beforeEach(() => {
  invokeMock.mockReset();
  resetIsolationStore();
});

describe("what Contained sessions see of .env files and tokens", () => {
  it("is off, and says the files are readable, until it is turned on", async () => {
    const { body, on } = await section(contained);
    expect(body).toContain("Contained sessions can read .env files in the repository.");
    expect(on(HIDE)).toBe(false);
    expect(on(TOKENS)).toBe(false);
    expect(body).not.toContain("Let sessions in this repository read them");
    expect(DEFAULT_ISOLATION_POLICY).not.toHaveProperty("protect_repo_env");
  });

  it("shows what is saved, and no longer says the files are readable", async () => {
    const { body, on } = await section({ ...contained, protect_repo_env: true, scrub_agent_credentials: true });
    expect(on(HIDE)).toBe(true);
    expect(on(TOKENS)).toBe(true);
    expect(body).not.toContain("Contained sessions can read .env files");
  });

  it("is not offered at the other levels", async () => {
    for (const posture of ["native", "container"] as const) {
      const { body } = await section({ ...contained, posture });
      expect(body).not.toContain(HIDE);
    }
  });

  it("excepts one repository and takes it back, leaving the others", () => {
    const base = { ...contained, repo_env_readable: ["/other/.git"] };
    const excepted = withRepoEnvReadable(base, "/work/app/.git", true);
    expect(excepted.repo_env_readable).toEqual(["/other/.git", "/work/app/.git"]);
    expect(mayReadRepoEnv(excepted, "/work/app/.git")).toBe(true);
    expect(withRepoEnvReadable(excepted, "/work/app/.git", false)).toEqual(base);
    expect(mayReadRepoEnv(contained, "/work/app/.git")).toBe(false);
  });

  it("names a repository by the Git directory its worktrees share, and says when it cannot", async () => {
    invokeMock.mockResolvedValueOnce({ common_dir: "/work/app/.git" });
    await expect(readRepoCommonDir("/work/app-lane")).resolves.toBe("/work/app/.git");
    expect(invokeMock).toHaveBeenCalledWith("cmd_resolve_repo", { repoPath: "/work/app-lane" });
    invokeMock.mockRejectedValueOnce(new Error("not a repository"));
    await expect(readRepoCommonDir("/work/none")).resolves.toBeNull();
    expect(get(isolationStore).error).toBe("not a repository");
  });
});
