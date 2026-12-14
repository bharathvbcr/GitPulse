import { invoke } from "../ipc/invoke";

export interface GitCredentialHelperStatus {
  configured: boolean;
  helpers: string[];
  detail: string;
}

export async function readGitCredentialHelperStatus(): Promise<GitCredentialHelperStatus> {
  return invoke<GitCredentialHelperStatus>("cmd_git_credential_helper_status");
}
