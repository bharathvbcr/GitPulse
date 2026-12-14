import { describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import {
  createCredentialReadinessStore,
  isGithubScanPausedByReadiness,
  type CredentialReadinessSnapshot,
} from "./credentialReadinessStore";

function makeSnapshot(
  githubStatus: CredentialReadinessSnapshot["github"]["status"],
): CredentialReadinessSnapshot {
  return {
    github: {
      status: githubStatus,
      cli_present: githubStatus !== "cli_missing",
      detail: githubStatus === "unauthenticated" ? "Run gh auth login" : undefined,
    },
    claude: {
      status: "missing",
      key_saved: false,
      storage_backend: "local_vault",
    },
    forge: {
      gitlab_configured: false,
      bitbucket_configured: false,
      linear_configured: false,
      jira_configured: false,
      storage_backend: "local_vault",
    },
    ssh: {
      status: "unconfigured",
      agent_available: false,
      identity_files_present: false,
    },
    storage_backend: "local_vault",
    checked_at_ms: 1_700_000_000_000,
  };
}

describe("credentialReadinessStore", () => {
  it("pauses GitHub alert scans when readiness reports unauthenticated or cli_missing", async () => {
    const fetch = vi.fn(async (_refresh: boolean) => makeSnapshot("unauthenticated"));
    const onGithubReady = vi.fn();
    const store = createCredentialReadinessStore({ fetch, onGithubReady });

    await store.load();
    const state = get(store);
    expect(state.loaded).toBe(true);
    expect(state.snapshot?.github.status).toBe("unauthenticated");
    expect(isGithubScanPausedByReadiness(state)).toBe(true);
    expect(onGithubReady).not.toHaveBeenCalled();
  });

  it("resumes GitHub alert scans and clears cached unauthenticated alerts after refresh succeeds", async () => {
    let status: CredentialReadinessSnapshot["github"]["status"] = "unauthenticated";
    const fetch = vi.fn(async (_refresh: boolean) => makeSnapshot(status));
    const onGithubReady = vi.fn();
    const store = createCredentialReadinessStore({ fetch, onGithubReady });

    await store.load();
    expect(isGithubScanPausedByReadiness(get(store))).toBe(true);
    expect(onGithubReady).not.toHaveBeenCalled();

    status = "ready";
    await store.refresh();
    expect(fetch).toHaveBeenLastCalledWith(true);
    expect(isGithubScanPausedByReadiness(get(store))).toBe(false);
    expect(onGithubReady).toHaveBeenCalledTimes(1);
  });
});
