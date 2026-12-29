<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import {
    isolationStore,
    readGitSigningSettings,
    saveIsolationPolicy,
  } from "../stores/isolationStore";
  import {
    signingChoice,
    signingStatus,
    withoutSigning,
    withSigning,
    type SigningChoice,
  } from "../isolation/signing";

  const view = $derived($isolationStore);

  let choice = $state<SigningChoice | null>(null);
  let problem = $state<string | null>(null);

  async function read() {
    const found = await readGitSigningSettings();
    choice = found ? signingChoice(found) : null;
    problem = found?.problem ?? null;
  }

  // The app asks in a system dialog before it saves a program and key; the
  // form stays open when the answer is no.
  async function confirmChoice() {
    if (!choice) return;
    if (await saveIsolationPolicy(withSigning(view.savedPolicy, choice))) {
      choice = null;
      problem = null;
    }
  }
</script>

<div class="flex flex-col gap-1.5 pt-2" data-testid="commit-signing">
  <span class="text-xs text-textPrimary">Commit signing</span>
  <p class="text-micro text-textMuted leading-snug">
    Lets the terminal sessions Waylode sandboxes itself, those whose program brings no sandbox of its own, and sessions in containers have commits and tags signed with your key, outside the sandbox. Claude Code, Codex and Antigravity in their own sandboxes, Manvi threads and Native sessions do not use it. Outside Waylode's own sandbox, git there follows the git settings in force there, including the repository's own, which can choose the signing program, as in any terminal. The commits Waylode makes itself do the same. In a Manvi thread that Waylode sandboxes itself, a commit that needs a signature fails while signing is on.
  </p>
  <p class="text-micro text-textMuted break-all">{signingStatus(view.savedPolicy)}</p>

  <div class="flex items-center gap-1.5">
    <button type="button" class="gp-btn" data-size="sm" onclick={() => void read()}>
      Read my git settings
    </button>
    {#if view.savedPolicy.scoped_git_signing}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={view.saving}
        onclick={() => void saveIsolationPolicy(withoutSigning(view.savedPolicy))}
      >
        Turn off signing
      </button>
    {/if}
  </div>

  {#if problem}
    <p role="alert" class="text-micro text-warn break-all">{problem}</p>
  {/if}

  {#if choice}
    <p class="text-micro text-textMuted leading-snug">
      From your global git settings, not from any repository. Files those settings include are not read.
    </p>
    <label class="flex flex-col gap-1">
      <span class="text-micro text-textMuted">Format</span>
      <select class="gp-select text-xs" bind:value={choice.format}>
        <option value="openpgp">openpgp</option>
        <option value="ssh">ssh</option>
      </select>
    </label>
    <label class="flex flex-col gap-1">
      <span class="text-micro text-textMuted">Signing program (full path)</span>
      <input type="text" class="gp-field text-xs" spellcheck="false" bind:value={choice.program} />
    </label>
    <label class="flex flex-col gap-1">
      <span class="text-micro text-textMuted">
        {choice.format === "ssh" ? "Key file (full path)" : "Key id"}
      </span>
      <input type="text" class="gp-field text-xs" spellcheck="false" bind:value={choice.signing_key} />
    </label>
    <div>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={view.saving}
        onclick={() => void confirmChoice()}
      >
        Use for sandboxed sessions…
      </button>
    </div>
  {/if}
</div>
