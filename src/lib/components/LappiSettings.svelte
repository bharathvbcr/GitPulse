<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * GitPulse's Lappi switches, all off by default.
   *
   * Backed by `ProductionLappiBackend` (`src-tauri/src/lappi/backend.rs`) via
   * `cmd_lappi_settings` / `cmd_lappi_settings_save` while the Stage 3 GPUI
   * crate remains isolated behind its merge gate.
   */
  import { explainError } from "../workbench/client";
  import SettingToggle from "./SettingToggle.svelte";
  import { lappi, refreshLappi, saveLappi, type LappiSettings } from "../stores/lappiStore";
  import { loadOnce } from "../settings/loadOnce";

  let { active = true }: { active?: boolean } = $props();

  let busy = $state(false);
  let readOk = $state(false);
  let error = $state("");

  const view = $derived($lappi);

  const socketStatusText = $derived.by(() => {
    if (!view.transport_supported) {
      return "Local Unix socket is not supported on this platform.";
    }
    if (view.socket && view.socket_available) {
      return `Local socket available: ${view.socket}`;
    }
    if (view.socket) {
      return `Local socket not running: ${view.socket}`;
    }
    return "Local socket path is not configured.";
  });

  async function load() {
    busy = true;
    error = "";
    try {
      await refreshLappi();
      readOk = true;
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }

  async function save(next: LappiSettings) {
    if (busy || !readOk) return;
    busy = true;
    error = "";
    try {
      await saveLappi(next);
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }

  // One automatic attempt: a failed load shows its error and a Try again button
  // rather than re-running this effect as `busy` settles.
  const loader = loadOnce(load);
  $effect(() => {
    if (active) loader.request();
  });

  /** Why the store stopped, by `StoreStatus.stopped`, for the reasons that have a folder to look in. */
  const STOP_REASONS: Record<string, string> = {
    store_over_cap: "the files in the folder have reached the 256 MiB limit. Every file in it counts.",
    store_too_many_files: "the folder holds more than 4096 entries.",
    day_file_over_cap: "today's record file has reached the 32 MiB limit.",
    day_file_not_a_plain_file: "today's record file is a link, a pipe, a folder, or has a second name.",
    day_file_not_ours: "today's record file belongs to another user.",
  };
</script>

<div class="space-y-1 text-meta" data-testid="lappi-settings">
  <h3 class="gp-label mb-1.5">Lappi</h3>
  <SettingToggle
    label="Ask Lappi on ambiguous commit types"
    description="Off by default. When the staged change has no clear type, the staged diff is sent to the local Lappi process on this computer, over a local socket. This is separate from AI commit-message generation, which has its own consent. Its answer can only pre-select the type in the draft you edit."
    checked={view.settings.ask_on_ambiguous_commit_type}
    disabled={busy || !readOk || !view.transport_supported}
    onchange={(next) => void save({ ...view.settings, ask_on_ambiguous_commit_type: next })}
  />
  <SettingToggle
    label="Ask Lappi on PR triage"
    description="Off by default. Sends a bounded, redacted local PR triage summary to the local Lappi process over the local socket when you run PR triage. Advisory only — deterministic local triage always runs without it."
    checked={view.settings.ask_on_pr_triage}
    disabled={busy || !readOk || !view.transport_supported}
    onchange={(next) => void save({ ...view.settings, ask_on_pr_triage: next })}
  />
  <SettingToggle
    label="Record Lappi caller data (local only)"
    description="Off by default. Keeps counts about ambiguous drafts and the type you committed — never the patch or the message — in Lappi's held-out folder on this computer. Nothing is uploaded."
    checked={view.settings.record_caller_data}
    disabled={busy || !readOk || !view.transport_supported}
    onchange={(next) => void save({ ...view.settings, record_caller_data: next })}
  />
  <p class="text-textMuted" role="status" data-testid="lappi-socket-status">{socketStatusText}</p>
  {#if view.collect_forced_off}
    <p class="text-textMuted" role="status" data-testid="lappi-collect-off">LAPPI_COLLECT=0 is set, so nothing is recorded.</p>
  {/if}
  {#if view.store}
    <p class="text-textMuted" role="status" data-testid="lappi-store-status">
      Recorded {view.store.written}, dropped {view.store.dropped}{view.store.stopped
        ? ` · stopped: ${view.store.stopped.replaceAll("_", " ")}`
        : ""}{view.store.last_error ? ` · ${view.store.last_error}` : ""}
    </p>
    {#if view.store.stopped && STOP_REASONS[view.store.stopped]}
      <p class="text-warn" role="status" data-testid="lappi-store-stopped">
        Nothing more is recorded: {STOP_REASONS[view.store.stopped]} Folder: {view.store.dir}
      </p>
    {/if}
  {/if}
  {#if error}
    <p class="text-warn" role="alert">{error}</p>
    <button type="button" class="gp-btn text-meta px-2 py-0.5" disabled={busy} onclick={() => loader.retry()}>Try again</button>
  {/if}
</div>
