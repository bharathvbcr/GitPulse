<script lang="ts">
  /**
   * GitPulse's two Lappi switches, both off by default.
   *
   * Asking lets Lappi pre-select a type only when GitPulse's own classifier
   * could not type the staged change; the user still edits and commits the
   * message. Asking sends the staged diff to the local Lappi process
   * (`src-tauri/src/lappi/request.rs`), so the switch says that and not only
   * "ask". It is not the AI-provider consent gate: the socket is local. The
   * Lappi consult and the AI consent check run in the same
   * `generate_commit_message` call, Lappi first and whatever the AI consent
   * state is; AI commit-message generation, which can send the same diff to a
   * model server, has its own consent. Recording keeps local caller records
   * under Lappi's held-out store and sends nothing anywhere. What recording has done is shown beside the
   * switch, because "on, nothing written" and "on, stopped at the cap" look
   * identical from the switch alone.
   */
  import { Info } from "@lucide/svelte";
  import { explainError } from "../workbench/client";
  import SettingToggle from "./SettingToggle.svelte";
  import { lappi, refreshLappi, saveLappi, type LappiSettings } from "../stores/lappiStore";
  import { loadOnce } from "../settings/loadOnce";
  import { t } from "../ui/copy/catalog";

  let { active = true }: { active?: boolean } = $props();

  let busy = $state(false);
  let error = $state("");

  const view = $derived($lappi);

  async function load() {
    busy = true;
    error = "";
    try {
      await refreshLappi();
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }

  async function save(next: LappiSettings) {
    if (busy) return;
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

  // One automatic attempt: a failed load shows its error and a Retry button
  // rather than re-running this effect as `busy` settles.
  const loader = loadOnce(load);
  $effect(() => {
    if (active) loader.request();
  });
</script>

<div class="space-y-1 text-meta" data-testid="lappi-settings">
  <div class="flex items-center gap-1.5 mb-1.5">
    <h3 class="gp-label">{t("settings.commitTypeHelper.heading")}</h3>
    <span
      class="text-textMuted inline-flex items-center"
      title={t("settings.commitTypeHelper.glossaryTooltip")}
      aria-label={t("settings.commitTypeHelper.glossaryTooltip")}
    >
      <Info size={12} />
    </span>
  </div>
  <SettingToggle
    label={t("settings.commitTypeHelper.suggestLabel")}
    description={t("settings.commitTypeHelper.suggestDescription")}
    checked={view.settings.ask_on_ambiguous_commit_type}
    disabled={busy || !view.transport_supported}
    onchange={(next) => void save({ ...view.settings, ask_on_ambiguous_commit_type: next })}
  />
  <SettingToggle
    label={t("settings.commitTypeHelper.recordLabel")}
    description={t("settings.commitTypeHelper.recordDescription")}
    checked={view.settings.record_caller_data}
    disabled={busy || !view.transport_supported}
    onchange={(next) => void save({ ...view.settings, record_caller_data: next })}
  />
  {#if view.collect_forced_off}
    <p class="text-textMuted" data-testid="lappi-collect-off">{t("settings.commitTypeHelper.pausedByEnv")}</p>
  {/if}
  {#if view.store}
    <p class="text-textMuted" data-testid="lappi-store-status">
      Recorded {view.store.written}, dropped {view.store.dropped}{view.store.stopped
        ? ` · stopped: ${view.store.stopped.replaceAll("_", " ")}`
        : ""}{view.store.last_error ? ` · ${view.store.last_error}` : ""}
    </p>
  {/if}
  {#if error}
    <p class="text-warn" role="alert">{error}</p>
    <button type="button" class="gp-btn text-meta px-2 py-0.5" disabled={busy} onclick={() => loader.retry()}>{t("settings.commitTypeHelper.tryAgain")}</button>
  {/if}
</div>
