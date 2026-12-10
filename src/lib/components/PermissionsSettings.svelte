<script lang="ts">
  import { onMount, untrack } from "svelte";
  import {
    AlertTriangle,
    Bell,
    ExternalLink,
    FolderLock,
    Lock,
    RefreshCw,
    ShieldCheck,
    ShieldOff,
  } from "@lucide/svelte";
  import { isTauri } from "../platform";
  import { hostPlatform } from "../stores/platformStore";
  import { askConfirm } from "../stores/modalStore";
  import { formatError } from "../ui/formatError";
  import { nativeNotificationStatus } from "../workbench/client";
  import {
    DEFAULT_NEVER_REQUESTED_PERMISSIONS,
    listTrustedRepositories,
    openSystemSettingsPane,
    permissionBadge,
    readSystemPermissions,
    revokeTrustedRepository,
    signingGuidance,
    type BadgeTone,
    type SystemPermissionEntry,
    type SystemPermissionsSnapshot,
    type SystemSettingsPane,
    type TrustedRepositoryEntry,
  } from "../desktop/permissions";
  import {
    nonMacAppInstallationCopy,
    nonMacPermissionsSummary,
    osDisplayName,
    repoTrustBoundaryCopy,
    repositoryAccessGuidance,
    systemSettingsName,
    translocationWarningCopy,
  } from "../ui/platformCopy";

  let {
    active = false,
    shown = () => true,
    filtering = false,
  }: {
    active?: boolean;
    shown?: (id: string) => boolean;
    filtering?: boolean;
  } = $props();

  let snapshot = $state<SystemPermissionsSnapshot | null>(null);
  let trustedRepos = $state<TrustedRepositoryEntry[]>([]);
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let paneError = $state<string | null>(null);
  let trustError = $state<string | null>(null);
  let requestingNotifications = $state(false);
  let revokingPath = $state<string | null>(null);
  let disposed = false;

  const badgeClass = (tone: BadgeTone): string => {
    switch (tone) {
      case "ok":
        return "border-ok/35 bg-ok/15 text-ok";
      case "warn":
        return "border-warn/35 bg-warn/15 text-warn";
      case "danger":
        return "border-danger/35 bg-danger/15 text-danger";
      case "info":
        return "border-info/35 bg-info/15 text-info";
      default:
        return "border-edge bg-surfaceHover text-textMuted";
    }
  };

  const bundle = $derived(snapshot?.bundle ?? null);
  const signing = $derived(bundle ? signingGuidance(bundle) : null);
  const permissions = $derived<SystemPermissionEntry[]>(snapshot?.permissions ?? []);
  const neverRequested = $derived(
    snapshot?.never_requested.length
      ? snapshot.never_requested
      : DEFAULT_NEVER_REQUESTED_PERMISSIONS,
  );
  const hasMacosBundleTrust = $derived($hostPlatform.macos_bundle_trust);
  const nonMacHost = $derived(!hasMacosBundleTrust);

  async function refreshPermissions(): Promise<void> {
    try {
      const next = await readSystemPermissions();
      if (disposed) return;
      snapshot = next;
      loadError = null;
    } catch (error) {
      if (disposed) return;
      loadError = formatError(error);
    }
  }

  async function refreshTrustedRepositories(): Promise<void> {
    try {
      const next = await listTrustedRepositories();
      if (disposed) return;
      trustedRepos = next;
      trustError = null;
    } catch (error) {
      if (disposed) return;
      trustError = formatError(error);
    }
  }

  async function refreshAll(): Promise<void> {
    if (loading) return;
    loading = true;
    try {
      await Promise.all([refreshPermissions(), refreshTrustedRepositories()]);
    } finally {
      if (!disposed) loading = false;
    }
  }

  async function openPane(pane: SystemSettingsPane): Promise<void> {
    paneError = null;
    try {
      await openSystemSettingsPane(pane);
    } catch (error) {
      if (!disposed) paneError = formatError(error);
    }
  }

  async function allowNotifications(): Promise<void> {
    if (requestingNotifications) return;
    requestingNotifications = true;
    paneError = null;
    try {
      await nativeNotificationStatus(true);
      await refreshPermissions();
    } catch (error) {
      if (!disposed) paneError = formatError(error);
    } finally {
      if (!disposed) requestingNotifications = false;
    }
  }

  async function revokeTrust(entry: TrustedRepositoryEntry): Promise<void> {
    if (revokingPath) return;
    const confirmed = await askConfirm({
      title: "Revoke repository trust?",
      message: `Waylode will stop reading and running anything in ${entry.path} (${entry.scope === "repository" ? "repository and all worktrees" : "this checkout only"}) and ask first, even if a trusted folder holds it or its Git setup runs no code, until you trust it again.`,
      confirmLabel: "Revoke",
      destructive: true,
    });
    if (!confirmed || disposed) return;
    revokingPath = entry.path;
    trustError = null;
    try {
      await revokeTrustedRepository(entry.path);
      await refreshTrustedRepositories();
    } catch (error) {
      if (!disposed) trustError = formatError(error);
    } finally {
      if (!disposed) revokingPath = null;
    }
  }

  onMount(() => () => {
    disposed = true;
  });

  $effect(() => {
    if (!active) return;
    untrack(() => {
      void refreshAll();
    });
    const onFocus = () => {
      void refreshAll();
    };
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  });
</script>

<div class="flex flex-col gap-4">
  <!-- Card 1: App install & signing identity -->
  <div
    class="gp-card p-4 flex flex-col gap-3"
    data-setting="permissions-environment"
    hidden={!shown("permissions-environment")}
  >
    <div class="flex items-start justify-between gap-3">
      <div class="min-w-0">
        <h3 class="gp-label">
          {hasMacosBundleTrust ? "App install & signing identity" : "App installation"}
        </h3>
        {#if !filtering && hasMacosBundleTrust}
          <p class="text-textMuted text-micro mt-1">
            Where Waylode is running from and whether operating system privacy grants persist across launches.
          </p>
        {/if}
      </div>
      <button
        type="button"
        class="gp-btn inline-flex items-center gap-1.5 shrink-0"
        data-size="sm"
        disabled={loading}
        onclick={() => void refreshAll()}
      >
        <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
        {loading ? "Checking…" : "Re-check"}
      </button>
    </div>

    {#if hasMacosBundleTrust}
      {#if bundle && signing}
        {#if bundle.translocated}
          <div
            class="gp-notice px-3 py-2.5 text-micro"
            data-tone="warn"
            data-testid="permissions-translocated-notice"
            role="status"
          >
            <AlertTriangle size={14} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />
            <div class="min-w-0 flex-1 leading-relaxed">
              <div class="font-medium text-textPrimary">App Translocation is active</div>
              <p class="text-textMuted mt-0.5">{translocationWarningCopy()}</p>
            </div>
          </div>
        {/if}

        <div class="rounded-xl border border-edge bg-surfaceHover/35 p-3 flex flex-col gap-2">
          <div class="flex flex-wrap items-center gap-2">
            <span
              class="gp-pill {badgeClass(signing.tone)}"
              data-testid="permissions-signing-badge"
            >
              <ShieldCheck size={10} />
              {signing.label}
            </span>
            <span
              class="gp-pill {badgeClass(bundle.in_applications ? 'ok' : bundle.is_bundled ? 'warn' : 'muted')}"
              data-testid="permissions-applications-badge"
            >
              {bundle.in_applications
                ? "In /Applications"
                : bundle.is_bundled
                  ? "Outside /Applications"
                  : "Unbundled"}
            </span>
            {#if bundle.bundle_id}
              <span class="font-mono text-micro text-textMuted">{bundle.bundle_id}</span>
            {/if}
          </div>
          <p class="text-meta text-textPrimary">{signing.summary}</p>
          <p class="text-micro text-textMuted">{signing.persistenceNote}</p>
          <p class="text-micro text-textMuted">{signing.locationNote}</p>
          {#if bundle.signing_detail && (bundle.signing_kind === "unknown" || bundle.signing_detail.includes("Could not") || bundle.signing_detail.includes("not valid UTF-8"))}
            <p class="text-micro text-textMuted">{bundle.signing_detail}</p>
          {/if}
          <div class="font-mono text-micro text-textMuted break-all">
            {bundle.executable_path}
          </div>
        </div>
      {:else if loadError}
        <p class="text-micro text-danger" role="alert">{loadError}</p>
      {:else}
        <p class="text-micro text-textMuted" data-testid="permissions-environment-pending">
          Checking app bundle and signing identity…
        </p>
      {/if}
    {:else if bundle}
      <div
        class="rounded-xl border border-edge bg-surfaceHover/35 p-3 flex flex-col gap-2"
        data-testid="permissions-nonmac-executable"
      >
        <div class="text-micro font-medium text-textMuted">
          {osDisplayName($hostPlatform.os)} desktop
        </div>
        <p class="text-meta text-textPrimary leading-relaxed">
          {nonMacAppInstallationCopy($hostPlatform.os)}
        </p>
        <code class="block font-mono text-micro text-textPrimary bg-surface border border-edge rounded-lg px-3 py-2 break-all select-all">
          {bundle.executable_path}
        </code>
      </div>
    {:else if loadError}
      <p class="text-micro text-danger" role="alert">{loadError}</p>
    {:else}
      <p class="text-micro text-textMuted" data-testid="permissions-environment-pending">
        Checking executable location…
      </p>
    {/if}
  </div>

  <!-- Card 2: Operating system permissions -->
  <div
    class="gp-card p-4 flex flex-col gap-3"
    data-setting="permissions-macos"
    hidden={!shown("permissions-macos")}
  >
    <div>
      <h3 class="gp-label">Operating system permissions</h3>
      {#if !filtering}
        <p class="text-textMuted text-micro mt-1">
          {#if nonMacHost}
            Review folder access and notification availability on {osDisplayName($hostPlatform.os)}.
          {:else}
            Waylode never triggers unsolicited system prompts. Review current access and open {systemSettingsName($hostPlatform.os)} directly when needed.
          {/if}
        </p>
      {/if}
    </div>

    {#if loadError}
      <p class="text-micro text-danger" role="alert">{loadError}</p>
    {/if}

    {#if paneError}
      <p class="text-micro text-danger" role="alert" data-testid="permissions-pane-error">
        {paneError}
      </p>
    {/if}

    {#if nonMacHost}
      <div class="rounded-xl border border-edge bg-surfaceHover/35 p-3 flex flex-col gap-1.5">
        <p class="text-meta text-textPrimary">{nonMacPermissionsSummary($hostPlatform.os)}</p>
        <p class="text-micro text-textMuted leading-relaxed">
          {repositoryAccessGuidance($hostPlatform.os)}
        </p>
      </div>
    {:else if permissions.length > 0}
      <div class="flex flex-col gap-2" data-testid="permissions-os-list">
        {#each permissions as entry (entry.id)}
          {@const badge = permissionBadge(entry.status, entry.required)}
          <div
            class="rounded-xl border border-edge bg-surfaceHover/35 p-3 flex flex-col gap-2"
            data-permission-id={entry.id}
          >
            <div class="flex flex-wrap items-start justify-between gap-2">
              <div class="min-w-0 flex-1">
                <div class="flex flex-wrap items-center gap-2">
                  <span class="text-meta font-medium text-textPrimary">{entry.title}</span>
                  <span class="gp-pill">{entry.required ? "Required" : "Optional"}</span>
                  <span class="gp-pill {badgeClass(badge.tone)}">{badge.label}</span>
                </div>
                <p class="text-micro text-textPrimary mt-1 leading-relaxed">{entry.why_needed}</p>
                <p class="text-micro text-textMuted mt-0.5 leading-relaxed">{entry.summary}</p>
                {#if entry.detail}
                  <p class="text-micro text-textMuted mt-0.5">{entry.detail}</p>
                {/if}
                {#if entry.requires_relaunch}
                  <p class="text-micro text-warn mt-1">
                    Quit and reopen Waylode for changes to take effect.
                  </p>
                {/if}
                {#if entry.settings_path}
                  <div class="text-micro text-textMuted mt-1">{entry.settings_path}</div>
                {/if}
              </div>

              <div class="flex flex-wrap items-center gap-1.5 shrink-0">
                {#if entry.id === "notifications" && entry.can_request_in_app}
                  <button
                    type="button"
                    class="gp-btn inline-flex items-center gap-1.5"
                    data-size="sm"
                    disabled={requestingNotifications}
                    onclick={() => void allowNotifications()}
                  >
                    <Bell size={11} />
                    {requestingNotifications ? "Requesting…" : "Allow Notifications"}
                  </button>
                {/if}
                {#if entry.settings_pane}
                  <button
                    type="button"
                    class="gp-btn inline-flex items-center gap-1.5"
                    data-size="sm"
                    onclick={() => entry.settings_pane && void openPane(entry.settings_pane)}
                  >
                    <ExternalLink size={11} />
                    Open {systemSettingsName($hostPlatform.os)}
                  </button>
                {/if}
              </div>
            </div>
          </div>
        {/each}
      </div>
    {:else}
      <p class="text-micro text-textMuted" data-testid="permissions-os-pending">
        Reading operating system permissions…
      </p>
    {/if}
  </div>

  <!-- Card 3: Trusted repositories -->
  <div
    class="gp-card p-4 flex flex-col gap-3"
    data-setting="permissions-repo-trust"
    hidden={!shown("permissions-repo-trust")}
  >
    <div>
      <h3 class="gp-label flex items-center gap-1.5">
        <FolderLock size={12} class="text-textMuted" />
        <span>Trusted repositories</span>
      </h3>
      <p class="text-textMuted text-micro mt-1 leading-relaxed">
        {repoTrustBoundaryCopy($hostPlatform.os)}
      </p>
    </div>

    {#if trustError}
      <p class="text-micro text-danger" role="alert" data-testid="permissions-trust-error">
        {trustError}
      </p>
    {/if}

    {#if trustedRepos.length === 0}
      <p class="text-micro text-textMuted" data-testid="permissions-trusted-empty">
        No individual repository approvals are recorded. Repositories inside a trusted folder (Settings, Agents, Trusted folders) are trusted without one. A repository whose Git setup runs no code opens for Git and read-only tools without asking; scripts, installs, agents and terminals in it still need your approval.
      </p>
    {:else}
      <div class="flex flex-col gap-2" data-testid="permissions-trusted-list">
        {#each trustedRepos as entry (entry.path)}
          <div class="rounded-xl border border-edge bg-surfaceHover/35 p-3 flex items-start justify-between gap-3">
            <div class="min-w-0 flex-1">
              <div class="font-mono text-meta text-textPrimary break-all">{entry.path}</div>
              <div class="flex flex-wrap items-center gap-1.5 mt-1.5">
                <span class="gp-pill">
                  {entry.scope === "repository" ? "Repository + worktrees" : "Checkout only"}
                </span>
                {#if entry.protected_folder}
                  <span class="gp-pill border-info/35 bg-info/15 text-info">
                    {entry.protected_folder}
                  </span>
                {/if}
                {#if entry.exists === false}
                  <span class="gp-pill border-warn/35 bg-warn/15 text-warn">
                    Folder missing
                  </span>
                {/if}
              </div>
            </div>
            <button
              type="button"
              class="gp-btn shrink-0"
              data-size="sm"
              data-tone="danger"
              disabled={revokingPath === entry.path}
              onclick={() => void revokeTrust(entry)}
            >
              {revokingPath === entry.path ? "Revoking…" : "Revoke"}
            </button>
          </div>
        {/each}
      </div>
    {/if}
  </div>

  <!-- Card 4: Privacy Nutrition Label -->
  <div
    class="gp-card p-4 flex flex-col gap-3"
    data-setting="permissions-privacy-label"
    hidden={!shown("permissions-privacy-label")}
  >
    <div>
      <h3 class="gp-label flex items-center gap-1.5">
        <Lock size={12} class="text-textMuted" />
        <span>What Waylode never requests</span>
      </h3>
      {#if !filtering}
        <p class="text-textMuted text-micro mt-1">
          Hardware sensors, personal user data, and remote tracking that Waylode neither asks for nor collects.
        </p>
      {/if}
    </div>

    <div
      class="grid grid-cols-1 sm:grid-cols-2 gap-2.5"
      data-testid="permissions-never-requested-grid"
    >
      {#each neverRequested as item (item.id)}
        <div class="rounded-xl border border-edge bg-surfaceHover/35 p-2.5 flex items-start gap-2">
          <ShieldOff size={13} class="shrink-0 mt-0.5 text-textMuted" />
          <div class="min-w-0">
            <div class="text-meta font-medium text-textPrimary">{item.label}</div>
            <div class="text-micro text-textMuted mt-0.5 leading-relaxed">{item.reason}</div>
          </div>
        </div>
      {/each}
    </div>

    <p class="text-micro text-textMuted leading-relaxed">
      Local-first guarantee: Waylode reads only the repositories and configuration files you choose to open. Repository state, code maps, and task boards stay on your computer; network calls occur only when you fetch or push Git remotes, query GitHub, install optional tools, check releases, or configure a remote AI provider.
    </p>
  </div>
</div>
