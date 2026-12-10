<script lang="ts">
  import { formatClockMinutes, parseClockMinutes } from "../format";
  /**
   * Notifications for agent sessions running in a terminal tab.
   *
   * Separate from `NativeNotificationSettings`, which governs the workbench's
   * *activity* inbox: that queue is durable, task-shaped and lives in the
   * profile database, while a terminal session is ephemeral and exists whether
   * or not a task ever did. They share the OS permission and nothing else.
   *
   * The counters are shown next to the switches on purpose. "Enabled, nothing
   * delivered" and "enabled, nine suppressed because you were watching" are
   * indistinguishable from the outside and mean opposite things, and the second
   * is the system working. A panel that showed only the switches would leave a
   * user with no way to tell a silent feature from a broken one.
   */
  import { onMount } from "svelte";
  import { get } from "svelte/store";
  import { isTauri } from "../platform";
  import { hostPlatform } from "../stores/platformStore";
  import { desktopNotificationsSupported, notificationUnavailableReason } from "../ui/platformCopy";
  import {
    explainError,
    nativeNotificationStatus,
    type NativeNotificationStatus,
  } from "../workbench/client";
  import {
    hookReplyMisses,
    loadSessionAlerts,
    refreshSessionAlerts,
    saveSessionAlerts,
    sessionAlerts,
    sessionAlertsLoadError,
    type SessionAlertSettings,
  } from "../stores/sessionAlertsStore";
  import { loadOnce } from "../settings/loadOnce";
  import { currentRepoPath } from "../stores/repoStore";
  import { notificationRoutingStore } from "../notifications/routing";
  import Checkbox from "./Checkbox.svelte";

  let { active = true }: { active?: boolean } = $props();

  let draft = $state<SessionAlertSettings | null>(null);
  let native = $state<NativeNotificationStatus | null>(null);
  let busy = $state(false);
  let error = $state("");
  let quiet = $state(false);
  let start = $state("22:00");
  let end = $state("07:00");
  let disposed = false;
  let loaded = false;

  const view = $derived($sessionAlerts);
  const supported = $derived(desktopNotificationsSupported(isTauri(), $hostPlatform.os, native));
  const unavailable = $derived(
    supported
      ? null
      : notificationUnavailableReason(
          $hostPlatform.os,
          native?.available ?? false,
          native?.error ?? null,
        ),
  );

  /**
   * Everything the notifier chose not to show, by reason.
   *
   * Derived rather than written out so a counter added to the backend cannot
   * be forgotten here — the total below is the sum of this list, and the two
   * cannot disagree.
   */
  const suppressed = $derived([
    { label: "you were watching the session", count: view.status.suppressed_attended },
    { label: "notifications are off", count: view.status.suppressed_disabled },
    { label: "it was a plain shell", count: view.status.suppressed_not_agent },
    { label: "quiet hours", count: view.status.suppressed_quiet },
    { label: "the rate limit", count: view.status.rate_limited },
    { label: "another notice replaced it", count: view.status.coalesced },
    { label: "it was answered before it was due", count: view.status.resolved },
  ]);
  const suppressedTotal = $derived(suppressed.reduce((sum, row) => sum + row.count, 0));
  /**
   * Signals that never reached a decision at all. Distinct from the list above:
   * a suppressed notice was judged, a dropped one was lost, and reporting them
   * as one number would hide a fault behind a policy.
   */
  const lost = $derived(
    view.status.dropped_queue + view.status.dropped_scan + view.status.displaced,
  );

  /** The hook's own count of replies it stopped waiting for; see `hookReplyMisses`. */
  const misses = $derived(hookReplyMisses(view.status));

  async function load() {
    if (busy) return;
    busy = true;
    error = "";
    try {
      const fresh = await (loaded ? refreshSessionAlerts() : loadSessionAlerts());
      if (disposed) return;
      // An attempt either way, so the effect below never starts another by
      // itself; Retry is the way to ask again.
      loaded = true;
      // The store answers the defaults when it cannot read, and a form of
      // defaults would pass for the user's real settings. Show the reason.
      if (get(sessionAlertsLoadError) !== null) return;
      draft = { ...fresh.settings };
      quiet = fresh.settings.quiet_start !== null;
      if (fresh.settings.quiet_start !== null && fresh.settings.quiet_end !== null) {
        start = formatClockMinutes(fresh.settings.quiet_start);
        end = formatClockMinutes(fresh.settings.quiet_end);
      }
      if (isTauri()) {
        const status = await nativeNotificationStatus();
        if (!disposed) native = status;
      }
    } catch (cause) {
      if (!disposed) error = explainError(cause);
    } finally {
      if (!disposed) busy = false;
    }
  }

  async function save() {
    if (busy || !draft) return;
    busy = true;
    error = "";
    try {
      const next: SessionAlertSettings = {
        ...draft,
        quiet_start: quiet ? parseClockMinutes(start) : null,
        quiet_end: quiet ? parseClockMinutes(end) : null,
      };
      if (quiet && next.quiet_start === next.quiet_end) {
        throw new Error("Quiet-hour start and end must differ.");
      }
      if (
        next.enabled &&
        isTauri() &&
        !["authorized", "provisional"].includes(native?.authorization ?? "")
      ) {
        // The OS permission is shared with activity notifications, so asking
        // here grants both. Asked only when turning the feature on: a prompt
        // for a permission the user has not opted into is a prompt they cannot
        // answer meaningfully.
        const status = await nativeNotificationStatus(true);
        if (disposed) return;
        native = status;
      }
      const saved = await saveSessionAlerts(next);
      if (disposed) return;
      draft = { ...saved.settings };
    } catch (cause) {
      if (!disposed) error = explainError(cause);
    } finally {
      if (!disposed) busy = false;
    }
  }

  onMount(() => () => {
    disposed = true;
  });

  const loader = loadOnce(load);
  $effect(() => {
    if (active) loader.request();
  });
</script>

<div class="space-y-2 text-meta" data-testid="session-alerts">
  <h4 class="gp-label">Agent session notifications</h4>
  <p class="text-textMuted leading-snug">
    A native banner when an agent running in a terminal tab needs you or finishes. Suppressed while
    you are looking at that session.
  </p>
  {#if unavailable}<p class="text-textMuted" data-testid="session-alerts-unavailable">
      {unavailable}
    </p>{/if}
  {#if native && supported}
    <p class="text-textMuted">
      System permission: {native.authorization.replaceAll("_", " ")}{native.error
        ? ` · ${native.error}`
        : ""}
    </p>
  {/if}

  {#if draft}
    <fieldset class="grid gap-2 border-0 p-0" disabled={busy}>
      <Checkbox
        label="Notify me about agent sessions"
        checked={draft.enabled}
        onchange={(next) => {
          if (draft) draft.enabled = next;
        }}
      />
      <Checkbox
        label="Play a sound"
        checked={draft.sound}
        onchange={(next) => {
          if (draft) draft.sound = next;
        }}
      />
      <Checkbox
        label="Also notify for a plain shell's bell"
        checked={draft.shell_bell}
        onchange={(next) => {
          if (draft) draft.shell_bell = next;
        }}
      />
      <Checkbox
        label="Configure agent CLIs and plugins Waylode manages"
        checked={draft.configure_agents}
        onchange={(next) => {
          if (draft) draft.configure_agents = next;
        }}
      />
      <p class="text-textMuted pl-6 leading-snug">
        Adds each CLI's own documented notification flag to the sessions Waylode starts —
        <span class="font-mono">claude --settings</span> and
        <span class="font-mono">codex -c tui.notifications</span>
        — and keeps the Antigravity plugin synced at
        <span class="font-mono">~/.gemini/config/plugins/waylode</span>. Session flags apply to that
        session only without modifying your config files; disabling this leaves notifications silent
        and skips Antigravity plugin sync.
      </p>
      <Checkbox
        label="Accept reports from agent hooks"
        checked={draft.hook_bridge}
        disabled={!view.bridge_supported}
        onchange={(next) => {
          if (draft) draft.hook_bridge = next;
        }}
      />
      <p class="text-textMuted pl-6 leading-snug">
        {#if view.bridge_supported}
          Opens a private socket in Waylode's own folder, readable only by you, while the app is
          running. The Waylode plugin's hooks use it to say <em>why</em> an agent stopped —
          permission, idle, finished — instead of only that it did. A report can raise a banner and
          nothing else.
          {#if view.status.bridge_path}<br /><span class="font-mono text-micro">
              {view.status.bridge_path}
            </span>{/if}
        {:else}
          Needs a Unix socket, which this platform does not offer.
        {/if}
      </p>
      <Checkbox
        label="Quiet hours in this computer's local time"
        checked={quiet}
        onchange={(next) => (quiet = next)}
      />
      {#if quiet}
        <div class="flex gap-3 pl-6">
          <label class="flex items-center gap-1">
            From <input class="gp-field" type="time" bind:value={start} />
          </label>
          <label class="flex items-center gap-1">
            Until <input class="gp-field" type="time" bind:value={end} />
          </label>
        </div>
      {/if}
    </fieldset>

    <div class="text-textMuted leading-snug" data-testid="session-alerts-counts">
      {#if !view.status.running}
        <p role="alert">The notification worker is not running, so nothing can be delivered.</p>
      {:else}
        <p>
          {view.status.delivered} delivered · {suppressedTotal} suppressed{lost > 0
            ? ` · ${lost} lost`
            : ""}{view.status.failed > 0 ? ` · ${view.status.failed} refused by the system` : ""}
        </p>
        {#if suppressedTotal > 0}
          <ul class="mt-1 space-y-0.5">
            {#each suppressed.filter((row) => row.count > 0) as row (row.label)}
              <li>{row.count} because {row.label}</li>
            {/each}
          </ul>
        {/if}
        {#if lost > 0}
          <p role="alert">
            {view.status.dropped_queue} couldn't be queued, {view.status.dropped_scan} were read but not
            carried, and {view.status.displaced} were pushed out by other sessions. These were never judged;
            they are a fault, not a preference.
          </p>
        {/if}
        {#if view.status.bridge_rejected > 0}
          <p>{view.status.bridge_rejected} hook reports were refused as malformed or not yours.</p>
        {/if}
        {#if view.status.deferred > 0}
          <p>
            {view.status.deferred} notifications were delayed by the rate limit and sent when it allowed.
          </p>
        {/if}
      {/if}
      {#if view.bridge_supported}
        {#if misses.line}<p data-testid="session-alerts-hook-misses">{misses.line}</p>{/if}
        {#if misses.error}<!-- prettier-ignore -->
          <p role="alert" data-testid="session-alerts-hook-record-error">{misses.error}</p>{/if}
      {/if}
      {#if view.status.last_error}<p role="alert">{view.status.last_error}</p>{/if}
    </div>

    <div class="flex gap-2">
      <button type="button" class="gp-btn text-meta px-2 py-0.5" onclick={save} disabled={busy}>
        Save
      </button>
      <button type="button" class="gp-btn text-meta px-2 py-0.5" onclick={load} disabled={busy}>
        Refresh
      </button>
    </div>
  {/if}
  {#if error}
    <p role="alert" class="text-danger">{error}</p>
  {:else if !draft && $sessionAlertsLoadError}
    <p role="alert" class="text-danger" data-testid="session-alerts-load-error">
      The notification settings couldn't be read: {$sessionAlertsLoadError}
    </p>
  {/if}
  {#if !draft && (error || $sessionAlertsLoadError)}
    <button type="button" class="gp-btn text-meta px-2 py-0.5" onclick={load} disabled={busy}>
      Try again
    </button>
  {/if}

  <div class="pt-3 mt-2 space-y-2" data-testid="session-alerts-routing">
    <div class="flex items-center justify-between gap-2">
      <h5 class="gp-label">Focus / DND &amp; severity routing</h5>
      <button
        type="button"
        class="gp-btn text-micro px-2 py-0.5 {$notificationRoutingStore.focusDnd
          ? 'border-accent bg-accent/15 text-accent'
          : ''}"
        aria-pressed={$notificationRoutingStore.focusDnd}
        data-testid="session-alerts-dnd-toggle"
        onclick={() => notificationRoutingStore.toggleFocusDnd()}
      >
        {$notificationRoutingStore.focusDnd ? "Focus / DND on" : "Focus / DND off"}
      </button>
    </div>
    <p class="text-textMuted leading-snug">
      Routes Mavi alerts by severity (<strong>Blocking Permission/Conflict</strong>,
      <strong>Error</strong>, <strong>Turn Complete</strong>) and honors quiet hours and muted
      scopes.
    </p>
    <Checkbox
      label="Allow Blocking Permission/Conflict alerts during Focus / DND and quiet hours"
      checked={$notificationRoutingStore.allowBlockingInFocus}
      onchange={(next) => notificationRoutingStore.setAllowBlockingInFocus(next)}
    />
    {#if $currentRepoPath}
      {@const repoMuted = $notificationRoutingStore.mutedRepos.includes(
        $currentRepoPath.replace(/\/+$/, ""),
      )}
      <div class="flex items-center justify-between gap-2">
        <span class="font-mono text-micro text-textMuted truncate">{$currentRepoPath}</span>
        <button
          type="button"
          class="gp-btn text-micro px-2 py-0.5 shrink-0"
          data-testid="session-alerts-mute-repo"
          onclick={() =>
            $currentRepoPath && notificationRoutingStore.toggleMuteRepo($currentRepoPath)}
        >
          {repoMuted ? "Unmute repository" : "Mute repository"}
        </button>
      </div>
    {/if}
    {#if $notificationRoutingStore.mutedRepos.length > 0 || $notificationRoutingStore.mutedLanes.length > 0}
      <div class="flex items-center justify-between gap-2 text-micro text-textMuted">
        <span>
          {$notificationRoutingStore.mutedRepos.length} muted repositories, {$notificationRoutingStore
            .mutedLanes.length} muted worktrees
        </span>
        <button
          type="button"
          class="gp-btn text-micro px-2 py-0.5"
          onclick={() => notificationRoutingStore.clearMutes()}
        >
          Clear mutes
        </button>
      </div>
    {/if}
  </div>
</div>
