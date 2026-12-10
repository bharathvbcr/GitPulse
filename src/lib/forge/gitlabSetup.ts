import type { ForgeRepoRef } from "./client";
import type { GitHubContext } from "../github/types";

export interface GlabSetupGuidance {
  host: string;
  cliMissing: boolean;
  title: string;
  summary: string;
  loginCommand: string;
  installHint: string | null;
}

/** True when a hostname is a recognized GitLab host (`gitlab.com` or `gitlab.*`). */
export function isGitLabHost(host: string | null | undefined): boolean {
  const normalized = (host ?? "").trim().toLowerCase();
  if (!normalized) return false;
  return (
    normalized === "gitlab.com" ||
    normalized.endsWith(".gitlab.com") ||
    normalized.startsWith("gitlab.")
  );
}

/** True when the active Remote panel repository is backed by GitLab. */
export function isGitLabForge(
  discoveredForge: ForgeRepoRef | null,
  ctx: Pick<GitHubContext, "host"> | null,
): boolean {
  if (discoveredForge) {
    return discoveredForge.kind === "git_lab";
  }
  return isGitLabHost(ctx?.host);
}

/** Host-specific `glab auth login` command for the detected GitLab host. */
export function glabAuthLoginCommand(host: string | null | undefined): string {
  const clean = (host ?? "").trim().toLowerCase();
  if (!clean || !/^[a-z0-9.-]+$/.test(clean)) {
    return "glab auth login";
  }
  return `glab auth login --hostname ${clean}`;
}

/** Builds actionable GitLab CLI setup guidance when `glab` is missing or unauthenticated. */
export function describeGlabSetup(
  ctx: Pick<GitHubContext, "cli_present" | "error" | "host">,
  discoveredForge: ForgeRepoRef | null,
): GlabSetupGuidance {
  const host = (ctx.host || discoveredForge?.host || "gitlab.com").trim();
  const loginCommand = glabAuthLoginCommand(host);
  const cliMissing = !ctx.cli_present;

  if (cliMissing) {
    return {
      host,
      cliMissing: true,
      title: "GitLab CLI (glab) is not installed",
      summary: `Install the official GitLab CLI (glab) and sign in to ${host} to load merge requests, issues, and pipelines in the Remote panel.`,
      loginCommand,
      installHint: "Install via Homebrew (`brew install glab`) or https://gitlab.com/gitlab-org/cli, then authenticate:",
    };
  }

  return {
    host,
    cliMissing: false,
    title: `Sign in to ${host} with glab`,
    summary: ctx.error || `GitLab CLI (glab) is installed but not authenticated for ${host}.`,
    loginCommand,
    installHint: null,
  };
}
