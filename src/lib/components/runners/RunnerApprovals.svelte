<script lang="ts">
  import { KeyRound } from "@lucide/svelte";
  import Toggle from "../Toggle.svelte";
  import {
    signinAccountNameError,
    tokenSavedLabel,
    type ApprovalList,
    type ApprovalTier,
    type ApprovalView,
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
    onGrant: (
      runnerId: string,
      tier: ApprovalTier,
      remotePath: string | null,
    ) => void | Promise<void>;
    onRevoke: (approvalId: string) => void | Promise<void>;
    /** `account`: the named sign-in account to hand over, null for the unnamed token. */
    onToggleSignin: (
      approvalId: string,
      enabled: boolean,
      account: string | null,
    ) => void | Promise<void>;
    /** `account`: the name to save the token under, null for the unnamed token. */
    onSaveToken: (token: string, account: string | null) => void | Promise<void>;
    onRemoveToken: (account: string | null) => void | Promise<void>;
  } = $props();

  let grantRunnerId = $state("");
  let grantFolder = $state("");
  let token = $state("");
  let tokenAccount = $state("");
  /** The account picked on a row whose switch is still off, by approval id. */
  let pickedAccount = $state<Record<string, string>>({});

  const namedAccounts = $derived(list?.signin_accounts ?? []);
  const tokenAccountError = $derived(
    tokenAccount.trim() ? signinAccountNameError(tokenAccount) : null,
  );

  /** The account a row shows: the one in use while the switch is on, else the one picked for turning it on. */
  function rowAccount(approval: ApprovalView): string {
    return approval.use_mac_signin
      ? (approval.mac_signin_account ?? "")
      : (pickedAccount[approval.id] ?? "");
  }

  function pickAccount(approval: ApprovalView, value: string) {
    if (approval.use_mac_signin) {
      // Moving a host that is on to another account is a new grant, confirmed on the Mac.
      void onToggleSignin(approval.id, true, value || null);
    } else {
      pickedAccount = { ...pickedAccount, [approval.id]: value };
    }
  }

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
    if (!typed.trim() || tokenAccountError) return;
    await onSaveToken(typed, tokenAccount.trim() || null);
  }
</script>

<div class="flex flex-col gap-2" data-testid="runner-approvals">
  <h4 class="gp-label flex items-center gap-1.5">
    <KeyRound size={12} />
    <span>Approved hosts &amp; Mac sign-in</span>
  </h4>
  <p class="text-micro text-textMuted">
    A host or folder must be approved here, on this computer, before a session starts on it. Waylode
    asks you in a dialog on this computer each time. Nothing else can grant or revoke an approval.
  </p>

  {#if list === null && pending}
    <p class="text-meta text-textMuted" data-testid="approvals-pending">Reading approvals…</p>
  {:else if list === null}
    <p class="text-meta text-textMuted" data-testid="approvals-unavailable">
      Approvals couldn't be read.
    </p>
  {:else}
    {#if list.truncated || list.refused > 0}
      <div
        class="gp-notice text-meta"
        data-tone="warn"
        role="status"
        data-testid="approvals-partial"
      >
        {#if list.truncated}This is not every approval: there are more than are read at once.{/if}
        {#if list.refused > 0}
          {list.refused} entr{list.refused === 1 ? "y" : "ies"} in the approvals folder couldn't be used
          and
          {list.refused === 1 ? "is" : "are"} not shown.
        {/if}
      </div>
    {/if}

    {#if list.approvals.length === 0}
      <p class="text-meta text-textMuted" data-testid="approvals-empty">
        No host or folder is approved yet.
      </p>
    {:else}
      <ul class="flex flex-col gap-2">
        {#each list.approvals as approval (approval.id)}
          <li
            class="gp-card p-2.5 flex flex-col gap-1.5 bg-background/40"
            data-testid="approval-row"
          >
            <div class="flex items-center justify-between gap-2 flex-wrap">
              <div class="min-w-0">
                <div class="text-xs font-medium text-textPrimary truncate">
                  {approval.runner_label}
                  <span class="gp-chip ml-1" data-tone="neutral">
                    {approval.tier === "host" ? "Host" : "Folder"}
                  </span>
                  <span
                    class="gp-chip ml-1"
                    data-tone={approval.status === "valid" ? "ok" : "warn"}
                    data-testid="approval-status"
                  >
                    {approval.status === "valid"
                      ? "valid"
                      : "unverified (host not readable just now)"}
                  </span>
                  {#if approval.mac_signin_label}
                    <span class="gp-chip ml-1" data-tone="warn" data-testid="approval-signin-label">
                      {approval.mac_signin_label}
                    </span>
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
            <div class="flex items-center gap-2 flex-wrap" data-testid="approval-signin-switch">
              <Toggle
                label="Use my Mac's Claude sign-in on this host"
                checked={approval.use_mac_signin}
                disabled={busy === `signin:${approval.id}`}
                onchange={(next) =>
                  void onToggleSignin(
                    approval.id,
                    next,
                    next ? rowAccount(approval) || null : null,
                  )}
              />
              {#if namedAccounts.length > 0}
                <select
                  class="gp-select text-micro"
                  aria-label="Sign-in account for this host"
                  value={rowAccount(approval)}
                  disabled={busy === `signin:${approval.id}`}
                  onchange={(event) => pickAccount(approval, event.currentTarget.value)}
                  data-testid="approval-signin-account"
                >
                  <option value="">Unnamed token</option>
                  {#each namedAccounts as account (account.name)}
                    <option value={account.name}>{account.name}</option>
                  {/each}
                </select>
              {/if}
            </div>
          </li>
        {/each}
      </ul>
    {/if}

    {#if list.ended.length > 0}
      <ul class="text-micro text-textMuted flex flex-col gap-0.5" data-testid="approvals-ended">
        {#each list.ended as ended (ended.id)}
          <li>
            Ended: <span class="font-mono">{ended.remote_path}</span> ({ENDED_REASON[
              ended.reason
            ] ?? ended.reason})
          </li>
        {/each}
      </ul>
    {/if}
  {/if}

  <form
    class="gp-card p-3 flex flex-col gap-2 bg-background/60"
    onsubmit={(event) => {
      event.preventDefault();
      void onGrant(
        selectedRunner,
        grantFolder.trim() ? "folder" : "host",
        grantFolder.trim() || null,
      );
    }}
  >
    <div class="gp-label">Approve a host or folder</div>
    <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
      <select
        class="gp-select"
        bind:value={grantRunnerId}
        aria-label="Runner to approve"
        data-testid="approval-runner-select"
      >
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

  <form
    class="gp-card p-3 flex flex-col gap-2 bg-background/60"
    onsubmit={submitToken}
    data-testid="signin-token-form"
  >
    <div class="gp-label">Mac sign-in token</div>
    <p class="text-micro text-textMuted">
      Run <code class="font-mono">claude setup-token</code> in your own terminal and paste the result
      here. For a host with the switch above on, Waylode hands that token to the Claude agent it starts
      there, once, through a pipe, never on a command line. Claude Code can strip it from the commands
      the agent runs (its subprocess scrub, one layer and not a guarantee), but other processes running
      as you on that host, or a compromised host, can still take it. It lasts a year and the provider
      documents no way to revoke it.
    </p>
    <p class="text-micro text-textMuted">
      On a Mac the token is an app-owned login-Keychain item that Waylode creates and reads itself,
      not through
      <code class="font-mono">/usr/bin/security</code>, so the Keychain asks you before any other
      process reads it. The saved Claude API key is stored the same way.
    </p>
    <div class="flex items-center gap-2">
      <input
        type="text"
        class="gp-field w-36 font-mono text-micro"
        placeholder="Account name"
        autocomplete="off"
        spellcheck="false"
        maxlength="32"
        bind:value={tokenAccount}
        aria-label="Sign-in account name (blank saves the unnamed token)"
        aria-invalid={tokenAccountError ? "true" : undefined}
        data-testid="signin-token-account"
      />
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
      <button
        type="submit"
        class="gp-btn"
        data-size="sm"
        disabled={!token.trim() || !!tokenAccountError || busy === "token-save"}
        data-testid="signin-token-save"
      >
        Save
      </button>
    </div>
    {#if tokenAccountError}
      <p class="text-micro text-danger" role="alert" data-testid="signin-token-account-error">
        {tokenAccountError}
      </p>
    {/if}
    <p class="text-micro text-textMuted">
      Give each Claude account its own name (for example <code class="font-mono">work</code>) to
      keep several; leave the name blank for the unnamed token. Each host above uses the account
      picked beside its switch; a session can pick another saved account when it starts, and Waylode
      asks you to confirm it each time.
    </p>
    <ul class="flex flex-col gap-1" data-testid="signin-accounts">
      <li class="flex items-center justify-between gap-2">
        <span class="text-micro text-textMuted" data-testid="signin-token-saved">
          Unnamed token · {tokenSavedLabel(list?.mac_signin_token_saved ?? null)}
        </span>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={list?.mac_signin_token_saved !== true || busy === "token-remove:"}
          onclick={() => void onRemoveToken(null)}
          data-testid="signin-token-remove"
        >
          Remove
        </button>
      </li>
      {#each namedAccounts as account (account.name)}
        <li class="flex items-center justify-between gap-2" data-testid="signin-account-row">
          <span class="text-micro text-textMuted">
            <span class="font-mono text-textPrimary">{account.name}</span> · {tokenSavedLabel(
              account.saved,
            )}
          </span>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={busy === `token-remove:${account.name}`}
            onclick={() => void onRemoveToken(account.name)}
            data-testid="signin-account-remove"
          >
            Remove
          </button>
        </li>
      {/each}
    </ul>
    {#if list && list.signin_accounts === null}
      <p class="text-micro text-textMuted" data-testid="signin-accounts-unavailable">
        The named accounts couldn't be listed just now.
      </p>
    {/if}
  </form>
</div>
