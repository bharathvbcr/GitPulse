/**
 * Shared copy constants for agent-assisted commits so startup UI components do
 * not statically pull `agentCommit.ts` and `terminal/launchRequests.ts`.
 */
export const AGENT_COMMIT_NO_REPO = "Open a repository before asking an agent to commit.";
export const AGENT_COMMIT_CONFLICTS = "Resolve merge conflicts before asking an agent to commit.";
export const AGENT_COMMIT_CLEAN = "No uncommitted changes to commit.";
export const AGENT_COMMIT_UNSUPPORTED_LAUNCHER =
  "Unsupported agent launcher. Choose Antigravity or Claude.";
