<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * What Contained sessions see of the repository's `.env` files and of the
   * tokens in Waylode's environment. Both switches are off until turned on, and
   * loosening one is confirmed by a dialog the OS draws from Rust.
   */
  import SettingToggle from "./SettingToggle.svelte";
  import {
    isolationStore,
    readRepoCommonDir,
    saveIsolationPolicy,
  } from "../stores/isolationStore";
  import { mayReadRepoEnv, withRepoEnvReadable } from "../isolation/repoEnv";

  let { active = true, repoPath = null }: { active?: boolean; repoPath?: string | null } = $props();

  const view = $derived($isolationStore);
  const hidden = $derived(view.savedPolicy.protect_repo_env ?? false);
  /** The repository the exception is for, once its shared Git directory is known. */
  let repo = $state<{ path: string; commonDir: string } | null>(null);

  $effect(() => {
    if (!active || !hidden || !repoPath) return;
    const path = repoPath;
    let current = true;
    void readRepoCommonDir(path).then((commonDir) => {
      if (current) repo = commonDir ? { path, commonDir } : null;
    });
    return () => {
      current = false;
    };
  });
</script>

<div class="flex flex-col pt-2" data-testid="contained-env">
  {#if !hidden}
    <p class="text-micro text-textMuted">Contained sessions can read .env files in the repository.</p>
  {/if}
  <SettingToggle
    label="Hide .env files from Contained sessions"
    description="Dev servers and tests run inside the session will not see them either, and Git there sees a committed .env file as changed. Works for Claude Code, Grok and shells, not Codex or Antigravity. On Linux, .env files created after a Grok or shell session starts stay readable."
    checked={hidden}
    disabled={view.saving}
    onchange={(next) => void saveIsolationPolicy({ ...view.savedPolicy, protect_repo_env: next })}
  />
  {#if hidden && repo && repo.path === repoPath}
    {@const commonDir = repo.commonDir}
    <SettingToggle
      label="Let sessions in this repository read them"
      description="Covers every worktree of this repository."
      checked={mayReadRepoEnv(view.savedPolicy, commonDir)}
      disabled={view.saving}
      onchange={(next) => void saveIsolationPolicy(withRepoEnvReadable(view.savedPolicy, commonDir, next))}
    />
  {/if}
  <SettingToggle
    label="Do not pass my tokens to Claude, Codex and Antigravity"
    description="Removes variables such as GH_TOKEN and AWS_SECRET_ACCESS_KEY from Contained sessions. Their own sign-in keys stay. Claude on Bedrock or Vertex loses its cloud credentials."
    checked={view.savedPolicy.scrub_agent_credentials ?? false}
    disabled={view.saving}
    onchange={(next) => void saveIsolationPolicy({ ...view.savedPolicy, scrub_agent_credentials: next })}
  />
</div>
