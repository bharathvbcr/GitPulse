// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { BITBUCKET_CAPABILITIES, GITLAB_CAPABILITIES } from "../../forge/client";

const detailSource = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");

describe("PullRequestDetail capability gating", () => {
  it("gates tabs, IPC loaders, and actions strictly on ForgeCapabilities", () => {
    // Tabs derive from effectiveCapabilities so Conversation (inline_threads) and Files (view_diff)
    // are omitted whenever the provider declares them unsupported.
    expect(detailSource).toContain('id === "conversation"\n        ? effectiveCapabilities.inline_threads');
    expect(detailSource).toContain('id === "files"\n          ? effectiveCapabilities.view_diff');

    // Unsupported IPCs are short-circuited before calling invoke().
    expect(detailSource).toContain("if (!effectiveCapabilities.inline_threads) return;");
    expect(detailSource).toContain("if (!effectiveCapabilities.check_logs) return;");
    expect(detailSource).toContain("if (!isGitHub) return;");

    // Action buttons are hidden when capability is false.
    expect(detailSource).toContain("{#if effectiveCapabilities.check_logs}");
    expect(detailSource).toContain("{#if effectiveCapabilities.approve}");
    expect(detailSource).toContain("{#if effectiveCapabilities.merge}");
    expect(detailSource).toContain("{#if effectiveCapabilities.update_branch}");

    // External link labels the active forge, never hard-coding GitHub.
    expect(detailSource).toContain("Open on {forgeKindLabel(forgeKind)}");
    expect(detailSource).not.toContain(">Open on GitHub</button>");

    // Sanity-check GitLab vs Bitbucket capability profiles.
    expect(GITLAB_CAPABILITIES.view_diff).toBe(true);
    expect(GITLAB_CAPABILITIES.approve).toBe(true);
    expect(GITLAB_CAPABILITIES.merge).toBe(true);
    expect(GITLAB_CAPABILITIES.inline_threads).toBe(false);
    expect(GITLAB_CAPABILITIES.check_logs).toBe(false);
    expect(GITLAB_CAPABILITIES.update_branch).toBe(false);

    expect(BITBUCKET_CAPABILITIES.view_detail).toBe(false);
    expect(BITBUCKET_CAPABILITIES.create).toBe(false);
  });
});
