<script lang="ts">
  import { formatClockMinutes, parseClockMinutes } from "../format";
  import Checkbox from "./Checkbox.svelte";
  import { onMount } from "svelte";
  import { isTauri } from "../platform";
  import { hostPlatform } from "../stores/platformStore";
  import {
    desktopNotificationsSupported,
    notificationPermissionHint,
    notificationUnavailableReason,
    osDisplayName,
    systemSettingsName,
  } from "../ui/platformCopy";
  import {
    explainError,
    getNotificationSettings,
    nativeNotificationStatus,
    newID,
    notificationDraft,
    putNotificationSettings,
    type NativeNotificationStatus,
    type NotificationDraft,
    type NotificationSettings,
    type NotificationWrite,
    type Scope,
  } from "../workbench/client";
  let { scope, taskID }: { scope: Scope; taskID?: string } = $props();
  let saved = $state<NotificationSettings | null>(null),
    draft = $state<NotificationDraft | null>(null),
    native = $state<NativeNotificationStatus | null>(null);
  let pending = $state<NotificationWrite | null>(null),
    busy = $state(false),
    error = $state("");
  let quiet = $state(false),
    start = $state("22:00"),
    end = $state("07:00");
  let disposed = false,
    loaded = false;
  let expanded = $state(false);
  /**
   * Whether this host can deliver OS banners at all.
   *
   * `native.available` is the backend's runtime probe, not a guess from the OS
   * name — on macOS it is false when the notification centre failed to install,
   * which is a fault worth reporting rather than a platform limit. Outside Tauri
   * the browser preview keeps its controls so settings remain editable.
   *
   * Every control in this panel shapes native delivery only: the eligibility
   * query behind `enabled`, `sound`, quiet hours and the mute lists feeds the
   * native queue, and `local_minute()` (which quiet hours need) errors off
   * macOS. So where delivery is impossible the controls are not merely
   * decorative, they are inert — and showing them would promise an effect.
   */
  const supported = $derived(desktopNotificationsSupported(isTauri(), $hostPlatform.os, native));
  // Derived from `supported` rather than from the probe, so that withdrawing the
  // controls and explaining why are one decision and cannot disagree. Keying the
  // reason off `native` instead left the two cases that hide without a probe --
  // Windows and Linux -- hidden and silent.
  const unavailable = $derived(
    supported
      ? null
      : notificationUnavailableReason(
          $hostPlatform.os,
          native?.available ?? false,
          native?.error ?? null,
        ),
  );
  const muteField = $derived(
    taskID
      ? "muted_task_ids"
      : scope.kind === "workspace"
        ? "muted_workspace_ids"
        : "muted_repository_ids",
  );
  const muted = $derived(
    !!draft?.[muteField].includes(taskID ?? (scope.kind !== "global" ? scope.id : "")),
  );
  const muteCount = $derived(
    draft
      ? draft.muted_workspace_ids.length +
          draft.muted_repository_ids.length +
          draft.muted_task_ids.length
      : 0,
  );
  async function refresh() {
    if (busy || pending) return;
    busy = true;
    error = "";
    try {
      const settings = await getNotificationSettings();
      if (disposed) return;
      saved = settings;
      draft = notificationDraft(settings);
      quiet = settings.quiet_start !== null;
      if (settings.quiet_start !== null && settings.quiet_end !== null) {
        start = formatClockMinutes(settings.quiet_start);
        end = formatClockMinutes(settings.quiet_end);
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
  onMount(() => () => {
    disposed = true;
  });
  $effect(() => {
    if (expanded && !loaded) {
      loaded = true;
      void refresh();
    }
  });
  function toggleMute() {
    if (!draft || (!taskID && scope.kind === "global")) return;
    const id = taskID ?? (scope.kind !== "global" ? scope.id : "");
    const ids = draft[muteField];
    draft = { ...draft, [muteField]: muted ? ids.filter((value) => value !== id) : [...ids, id] };
  }
  async function save() {
    if (busy || !saved || !draft) return;
    busy = true;
    error = "";
    try {
      if (!pending) {
        const next = {
          ...draft,
          quiet_start: quiet ? parseClockMinutes(start) : null,
          quiet_end: quiet ? parseClockMinutes(end) : null,
        };
        if (quiet && next.quiet_start === next.quiet_end)
          throw new Error("Quiet-hour start and end must differ.");
        if (
          next.enabled &&
          isTauri() &&
          (!native || !["authorized", "provisional"].includes(native.authorization))
        ) {
          const status = await nativeNotificationStatus(true);
          if (disposed) return;
          native = status;
          if (!status.available || !["authorized", "provisional"].includes(status.authorization))
            throw new Error(status.error ?? notificationPermissionHint($hostPlatform.os));
        }
        pending = {
          ...next,
          id: "profile",
          expected_revision: saved.revision,
          request_id: newID(),
        };
      }
      const result = await putNotificationSettings(pending);
      if (disposed) return;
      saved = result;
      draft = notificationDraft(result);
      pending = null;
    } catch (cause) {
      if (!disposed) {
        error = explainError(cause);
        if (
          typeof cause === "object" &&
          cause !== null &&
          "code" in cause &&
          !["transport_error", "worker_error", "protocol_error", "timeout"].includes(
            String(cause.code),
          )
        )
          pending = null;
      }
    } finally {
      if (!disposed) busy = false;
    }
  }
</script>

<details class="native-settings" bind:open={expanded}>
  <summary>
    Desktop notifications{!supported
      ? " · Unavailable"
      : saved
        ? saved.enabled
          ? " · Enabled"
          : " · Off"
        : ""}
  </summary>
  {#if !isTauri()}<p>This preview can save settings. OS banners require the desktop app.</p>{/if}
  {#if unavailable}<p data-testid="notify-unavailable">{unavailable}</p>{/if}
  {#if native && supported}<p>
      {systemSettingsName($hostPlatform.os)} permission: {native.authorization.replaceAll(
        "_",
        " ",
      )}{native.error ? ` · ${native.error}` : ""}
    </p>{/if}
  {#if draft && supported}
    <fieldset disabled={busy || !!pending}>
      <Checkbox
        label="Enable desktop notifications"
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
        label="Notify while Waylode is hidden or minimized"
        checked={draft.background}
        onchange={(next) => {
          if (draft) draft.background = next;
        }}
      />
      <Checkbox
        label="Quiet hours in this computer’s local time"
        checked={quiet}
        onchange={(next) => (quiet = next)}
      />
      {#if quiet}<div class="times">
          <label>From <input class="gp-field" type="time" bind:value={start} /></label><label>
            Until <input class="gp-field" type="time" bind:value={end} />
          </label>
        </div>{/if}
      {#if taskID || scope.kind !== "global"}<Checkbox
          label={`Mute this ${taskID ? "task" : scope.kind}`}
          checked={muted}
          onchange={toggleMute}
        />{/if}
      {#if draft && muteCount > 0}<div>
          <p>{muteCount} saved scope mutes, including any deleted tasks or workspaces.</p>
          <button
            class="gp-btn"
            type="button"
            onclick={() => {
              if (draft)
                draft = {
                  ...draft,
                  muted_workspace_ids: [],
                  muted_repository_ids: [],
                  muted_task_ids: [],
                };
            }}
          >
            Clear saved scope mutes
          </button>
        </div>{/if}
    </fieldset>
    <p>
      New activity only when enabled. Generic previews keep task content private. Submitted means {osDisplayName(
        $hostPlatform.os,
      )} accepted the request; Focus and system settings can suppress display.
    </p>
    <button class="gp-btn" onclick={save} disabled={busy}>
      {pending ? "Try saving again" : "Save notification settings"}
    </button>
  {/if}
  <button class="gp-btn" onclick={refresh} disabled={busy || !!pending}>Refresh settings</button>
  {#if error}<p role="alert">{error}</p>{/if}
</details>

<style>
  .native-settings {
    margin: 12px 0;
    padding: 10px;
    border: 1px solid rgb(var(--c-border));
    border-radius: var(--gp-r-md);
    font-size: var(--text-xs);
  }
  summary {
    cursor: pointer;
  }
  fieldset {
    border: 0;
    padding: 12px 0;
    display: grid;
    gap: 9px;
  }
  label {
    display: flex;
    align-items: center;
    gap: 7px;
  }
  .times {
    display: flex;
    gap: 12px;
  }
  p {
    color: rgb(var(--c-text-muted));
    line-height: 1.5;
  }
  button {
    margin-right: 8px;
    cursor: pointer;
  }
  button:disabled {
    opacity: 0.5;
  }
  input {
    accent-color: rgb(var(--c-accent));
  }
  [role="alert"] {
    color: rgb(var(--c-danger));
  }
</style>
