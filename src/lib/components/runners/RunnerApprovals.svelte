<script lang="ts">
  import { KeyRound } from "@lucide/svelte";
  import Toggle from "../Toggle.svelte";
  import {
    tokenSavedLabel,
    type ApprovalList,
    type ApprovalTier,
    type RunnerView,
  } from "../../runners/client";

  let {
    list,
    runners,
    busy = null,
    pending = false,
    onGrant,
    onRevoke,
    onToggleSignin,
    onSaveToken,
    onRemoveToken,
  }: {
    list: ApprovalList | null;
    runners: RunnerView[];
    busy?: string | null;
    /** The approvals have not been read yet (not the same as "couldn't be read"). */
    pending?: boolean;
    onGrant: (runnerId: string, tier: ApprovalTier, remotePath: string | null) => void | Promise<void>;
    onRevoke: (approvalId: string) => void | Promise<void>;
    onToggleSignin: (approvalId: string, enabled: boolean) => void | Promise<void>;
    onSaveToken: (token: string) => void | Promise<void>;
    onRemoveToken: () => void | Promise<void>;
  } = $props();

  let grantRunnerId = $state("");
  let grantFolder = $state("");
  let token = $state("");

  const ENDED_REASON: Record<string, string> = {
    expired: "not used for 90 days",
    host_key_changed: "the host's key changed",
    target_changed: "the host's address changed",
  };

  const selectedRunner = $derived(grantRunnerId || runners[0]?.id || "");

  async function submitToken(event: SubmitEvent) {
    event.preventDefault();
    const typed = token;
    // Cleared before anything else happens: the secret is not kept in the page
    // while the save runs, and a failed save asks for it again.
    token = "";
    if (!typed.trim()) return;
    await onSaveToken(typed);
  }
</script>

<div class="flex flex-col gap-2" data-testid="runner-approvals">
  <h4 class="gp-label flex items-center gap-1.5">
    <KeyRound size={12} />
    <span>Approved hosts &amp; Mac sign-in</span>
  </h4>
  <p class="text-micro text-textMuted">
    A host or folder must be approved here, on this computer, before a session starts on it. Waylode asks you in a
    dialog on this computer each time. Nothing else can grant or revoke an approval.
  </p>

  {#if list === null && pending}
    <p class="text-meta text-textMuted" data-testid="approvals-pending">Reading approvals…</p>
  {:else if list === null}
    <p class="text-meta text-textMuted" data-testid="approvals-unavailable">Approvals couldn't be read.</p>
  {:else}
    {#if list.truncated || list.refused > 0}
      <div class="gp-notice text-meta" data-tone="warn" role="status" data-testid="approvals-partial">
        {#if list.truncated}This is not every approval: there are more than are read at once.{/if}
        {#if list.refused > 0}
          {list.refused} entr{list.refused === 1 ? "y" : "ies"} in the approvals folder couldn't be used and
          {list.refused === 1 ? "is" : "are"} not shown.
        {/if}
      </div>
    {/if}

    {#if list.approvals.length === 0}
      <p class="text-meta text-textMuted" data-testid="approvals-empty">No host or folder is approved yet.</p>
    {:else}
      <ul class="flex flex-col gap-2">
        {#each list.approvals as approval (approval.id)}
          <li class="gp-card p-2.5 flex flex-col gap-1.5 bg-background/40" data-testid="approval-row">
            <div class="flex items-center justify-between gap-2 flex-wrap">
              <div class="min-w-0">
                <div class="text-xs font-medium text-textPrimary truncate">
                  {approval.runner_label}
                  <span class="gp-chip ml-1" data-tone="neutral">{approval.tier === "host" ? "Host" : "Folder"}</span>
                  <span class="gp-chip ml-1" data-tone={approval.status === "valid" ? "ok" : "warn"} data-testid="approval-status">
                    {approval.status === "valid" ? "valid" : "unverified (host not readable just now)"}
                  </span>
                  {#if approval.mac_signin_label}
                    <span class="gp-chip ml-1" data-tone="warn" data-testid="approval-signin-label">{approval.mac_signin_label}</span>
                  {/if}
                </div>
                <div class="text-micro text-textMuted font-mono truncate">
                  {approval.remote_path} · expires {approval.expires_at}
                </div>
              </div>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                disabled={busy === `revoke:${approval.id}`}
                onclick={() => void onRevoke(approval.id)}
                data-testid="approval-revoke-btn"
              >
                Revoke
              </button>
            </div>
            <div data-testid="approval-signin-switch">
              <Toggle
                label="Use my Mac's Claude sign-in on this host"
                checked={approval.use_mac_signin}
                disabled={busy === `signin:${approval.id}`}
                onchange={(next) => void onToggleSignin(approval.id, next)}
              />
            </div>
          </li>
        {/each}
      </ul>
    {/if}

    {#if list.ended.length > 0}
      <ul class="text-micro text-textMuted flex flex-col gap-0.5" data-testid="approvals-ended">
        {#each list.ended as ended (ended.id)}
          <li>
            Ended: <span class="font-mono">{ended.remote_path}</span> ({ENDED_REASON[ended.reason] ?? ended.reason})
          </li>
        {/each}
      </ul>
    {/if}
  {/if}

  <form
    class="gp-card p-3 flex flex-col gap-2 bg-background/60"
    onsubmit={(event) => {
      event.preventDefault();
      void onGrant(selectedRunner, grantFolder.trim() ? "folder" : "host", grantFolder.trim() || null);
    }}
  >
    <div class="gp-label">Approve a host or folder</div>
    <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
      <select class="gp-select" bind:value={grantRunnerId} aria-label="Runner to approve" data-testid="approval-runner-select">
        {#each runners as runner (runner.id)}
          <option value={runner.id}>{runner.label} ({runner.alias})</option>
        {/each}
      </select>
      <input
        type="text"
        class="gp-field font-mono text-micro"
        placeholder="Absolute folder on the host (blank approves the whole host)"
        bind:value={grantFolder}
        aria-label="Folder on the host"
        data-testid="approval-folder-input"
      />
    </div>
    <div class="flex justify-end">
      <button
        type="submit"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        disabled={!selectedRunner || busy === "approval-grant"}
        data-testid="approval-grant-btn"
      >
        {grantFolder.trim() ? "Approve folder" : "Approve host"}
      </button>
    </div>
  </form>

  <form class="gp-card p-3 flex flex-col gap-2 bg-background/60" onsubmit={submitToken} data-testid="signin-token-form">
    <div class="gp-label">Mac sign-in token</div>
    <p class="text-micro text-textMuted">
      Run <code class="font-mono">claude setup-token</code> in your own terminal and paste the result here. For a host
      with the switch above on, Waylode hands that token to the Claude agent it starts there, once, through a pipe,
      never on a command line. Claude Code can strip it from the commands the agent runs (its subprocess scrub, one
      layer and not a guarantee), but other processes running as you on that host, or a compromised host, can still
      take it. It lasts a year and the provider documents no way to revoke it.
    </p>
    <p class="text-micro text-textMuted">
      On a Mac the token is an app-owned login-Keychain item that Waylode creates and reads itself, not through
      <code class="font-mono">/usr/bin/security</code>, so the Keychain asks you before any other process reads it. The
      saved Claude API key is stored the same way.
    </p>
    <div class="flex items-center gap-2">
      <input
        type="password"
        class="gp-field flex-1 font-mono text-micro"
        placeholder="Paste the setup token"
        autocomplete="off"
        spellcheck="false"
        bind:value={token}
        aria-label="Claude sign-in token"
        data-testid="signin-token-input"
      />
      <button type="submit" class="gp-btn" data-size="sm" disabled={!token.trim() || busy === "token-save"} data-testid="signin-token-save">
        Save
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={list?.mac_signin_token_saved !== true || busy === "token-remove"}
        onclick={() => void onRemoveToken()}
        data-testid="signin-token-remove"
      >
        Remove
      </button>
    </div>
    <div class="text-micro text-textMuted" data-testid="signin-token-saved">{tokenSavedLabel(list?.mac_signin_token_saved ?? null)}</div>
  </form>
</div>
