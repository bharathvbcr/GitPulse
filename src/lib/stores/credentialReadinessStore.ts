/**
 * Central credential readiness store backed by `cmd_credential_readiness`.
 *
 * Consulted by background scans (such as `autoScanGithubAlerts`) before
 * spawning external CLIs or network requests. Refreshes on explicit user
 * request and clears cached `unauthenticated` GitHub alert snapshots when
 * GitHub auth transitions to `ready`.
 */
import { writable, get } from "svelte/store";
import { clearUnauthenticatedGithubAlertsCache } from "../health/githubAlerts";
import { invoke } from "../ipc/invoke";
import { formatError } from "../ui/formatError";

/** Registered backend command literal for static IPC contract verification. */
export const CREDENTIAL_READINESS_COMMAND = "cmd_credential_readiness";

export type SecretStoreBackend =
  | "macos_keychain"
  | "windows_credential_manager"
  | "linux_secret_service"
  | "local_vault";

export type GithubAuthStatus = "ready" | "unauthenticated" | "cli_missing" | "error";

export interface GithubAuthReadiness {
  status: GithubAuthStatus;
  cli_present: boolean;
  detail?: string;
}

export type ClaudeAuthStatus = "account" | "key_saved" | "missing" | "broken_account" | "error";

export interface ClaudeCredentialReadiness {
  status: ClaudeAuthStatus;
  key_saved: boolean;
  storage_backend: SecretStoreBackend;
  detail?: string;
}

export interface ForgeCredentialReadiness {
  gitlab_configured: boolean;
  bitbucket_configured: boolean;
  linear_configured: boolean;
  jira_configured: boolean;
  storage_backend: SecretStoreBackend;
}

export type SshAuthStatus = "agent_ready" | "keys_present" | "unconfigured" | "error";

export interface SshReadiness {
  status: SshAuthStatus;
  agent_available: boolean;
  identity_files_present: boolean;
  detail?: string;
}

export interface CredentialReadinessSnapshot {
  github: GithubAuthReadiness;
  claude: ClaudeCredentialReadiness;
  forge: ForgeCredentialReadiness;
  ssh: SshReadiness;
  storage_backend: SecretStoreBackend;
  checked_at_ms: number;
}

export interface CredentialReadinessState {
  snapshot: CredentialReadinessSnapshot | null;
  loaded: boolean;
  loading: boolean;
  error: string | null;
}

const INITIAL_STATE: CredentialReadinessState = {
  snapshot: null,
  loaded: false,
  loading: false,
  error: null,
};

export interface CredentialReadinessTransport {
  fetch: (refresh: boolean) => Promise<CredentialReadinessSnapshot>;
  onGithubReady?: () => void;
}

const defaultTransport: CredentialReadinessTransport = {
  fetch: (refresh) =>
    invoke<CredentialReadinessSnapshot>(CREDENTIAL_READINESS_COMMAND, { refresh }),
  onGithubReady: clearUnauthenticatedGithubAlertsCache,
};

/**
 * Returns true when readiness has confirmed that GitHub CLI auth is missing
 * (`unauthenticated` or `cli_missing`) and background `gh api` scans should
 * pause until the user signs in and refreshes readiness.
 */
export function isGithubScanPausedByReadiness(state: CredentialReadinessState): boolean {
  const status = state.snapshot?.github.status;
  return status === "unauthenticated" || status === "cli_missing";
}

export function createCredentialReadinessStore(
  transport: CredentialReadinessTransport = defaultTransport,
) {
  const { subscribe, set, update } = writable<CredentialReadinessState>(INITIAL_STATE);
  let inflight: Promise<CredentialReadinessSnapshot | null> | null = null;

  async function run(refresh: boolean): Promise<CredentialReadinessSnapshot | null> {
    if (!refresh && inflight) return inflight;
    const prevStatus = get({ subscribe }).snapshot?.github.status;
    update((s) => ({ ...s, loading: true }));

    const pending = transport
      .fetch(refresh)
      .then((snapshot) => {
        if (snapshot.github.status === "ready" && (refresh || prevStatus !== "ready")) {
          transport.onGithubReady?.();
        }
        set({
          snapshot,
          loaded: true,
          loading: false,
          error: null,
        });
        return snapshot;
      })
      .catch((error) => {
        update((s) => ({
          ...s,
          loaded: true,
          loading: false,
          error: formatError(error),
        }));
        return null;
      })
      .finally(() => {
        if (inflight === pending) inflight = null;
      });

    inflight = pending;
    return pending;
  }

  return {
    subscribe,
    load: () => run(false),
    refresh: () => run(true),
    reset: () => {
      inflight = null;
      set(INITIAL_STATE);
    },
  };
}

export const credentialReadinessStore = createCredentialReadinessStore();
