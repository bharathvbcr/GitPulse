<script lang="ts">
  import {
    CheckCircle2,
    KeyRound,
    LoaderCircle,
    Plus,
    RefreshCw,
    ShieldCheck,
    Trash2,
    X,
  } from "@lucide/svelte";
  import {
    forgeKindLabel,
    listForgeAccounts,
    removeForgeAccount,
    revokeForgeAccountToken,
    saveForgeAccount,
    testForgeAccount,
    type ForgeAccountView,
    type ForgeAuthTestResult,
    type ForgeKind,
  } from "../../forge/client";
  import { formatError } from "../../ui/formatError";

  let {
    open = false,
    onClose,
    onChanged,
  }: {
    open?: boolean;
    onClose?: () => void;
    onChanged?: () => void;
  } = $props();

  let accounts = $state<ForgeAccountView[]>([]);
  let loading = $state(false);
  let busyKey = $state<string | null>(null);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let testResults = $state<Record<string, ForgeAuthTestResult>>({});

  // Add / update host form
  let formKind = $state<ForgeKind>("git_lab");
  let formLabel = $state("");
  let formHostUrl = $state("");
  let formToken = $state("");
  let saving = $state(false);

  const FORGE_OPTIONS: Array<{ value: ForgeKind; label: string; placeholder: string }> = [
    { value: "git_lab", label: "GitLab (self-hosted or cloud)", placeholder: "https://gitlab.acme.internal" },
    { value: "gitea", label: "Gitea", placeholder: "https://gitea.example.org" },
    { value: "forgejo", label: "Forgejo / Codeberg", placeholder: "https://codeberg.org" },
    { value: "bitbucket", label: "Bitbucket", placeholder: "https://bitbucket.org" },
    { value: "git_hub", label: "GitHub", placeholder: "https://github.com" },
  ];

  const hostPlaceholder = $derived(
    FORGE_OPTIONS.find((opt) => opt.value === formKind)?.placeholder ?? "https://forge.example.org",
  );

  function tokenStatusBadge(account: ForgeAccountView): { label: string; tone: "ok" | "accent" | "warn" | "neutral" } {
    if (account.token_source === "keychain") return { label: "Keychain verified", tone: "ok" };
    if (account.token_source === "gh_cli") return { label: "Connected · gh CLI", tone: "ok" };
    if (account.token_source === "env") return { label: "Env token", tone: "accent" };
    return { label: "Token needed", tone: "warn" };
  }

  async function refresh() {
    loading = true;
    error = null;
    try {
      accounts = await listForgeAccounts();
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    if (open) {
      void refresh();
    }
  });

  function prefillAccount(account: ForgeAccountView) {
    formKind = account.kind;
    formLabel = account.label;
    formHostUrl = account.api_base_url;
    formToken = "";
    notice = null;
    error = null;
  }

  async function handleSave(event: SubmitEvent) {
    event.preventDefault();
    if (!formHostUrl.trim()) {
      error = "Enter an HTTPS host URL (for example https://gitlab.acme.internal).";
      return;
    }
    saving = true;
    error = null;
    notice = null;
    try {
      const saved = await saveForgeAccount({
        kind: formKind,
        label: formLabel,
        hostUrl: formHostUrl,
        token: formToken || null,
      });
      // Immediately clear plaintext token from component memory.
      formToken = "";
      const verified = await testForgeAccount(saved.kind, saved.api_base_url);
      testResults = { ...testResults, [saved.id]: verified };
      if (verified.ok) {
        notice = `${verified.message}. Saved to OS Keychain.`;
      } else {
        notice = `Saved ${saved.host}, but verification returned: ${verified.message}`;
      }
      formLabel = "";
      formHostUrl = "";
      await refresh();
      onChanged?.();
    } catch (err) {
      error = formatError(err);
    } finally {
      saving = false;
    }
  }

  async function handleTest(account: ForgeAccountView) {
    busyKey = `test:${account.id}`;
    error = null;
    notice = null;
    try {
      const res = await testForgeAccount(account.kind, account.api_base_url);
      testResults = { ...testResults, [account.id]: res };
      if (res.ok) notice = res.message;
      else error = res.message;
    } catch (err) {
      error = formatError(err);
    } finally {
      busyKey = null;
    }
  }

  async function handleRevoke(account: ForgeAccountView) {
    busyKey = `revoke:${account.id}`;
    error = null;
    notice = null;
    try {
      await revokeForgeAccountToken(account.kind, account.host);
      notice = `Revoked Keychain token for ${account.host}.`;
      await refresh();
      onChanged?.();
    } catch (err) {
      error = formatError(err);
    } finally {
      busyKey = null;
    }
  }

  async function handleRemove(account: ForgeAccountView) {
    busyKey = `remove:${account.id}`;
    error = null;
    notice = null;
    try {
      await removeForgeAccount(account.host);
      notice = `Removed custom forge host ${account.host}.`;
      await refresh();
      onChanged?.();
    } catch (err) {
      error = formatError(err);
    } finally {
      busyKey = null;
    }
  }
</script>

{#if open}
  <aside
    class="gp-card bg-surface/95 border border-edge flex flex-col gap-3 p-4 w-full lg:w-[360px] shrink-0 self-start"
    aria-label="Accounts and Forges"
    data-testid="forge-accounts-drawer"
  >
    <header class="flex items-center justify-between gap-2 pb-1">
      <div class="flex items-center gap-2 min-w-0">
        <KeyRound size={15} class="text-accent shrink-0" />
        <div class="min-w-0">
          <h3 class="text-xs font-semibold text-textPrimary truncate">Accounts &amp; Forges</h3>
          <p class="text-micro text-textMuted truncate">Tokens stored in OS Keychain · never sent to webview</p>
        </div>
      </div>
      <div class="flex items-center gap-1 shrink-0">
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          aria-label="Refresh forge accounts"
          disabled={loading}
          onclick={() => void refresh()}
        >
          <RefreshCw size={12} class={loading ? "animate-spin" : ""} />
        </button>
        {#if onClose}
          <button
            type="button"
            class="gp-icon-btn"
            data-size="sm"
            aria-label="Close Accounts and Forges drawer"
            onclick={onClose}
          >
            <X size={13} />
          </button>
        {/if}
      </div>
    </header>

    {#if error}
      <div class="gp-notice text-meta" data-tone="danger" role="alert">{error}</div>
    {/if}
    {#if notice}
      <div class="gp-notice text-meta" data-tone="ok" role="status">{notice}</div>
    {/if}

    <section class="flex flex-col gap-2" aria-label="Configured forge accounts">
      {#if loading && accounts.length === 0}
        <div class="text-meta text-textMuted flex items-center gap-2 py-2">
          <LoaderCircle size={13} class="animate-spin" />
          <span>Loading configured forges…</span>
        </div>
      {:else}
        {#each accounts as account (account.id)}
          {@const badge = tokenStatusBadge(account)}
          {@const lastTest = testResults[account.id]}
          <div
            class="gp-card p-3 bg-background/60 border border-edge/65 flex flex-col gap-2"
            data-testid="forge-account-card"
            data-forge-host={account.host}
          >
            <div class="flex items-start justify-between gap-2">
              <div class="min-w-0">
                <div class="flex items-center gap-1.5 flex-wrap">
                  <span class="text-xs font-semibold text-textPrimary truncate">{account.label}</span>
                  <span class="gp-chip" data-tone="neutral">{forgeKindLabel(account.kind)}</span>
                </div>
                <div class="text-micro text-textMuted font-mono truncate mt-0.5">{account.host}</div>
              </div>
              <span class="gp-chip shrink-0" data-tone={badge.tone}>
                {#if badge.tone === "ok"}<ShieldCheck size={10} />{/if}
                <span>{badge.label}</span>
              </span>
            </div>

            {#if lastTest}
              <div
                class="text-micro px-2 py-1 rounded bg-surface/80 border border-edge/35"
                class:text-ok={lastTest.ok}
                class:text-danger={!lastTest.ok}
              >
                {lastTest.message}
              </div>
            {/if}

            <div class="flex items-center gap-1.5 flex-wrap">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                disabled={busyKey !== null}
                onclick={() => void handleTest(account)}
                data-testid={`forge-test-${account.host}`}
              >
                {#if busyKey === `test:${account.id}`}
                  <LoaderCircle size={11} class="animate-spin" />
                {:else}
                  <CheckCircle2 size={11} />
                {/if}
                <span>Test</span>
              </button>

              {#if !account.has_token}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-variant="primary"
                  disabled={busyKey !== null}
                  onclick={() => prefillAccount(account)}
                >
                  <KeyRound size={11} />
                  <span>Add token</span>
                </button>
              {/if}

              {#if account.token_source === "keychain"}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={busyKey !== null}
                  onclick={() => void handleRevoke(account)}
                  data-testid={`forge-revoke-${account.host}`}
                >
                  <span>Revoke</span>
                </button>
              {/if}

              {#if !account.built_in}
                <button
                  type="button"
                  class="gp-icon-btn ml-auto"
                  data-size="sm"
                  aria-label={`Remove ${account.host}`}
                  disabled={busyKey !== null}
                  onclick={() => void handleRemove(account)}
                  data-testid={`forge-remove-${account.host}`}
                >
                  <Trash2 size={12} />
                </button>
              {/if}
            </div>
          </div>
        {/each}
      {/if}
    </section>

    <form
      class="gp-card p-3 bg-background/70 border border-edge/90 flex flex-col gap-2.5"
      onsubmit={handleSave}
      data-testid="forge-add-host-form"
    >
      <div class="flex items-center gap-1.5 text-xs font-semibold text-textPrimary">
        <Plus size={13} class="text-accent" />
        <span>Add forge host</span>
      </div>

      <label class="flex flex-col gap-1 text-micro text-textMuted">
        <span>Forge type</span>
        <select class="gp-select" bind:value={formKind} aria-label="Forge type" data-testid="forge-type-select">
          {#each FORGE_OPTIONS as opt (opt.value)}
            <option value={opt.value}>{opt.label}</option>
          {/each}
        </select>
      </label>

      <label class="flex flex-col gap-1 text-micro text-textMuted">
        <span>Host URL</span>
        <input
          type="url"
          class="gp-field"
          placeholder={hostPlaceholder}
          bind:value={formHostUrl}
          aria-label="Forge host URL"
          required
          data-testid="forge-host-url-input"
        />
      </label>

      <label class="flex flex-col gap-1 text-micro text-textMuted">
        <span>Display label (optional)</span>
        <input
          type="text"
          class="gp-field"
          placeholder="e.g. Acme Self-Hosted GitLab"
          bind:value={formLabel}
          aria-label="Forge display label"
          data-testid="forge-label-input"
        />
      </label>

      <label class="flex flex-col gap-1 text-micro text-textMuted">
        <span>Personal Access Token</span>
        <input
          type="password"
          autocomplete="off"
          class="gp-field"
          placeholder="Stored in OS Keychain"
          bind:value={formToken}
          aria-label="Personal access token"
          data-testid="forge-token-input"
        />
      </label>

      <button
        type="submit"
        class="gp-btn w-full justify-center"
        data-variant="primary"
        data-size="sm"
        disabled={saving || !formHostUrl.trim()}
        data-testid="forge-save-host-btn"
      >
        {#if saving}
          <LoaderCircle size={12} class="animate-spin" />
        {:else}
          <ShieldCheck size={12} />
        {/if}
        <span>Verify &amp; Save to Keychain</span>
      </button>
    </form>
  </aside>
{/if}
