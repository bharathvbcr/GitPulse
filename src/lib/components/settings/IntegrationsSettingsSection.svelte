<script lang="ts">
  import { Check, KeyRound, LoaderCircle, ShieldAlert, Trash2 } from "@lucide/svelte";
  import {
    deleteIntegrationCredential,
    getExternalSourcesConfig,
    getIntegrationCredentialStatus,
    saveExternalSourcesConfig,
    saveIntegrationCredential,
    testIntegrationConnection,
    type CredentialSource,
    type ExternalSourcesConfigFile,
    type IntegrationCredentialStatus,
    type IntegrationProvider,
  } from "../../forge/client";
  import { formatError } from "../../ui/formatError";
  import { isTauri } from "../../platform";
  import Checkbox from "../Checkbox.svelte";

  let {
    provider,
    active = false,
  }: {
    provider: IntegrationProvider;
    active?: boolean;
  } = $props();

  let status = $state<IntegrationCredentialStatus | null>(null);
  let externalConfig = $state<ExternalSourcesConfigFile>({});
  let loaded = $state(false);
  let busy = $state(false);
  let testing = $state(false);
  let notice = $state<string | null>(null);
  let error = $state<string | null>(null);

  // Masked token input (never pre-populated from backend; cleared after save).
  let tokenInput = $state("");

  // Non-secret provider fields
  let gitlabHost = $state("gitlab.com");
  let bitbucketHost = $state("bitbucket.org");

  let linearAccountId = $state("linear");
  let linearTeamKey = $state("");
  let linearEnabled = $state(false);
  let linearConsent = $state(false);

  let jiraBaseUrl = $state("https://acme.atlassian.net");
  let jiraProjectKey = $state("");
  let jiraEmail = $state("");
  let jiraAccountId = $state("jira");
  let jiraEnabled = $state(false);
  let jiraConsent = $state(false);

  let trelloApiBaseUrl = $state("https://api.trello.com");
  let trelloBoardId = $state("");
  let trelloListFilter = $state("");
  let trelloAccountId = $state("trello");
  let trelloEnabled = $state(false);
  let trelloConsent = $state(false);

  function extractHost(urlStr: string, fallback: string): string {
    try {
      const parsed = new URL(urlStr.trim());
      return parsed.host || fallback;
    } catch {
      return fallback;
    }
  }

  function currentAccount(): string {
    switch (provider) {
      case "gitlab":
        return gitlabHost.trim() || "gitlab.com";
      case "bitbucket":
        return bitbucketHost.trim() || "bitbucket.org";
      case "linear":
        return "linear";
      case "jira":
        return extractHost(jiraBaseUrl, "jira");
      case "trello":
        return "trello";
    }
  }

  function providerTitle(p: IntegrationProvider): string {
    switch (p) {
      case "gitlab":
        return "GitLab";
      case "bitbucket":
        return "Bitbucket";
      case "linear":
        return "Linear";
      case "jira":
        return "Jira";
      case "trello":
        return "Trello";
    }
  }

  function providerHint(p: IntegrationProvider): string {
    switch (p) {
      case "gitlab":
        return "Personal access token stored in the OS credential vault (fallback: GITLAB_TOKEN / GL_TOKEN).";
      case "bitbucket":
        return "Bearer token or username:app_password stored in the OS credential vault (fallback: BITBUCKET_TOKEN).";
      case "linear":
        return "API key stored in the OS credential vault (fallback: LINEAR_API_KEY). Non-secret settings save to external-sources.json.";
      case "jira":
        return "API token stored in the OS credential vault (fallback: JIRA_API_TOKEN). Non-secret site settings save to external-sources.json.";
      case "trello":
        return "API token stored in the OS credential vault (fallback: TRELLO_TOKEN). Non-secret board settings save to external-sources.json.";
    }
  }

  function statusBadgeLabel(source: CredentialSource | undefined): string {
    switch (source) {
      case "keychain":
        return "Saved in Vault";
      case "env":
        return "From environment";
      default:
        return "Not configured";
    }
  }

  function statusBadgeTone(source: CredentialSource | undefined): string {
    switch (source) {
      case "keychain":
        return "ok";
      case "env":
        return "accent";
      default:
        return "neutral";
    }
  }

  async function refreshState() {
    if (!isTauri()) {
      loaded = true;
      return;
    }
    error = null;
    try {
      if (provider === "linear" || provider === "jira" || provider === "trello") {
        const cfg = await getExternalSourcesConfig();
        externalConfig = cfg;
        if (provider === "linear" && cfg.linear) {
          linearAccountId = cfg.linear.account_id || "linear";
          linearTeamKey = cfg.linear.team_key ?? "";
          linearEnabled = cfg.linear.enabled;
          linearConsent = cfg.linear.consent_at != null;
        } else if (provider === "jira" && cfg.jira) {
          jiraBaseUrl = cfg.jira.base_url || "https://acme.atlassian.net";
          jiraProjectKey = cfg.jira.project_key || "";
          jiraEmail = cfg.jira.email ?? "";
          jiraAccountId = cfg.jira.account_id || "jira";
          jiraEnabled = cfg.jira.enabled;
          jiraConsent = cfg.jira.consent_at != null;
        } else if (provider === "trello" && cfg.trello) {
          trelloApiBaseUrl = cfg.trello.api_base_url || "https://api.trello.com";
          trelloBoardId = cfg.trello.board_id || "";
          trelloListFilter = cfg.trello.list_filter ?? "";
          trelloAccountId = cfg.trello.account_id || "trello";
          trelloEnabled = cfg.trello.enabled;
          trelloConsent = cfg.trello.consent_at != null;
        }
      }
      status = await getIntegrationCredentialStatus(provider, currentAccount());
    } catch (err) {
      error = formatError(err);
    } finally {
      loaded = true;
    }
  }

  $effect(() => {
    if (active && !loaded) {
      void refreshState();
    }
  });

  async function handleSave(event: SubmitEvent) {
    event.preventDefault();
    busy = true;
    error = null;
    notice = null;
    try {
      const account = currentAccount();
      const trimmedToken = tokenInput.trim();

      if (provider === "linear" || provider === "jira" || provider === "trello") {
        const latest = await getExternalSourcesConfig().catch(() => externalConfig);
        const nowSecs = Math.floor(Date.now() / 1000);
        const nextConfig: ExternalSourcesConfigFile = { ...latest };

        if (provider === "linear") {
          nextConfig.linear = {
            team_key: linearTeamKey.trim() || null,
            account_id: linearAccountId.trim() || "linear",
            enabled: linearEnabled,
            configured: Boolean(trimmedToken || status?.saved || linearEnabled),
            consent_at: linearConsent ? (latest.linear?.consent_at ?? nowSecs) : null,
          };
        } else if (provider === "jira") {
          nextConfig.jira = {
            base_url: jiraBaseUrl.trim(),
            project_key: jiraProjectKey.trim(),
            email: jiraEmail.trim() || null,
            account_id: jiraAccountId.trim() || "jira",
            enabled: jiraEnabled,
            configured: Boolean(
              jiraBaseUrl.trim() && jiraProjectKey.trim() && (trimmedToken || status?.saved || jiraEnabled),
            ),
            consent_at: jiraConsent ? (latest.jira?.consent_at ?? nowSecs) : null,
          };
        } else if (provider === "trello") {
          nextConfig.trello = {
            api_base_url: trelloApiBaseUrl.trim() || "https://api.trello.com",
            board_id: trelloBoardId.trim(),
            list_filter: trelloListFilter.trim() || null,
            account_id: trelloAccountId.trim() || "trello",
            enabled: trelloEnabled,
            configured: Boolean(trelloBoardId.trim() && (trimmedToken || status?.saved || trelloEnabled)),
            consent_at: trelloConsent ? (latest.trello?.consent_at ?? nowSecs) : null,
          };
        }

        externalConfig = await saveExternalSourcesConfig(nextConfig);
      }

      if (trimmedToken) {
        status = await saveIntegrationCredential(provider, trimmedToken, account);
        tokenInput = "";
        notice = `Saved ${providerTitle(provider)} token to OS credential vault.`;
      } else {
        status = await getIntegrationCredentialStatus(provider, account);
        notice = `Saved ${providerTitle(provider)} settings.`;
      }
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handleTest() {
    testing = true;
    error = null;
    notice = null;
    try {
      const result = await testIntegrationConnection({
        provider,
        account: currentAccount(),
        siteBaseUrl:
          provider === "jira"
            ? jiraBaseUrl
            : provider === "trello"
              ? trelloApiBaseUrl
              : null,
        email: provider === "jira" ? jiraEmail : null,
      });
      if (result.ok) {
        notice = result.message;
      } else {
        error = result.message;
      }
    } catch (err) {
      error = formatError(err);
    } finally {
      testing = false;
    }
  }

  async function handleRemove() {
    busy = true;
    error = null;
    notice = null;
    try {
      status = await deleteIntegrationCredential(provider, currentAccount());
      tokenInput = "";
      notice =
        status.source === "env"
          ? `Removed stored ${providerTitle(provider)} token from vault (environment variable is still active).`
          : `Removed ${providerTitle(provider)} token from OS credential vault.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<form
  class="gp-card p-4 flex flex-col gap-3"
  onsubmit={handleSave}
  data-testid="integration-card-{provider}"
>
  <div class="flex items-start justify-between gap-3">
    <div class="min-w-0">
      <div class="flex items-center gap-2">
        <KeyRound size={13} class="text-accent shrink-0" />
        <h4 class="text-xs font-semibold text-textPrimary">{providerTitle(provider)}</h4>
      </div>
      <p class="text-micro text-textMuted mt-0.5 leading-relaxed">{providerHint(provider)}</p>
    </div>
    <span
      class="gp-chip shrink-0"
      data-kind="label"
      data-tone={statusBadgeTone(status?.source)}
      data-testid="integration-status-{provider}"
    >
      {statusBadgeLabel(status?.source)}
    </span>
  </div>

  {#if provider === "gitlab"}
    <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
      <label class="flex flex-col gap-1">
        <span class="text-micro text-textMuted">Host</span>
        <input
          type="text"
          class="gp-field"
          placeholder="gitlab.com"
          bind:value={gitlabHost}
          aria-label="GitLab host"
        />
      </label>
      <label class="flex flex-col gap-1">
        <span class="text-micro text-textMuted">Personal access token</span>
        <input
          type="password"
          autocomplete="off"
          class="gp-field"
          placeholder={status?.saved ? "Enter new token to rotate…" : "glpat-…"}
          bind:value={tokenInput}
          aria-label="GitLab token"
          data-testid="integration-token-gitlab"
        />
      </label>
    </div>
  {:else if provider === "bitbucket"}
    <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
      <label class="flex flex-col gap-1">
        <span class="text-micro text-textMuted">Host</span>
        <input
          type="text"
          class="gp-field"
          placeholder="bitbucket.org"
          bind:value={bitbucketHost}
          aria-label="Bitbucket host"
        />
      </label>
      <label class="flex flex-col gap-1">
        <span class="text-micro text-textMuted">Token or username:app_password</span>
        <input
          type="password"
          autocomplete="off"
          class="gp-field"
          placeholder={status?.saved ? "Enter new token to rotate…" : "token or user:app_password"}
          bind:value={tokenInput}
          aria-label="Bitbucket token"
          data-testid="integration-token-bitbucket"
        />
      </label>
    </div>
  {:else if provider === "linear"}
    <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
      <label class="flex flex-col gap-1">
        <span class="text-micro text-textMuted">Team key (optional)</span>
        <input
          type="text"
          class="gp-field"
          placeholder="ENG"
          bind:value={linearTeamKey}
          aria-label="Linear team key"
        />
      </label>
      <label class="flex flex-col gap-1">
        <span class="text-micro text-textMuted">Account label</span>
        <input
          type="text"
          class="gp-field"
          placeholder="linear"
          bind:value={linearAccountId}
          aria-label="Linear account id"
        />
      </label>
      <label class="flex flex-col gap-1">
        <span class="text-micro text-textMuted">API key</span>
        <input
          type="password"
          autocomplete="off"
          class="gp-field"
          placeholder={status?.saved ? "Enter new key to rotate…" : "lin_api_…"}
          bind:value={tokenInput}
          aria-label="Linear API key"
          data-testid="integration-token-linear"
        />
      </label>
    </div>
    <div class="flex flex-wrap items-center gap-4 pt-0.5">
      <Checkbox
        label="Enable Linear task source"
        ariaLabel="Enable Linear task source"
        checked={linearEnabled}
        onchange={(next) => (linearEnabled = next)}
      />
      <Checkbox
        label="Consent to local Linear issue sync"
        ariaLabel="Consent to local Linear issue sync"
        checked={linearConsent}
        onchange={(next) => (linearConsent = next)}
      />
    </div>
  {:else if provider === "jira"}
    <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
      <label class="flex flex-col gap-1">
        <span class="text-micro text-textMuted">Site base URL (HTTPS)</span>
        <input
          type="url"
          class="gp-field"
          placeholder="https://org.atlassian.net"
          bind:value={jiraBaseUrl}
          aria-label="Jira site base URL"
        />
      </label>
      <label class="flex flex-col gap-1">
        <span class="text-micro text-textMuted">Project key</span>
        <input
          type="text"
          class="gp-field"
          placeholder="WAY"
          bind:value={jiraProjectKey}
          aria-label="Jira project key"
        />
      </label>
      <label class="flex flex-col gap-1">
        <span class="text-micro text-textMuted">Atlassian email (optional)</span>
        <input
          type="email"
          class="gp-field"
          placeholder="you@company.com"
          bind:value={jiraEmail}
          aria-label="Jira email"
        />
      </label>
      <label class="flex flex-col gap-1">
        <span class="text-micro text-textMuted">API token</span>
        <input
          type="password"
          autocomplete="off"
          class="gp-field"
          placeholder={status?.saved ? "Enter new token to rotate…" : "ATATT3…"}
          bind:value={tokenInput}
          aria-label="Jira API token"
          data-testid="integration-token-jira"
        />
      </label>
    </div>
    <div class="flex flex-wrap items-center gap-4 pt-0.5">
      <Checkbox
        label="Enable Jira task source"
        ariaLabel="Enable Jira task source"
        checked={jiraEnabled}
        onchange={(next) => (jiraEnabled = next)}
      />
      <Checkbox
        label="Consent to local Jira issue sync"
        ariaLabel="Consent to local Jira issue sync"
        checked={jiraConsent}
        onchange={(next) => (jiraConsent = next)}
      />
    </div>
  {:else if provider === "trello"}
    <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
      <label class="flex flex-col gap-1">
        <span class="text-micro text-textMuted">API base URL (HTTPS)</span>
        <input
          type="url"
          class="gp-field"
          placeholder="https://api.trello.com"
          bind:value={trelloApiBaseUrl}
          aria-label="Trello API base URL"
        />
      </label>
      <label class="flex flex-col gap-1">
        <span class="text-micro text-textMuted">Board ID</span>
        <input
          type="text"
          class="gp-field"
          placeholder="board_id"
          bind:value={trelloBoardId}
          aria-label="Trello board ID"
        />
      </label>
      <label class="flex flex-col gap-1">
        <span class="text-micro text-textMuted">Token</span>
        <input
          type="password"
          autocomplete="off"
          class="gp-field"
          placeholder={status?.saved ? "Enter new token to rotate…" : "Trello token"}
          bind:value={tokenInput}
          aria-label="Trello token"
          data-testid="integration-token-trello"
        />
      </label>
    </div>
    <div class="flex flex-wrap items-center gap-4 pt-0.5">
      <Checkbox
        label="Enable Trello task source"
        ariaLabel="Enable Trello task source"
        checked={trelloEnabled}
        onchange={(next) => (trelloEnabled = next)}
      />
      <Checkbox
        label="Consent to local Trello board config"
        ariaLabel="Consent to local Trello board config"
        checked={trelloConsent}
        onchange={(next) => (trelloConsent = next)}
      />
    </div>
  {/if}

  {#if error}
    <div class="gp-notice text-micro" data-tone="danger" role="alert">
      <ShieldAlert size={13} class="shrink-0 mt-0.5" />
      <span>{error}</span>
    </div>
  {/if}
  {#if notice}
    <div class="gp-notice text-micro" data-tone="ok" role="status">
      <Check size={13} class="shrink-0 mt-0.5" />
      <span>{notice}</span>
    </div>
  {/if}

  <div class="flex items-center justify-end gap-2 pt-1">
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      disabled={busy || testing}
      onclick={() => void handleTest()}
      data-testid="integration-test-{provider}"
    >
      {#if testing}<LoaderCircle size={11} class="animate-spin" />{/if}
      <span>Test</span>
    </button>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      disabled={busy || testing || status?.source !== "keychain"}
      onclick={() => void handleRemove()}
      data-testid="integration-remove-{provider}"
    >
      <Trash2 size={11} />
      <span>Remove</span>
    </button>
    <button
      type="submit"
      class="gp-btn"
      data-variant="primary"
      data-size="sm"
      disabled={busy || testing}
      data-testid="integration-save-{provider}"
    >
      {#if busy}<LoaderCircle size={11} class="animate-spin" />{/if}
      <span>Save</span>
    </button>
  </div>
</form>
