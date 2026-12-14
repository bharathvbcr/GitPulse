import { invoke } from "../ipc/invoke";
import type { PagedForgeResult } from "../forge/client";
import type { PullRequestInfo, ReleaseInfo, WorkflowRunInfo } from "./types";
import type { IssueInfo } from "../ops/model";

export interface GitHubPageRequest {
  repoPath: string;
  pageToken?: string | null;
  pageSize?: number | null;
}

export function listGitHubPullRequests(
  params: GitHubPageRequest,
): Promise<PagedForgeResult<PullRequestInfo>> {
  return invoke<PagedForgeResult<PullRequestInfo>>("cmd_github_list_pull_requests", {
    repoPath: params.repoPath,
    pageToken: params.pageToken ?? null,
    pageSize: params.pageSize ?? null,
  });
}

export function listGitHubIssues(
  params: GitHubPageRequest,
): Promise<PagedForgeResult<IssueInfo>> {
  return invoke<PagedForgeResult<IssueInfo>>("cmd_github_list_issues", {
    repoPath: params.repoPath,
    pageToken: params.pageToken ?? null,
    pageSize: params.pageSize ?? null,
  });
}

export function listGitHubRuns(
  params: GitHubPageRequest,
): Promise<PagedForgeResult<WorkflowRunInfo>> {
  return invoke<PagedForgeResult<WorkflowRunInfo>>("cmd_github_list_runs", {
    repoPath: params.repoPath,
    pageToken: params.pageToken ?? null,
    pageSize: params.pageSize ?? null,
  });
}

export function listGitHubReleases(
  params: GitHubPageRequest,
): Promise<PagedForgeResult<ReleaseInfo>> {
  return invoke<PagedForgeResult<ReleaseInfo>>("cmd_github_list_releases", {
    repoPath: params.repoPath,
    pageToken: params.pageToken ?? null,
    pageSize: params.pageSize ?? null,
  });
}
