<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * One service's token: whether one is saved, a field to save one, and a way to
   * remove it. The saved token is never read back into the page.
   */
  import { untrack } from "svelte";
  import {
    deleteIntegrationToken,
    integrationTokenStatus,
    saveIntegrationToken,
    type IntegrationProvider,
    type IntegrationTokenStatus,
  } from "../../forge/client";
  import { loadOnce } from "../../settings/loadOnce";
  import { formatError } from "../../ui/formatError";

  let { provider, active = false }: { provider: IntegrationProvider; active?: boolean } = $props();

  interface Service {
    title: string;
    hint: string;
    tokenLabel: string;
    /** The address the token belongs to, for a service with more than one. */
    site?: { label: string; placeholder: string; initial: string };
  }

  const SERVICES: Record<IntegrationProvider, Service> = {
    gitlab: {
      title: "GitLab",
      hint: "A personal access token, kept for one GitLab host.",
      tokenLabel: "GitLab access token",
      site: { label: "GitLab host", placeholder: "gitlab.com", initial: "gitlab.com" },
    },
    bitbucket: {
      title: "Bitbucket",
      hint: "An access token, or username:app_password.",
      tokenLabel: "Bitbucket token",
    },
    linear: {
      title: "Linear",
      hint: "An API key, used to import Linear issues.",
      tokenLabel: "Linear API key",
    },
    jira: {
      title: "Jira",
      hint: "An API token, used to import Jira issues, kept for one site.",
      tokenLabel: "Jira API token",
      site: { label: "Jira site URL", placeholder: "https://your-site.atlassian.net", initial: "" },
    },
  };

  const service = $derived(SERVICES[provider]);
  let typedSite = $state<string | null>(null);
  const site = $derived(service.site ? (typedSite ?? service.site.initial).trim() : null);
  let token = $state("");
  let status = $state<IntegrationTokenStatus | null>(null);
  let busy = $state(false);
  /** A save or removal is running: the site and token it was given stay put, so its answer has a place to go. */
  let writing = $state(false);
  let error = $state<string | null>(null);

  let latest = 0;

  /** Runs `request` and shows its answer, unless a later request (another site) replaced it. */
  async function run(request: () => Promise<IntegrationTokenStatus>): Promise<boolean> {
    const mine = ++latest;
    busy = true;
    error = null;
    try {
      const answer = await request();
      if (mine === latest) status = answer;
      return true;
    } catch (cause) {
      if (mine === latest) error = formatError(cause);
      return false;
    } finally {
      if (mine === latest) busy = false;
    }
  }

  async function refresh() {
    status = null;
    // Nothing to look up until the site is named.
    if (site === "") return;
    await run(() => integrationTokenStatus(provider, site));
  }

  async function write(request: () => Promise<IntegrationTokenStatus>): Promise<boolean> {
    writing = true;
    try {
      return await run(request);
    } finally {
      writing = false;
    }
  }

  /** What is known is about the site named before, and so is any answer still on its way. */
  function siteEdited(value: string) {
    typedSite = value;
    latest += 1;
    busy = false;
    status = null;
    error = null;
  }

  const loader = loadOnce(refresh);
  $effect(() => {
    if (active) untrack(() => loader.request());
  });

  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (!canSave) return;
    if (await write(() => saveIntegrationToken(provider, site, token.trim()))) token = "";
  }

  const canSave = $derived(
    !busy && token.trim() !== "" && site !== "" && status !== null && status.store_error === null,
  );
  const badge = $derived(
    status?.source === "store"
      ? { text: "Saved", tone: "ok" }
      : status?.source === "env"
        ? { text: "From the environment", tone: "accent" }
        : { text: status ? "Not saved" : "Unknown", tone: "neutral" },
  );
</script>

<form class="gp-card p-4 flex flex-col gap-2" onsubmit={save} data-testid="integration-{provider}">
  <div class="flex items-center justify-between gap-2">
    <h3 class="gp-label">{service.title}</h3>
    <span class="gp-chip" data-tone={badge.tone} data-testid="integration-status-{provider}">{badge.text}</span>
  </div>
  <p class="text-micro text-textMuted">{service.hint}</p>
  <div class="flex flex-wrap items-center gap-2">
    {#if service.site}
      <input
        type="text"
        class="gp-field flex-1 min-w-40"
        placeholder={service.site.placeholder}
        aria-label={service.site.label}
        value={typedSite ?? service.site.initial}
        disabled={writing}
        oninput={(event) => siteEdited(event.currentTarget.value)}
        onchange={() => void refresh()}
        onblur={() => {
          // Typing a site back to what it was ends without a change event.
          if (status === null && !busy && error === null) void refresh();
        }}
      />
    {/if}
    <input
      type="password"
      autocomplete="off"
      class="gp-field flex-1 min-w-40"
      placeholder={status?.source === "store" ? "Enter a new token to replace it" : service.tokenLabel}
      aria-label={service.tokenLabel}
      bind:value={token}
      disabled={writing || status?.store_error != null}
      data-testid="integration-token-{provider}"
    />
    <button type="submit" class="gp-btn" data-variant="primary" data-size="sm" disabled={!canSave}>Save</button>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      disabled={busy || status?.source !== "store" || status.store_error !== null}
      onclick={() => void write(() => deleteIntegrationToken(provider, site))}
    >
      Remove
    </button>
  </div>
  {#if status?.store_error}
    <p class="text-micro text-textMuted" data-testid="integration-store-error-{provider}">{status.store_error}</p>
  {/if}
  {#if error}
    <p class="text-warn text-micro" role="alert">{error}</p>
    {#if status === null}
      <button type="button" class="gp-btn self-start" data-size="sm" disabled={busy} onclick={() => loader.retry()}>Try again</button>
    {/if}
  {/if}
</form>
