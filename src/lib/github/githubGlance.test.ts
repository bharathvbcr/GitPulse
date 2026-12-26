// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { describe, expect, it } from "vitest";
import type { GitHubContext } from "./types";
import { githubGlances, MAX_GLANCED_REPOSITORIES, noteGitHubGlance } from "./githubGlance";

const issue = { number: 1, title: "t", state: "OPEN", url: "u", labels: [], updated_at: "", author: "" };
const context = (over: Partial<GitHubContext> = {}): GitHubContext => ({
  available: true, owner: "o", repo: "r", workflow_runs: [], releases: [], cli_present: true, host: "github.com",
  html_url: "", pull_requests: [], issues: [issue], issues_truncated: true, ...over,
});
const at = (repo: string) => get(githubGlances).get(repo);

// The store is module state, so each test uses its own repository path.
describe("githubGlances", () => {
  it("keeps the signed-in login with the lists it was read with, and never carries it to new ones", () => {
    noteGitHubGlance("/g/me", { ok: true, context: context({ viewer_login: null }) });
    expect(at("/g/me")?.viewer).toBeNull();
    noteGitHubGlance("/g/me", { ok: true, context: context({ viewer_login: "ada" }) });
    noteGitHubGlance("/g/me", { ok: false, error: "timed out" });
    expect(at("/g/me")?.viewer).toBe("ada");
    noteGitHubGlance("/g/me", { ok: true, context: context({ viewer_login: null }) });
    expect(at("/g/me")?.viewer).toBeNull();
  });

  it("keeps both listings of a good read, and which was cut", () => {
    noteGitHubGlance("/g/good", { ok: true, context: context() }, 10);
    expect(at("/g/good")).toEqual({
      pullRequests: { items: [], truncated: false, at: 10, error: null },
      issues: { items: [issue], truncated: true, at: 10, error: null },
      noRemote: false, viewer: null,
    });
  });

  it("records a failure beside the last good list instead of an empty one", () => {
    noteGitHubGlance("/g/keep", { ok: true, context: context() }, 10);
    noteGitHubGlance("/g/keep", { ok: true, context: context({ issues: [], issues_error: "issues are disabled" }) }, 20);
    expect(at("/g/keep")?.issues).toEqual({ items: [issue], truncated: true, at: 10, error: "issues are disabled" });
    expect(at("/g/keep")?.pullRequests).toMatchObject({ at: 20, error: null });
    noteGitHubGlance("/g/keep", { ok: false, error: "timed out" }, 30);
    expect(at("/g/keep")?.pullRequests).toMatchObject({ items: [], at: 20, error: "timed out" });
  });

  it("never reads a first failure, an unavailable host or a malformed list as empty", () => {
    noteGitHubGlance("/g/first", { ok: false, error: "no gh" });
    expect(at("/g/first")?.issues).toMatchObject({ items: null, error: "no gh" });
    noteGitHubGlance("/g/off", { ok: true, context: context({ available: false }) });
    expect(at("/g/off")?.pullRequests.items).toBeNull();
    noteGitHubGlance("/g/bad", { ok: true, context: { ...context(), issues: undefined as never } });
    expect(at("/g/bad")?.issues).toMatchObject({ items: null });
    expect(at("/g/bad")?.issues.error).toBeTruthy();
  });

  it("tells a repository with no GitHub remote apart from a failed read", () => {
    noteGitHubGlance("/g/none", { ok: true, context: context({ available: false, error: "No GitHub remote configured" }) });
    expect(at("/g/none")).toMatchObject({ noRemote: true, issues: { error: null } });
  });

  it("is bounded", () => {
    noteGitHubGlance("/g/oldest", { ok: true, context: context() });
    for (let i = 0; i < MAX_GLANCED_REPOSITORIES; i += 1) noteGitHubGlance(`/g/n${i}`, { ok: true, context: context() });
    expect(get(githubGlances).size).toBe(MAX_GLANCED_REPOSITORIES);
    expect(at("/g/oldest")).toBeUndefined();
  });
});
