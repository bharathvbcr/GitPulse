<script lang="ts">
  import Checkbox from "./Checkbox.svelte";
  import ListPreviewToggle from "./ListPreviewToggle.svelte";
  import { LIST_PREVIEW_ROWS, previewSlice } from "../ui/previewList";
  import { onMount } from "svelte";
  import { invoke } from "../ipc/invoke";
  import { RefreshCw, ShieldCheck, FolderTree, Clock, X, GitBranch, Trash2 } from "@lucide/svelte";
  import type { StorageReport } from "../storage/types";
  import type { CacheInventory, HygienePlan, HygieneOutcome } from "../storage/hygiene/types";
  import {
    DEFAULT_HYGIENE_DEFAULTS,
    INHERITED_OVERRIDE,
    RETENTION_CHOICES,
    ignoreRule,
    loadHygieneSettings,
    resolveRetention,
    reviewDue,
    saveDefaults,
    saveOverride,
    type HygieneDefaults,
    type RepoHygieneOverride,
  } from "../storage/hygiene/preferences";
  import { humanBytes } from "../storage/format";
  import { copyText } from "../desktop/clipboard";
  import { harnessStore, type Guarded } from "../stores/harnessStore";
  import { identityKey, isCaseInsensitiveFs } from "../repos/paths";
  import { reportPanelError } from "../diagnostics/report";
  import { formatError, formatErrorRaw } from "../ui/formatError";
  import { createAdaptiveTimer } from "../runtime/adaptiveTimer";
  import { readBackgroundDocument } from "../runtime/foreground";

  let { report, onchanged }: { report: StorageReport; onchanged: () => Promise<void> } = $props();
  let defaults = $state<HygieneDefaults>({ ...DEFAULT_HYGIENE_DEFAULTS });
  let override = $state<RepoHygieneOverride>({ ...INHERITED_OVERRIDE });
  let inventory = $state<CacheInventory | null>(null);
  let plan = $state<HygienePlan | null>(null);
  let result = $state<HygieneOutcome | null>(null);
  /** Which long lists the reader expanded; the panel remounts per repository, so they reset with it. */
  let expandedLists = $state({ artifacts: false, entries: false });
  let busy = $state(false);
  let scanning = $state(false);
  let executing = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let clock = $state(Date.now());
  let alive = true;
  let epoch = 0;
  let retryAfter = 0;
  let pending: HygienePlan | null = null;
  let repoPath = $derived(report.repo_path);
  let key = $derived(identityKey(repoPath, { caseInsensitive: isCaseInsensitiveFs() }));
  let expired = $derived(plan !== null && clock >= plan.expires_at * 1000);
  let retention = $derived(resolveRetention(defaults, override));

  function storage() {
    try {
      return localStorage;
    } catch {
      return null;
    }
  }
  const unsaved = "Settings couldn't be saved; they apply only to this visit.";
  /** This repository's departure from the host-wide default. */
  function persistOverride() {
    if (!saveOverride(storage(), key, override)) notice = unsaved;
  }
  /** The host-wide record every repository reads. */
  function persistDefaults() {
    if (!saveDefaults(storage(), defaults)) notice = unsaved;
  }

  async function scanCaches() {
    if (scanning || executing) return;
    const mine = epoch;
    scanning = true;
    error = null;
    try {
      const next = await invoke<CacheInventory>("cmd_cache_inventory");
      if (!alive || mine !== epoch) return;
      inventory = next;
      // The caches just measured are the host's, so the stamp is the host's:
      // one review per week, not one per week per repository.
      defaults = { ...defaults, lastSharedReview: Date.now() };
      persistDefaults();
    } catch (e) {
      if (alive && mine === epoch) {
        error = reportPanelError("hygiene", e);
        retryAfter = Date.now() + 60 * 60 * 1000;
      }
    } finally {
      if (alive && mine === epoch) scanning = false;
    }
  }

  async function cancelPreview() {
    const current = pending;
    if (!current) return;
    try {
      await invoke<void>("cmd_hygiene_cancel", { repoPath: current.repo_path, planId: current.id });
      if (alive) {
        if (!executing) {
          plan = null;
          pending = null;
        } else notice = "Cancellation requested. Entries already removed cannot be restored.";
      }
    } catch (e) {
      if (alive) error = reportPanelError("hygiene", e);
    }
  }

  async function preview(target: string) {
    if (busy || executing) return;
    const mine = ++epoch;
    busy = true;
    error = null;
    result = null;
    try {
      await cancelPreview();
      const next = await invoke<HygienePlan>("cmd_hygiene_prepare", {
        repoPath,
        target,
        minAgeDays: retention.days,
      });
      if (!alive || mine !== epoch) {
        await invoke<void>("cmd_hygiene_cancel", { repoPath: next.repo_path, planId: next.id });
        return;
      }
      plan = next;
      pending = next;
      clock = Date.now();
    } catch (e) {
      if (alive && mine === epoch) error = reportPanelError("hygiene", e);
    } finally {
      if (alive && mine === epoch) busy = false;
    }
  }

  async function execute() {
    const current = plan;
    if (!current || expired || executing) return;
    executing = true;
    error = null;
    try {
      const next = await invoke<Guarded<HygieneOutcome>>("cmd_hygiene_execute", {
        repoPath: current.repo_path,
        planId: current.id,
      });
      harnessStore.recordVerdict(next.policy, current.repo_path);
      if (!alive) return;
      result = next.output;
      plan = null;
      pending = null;
      await onchanged();
      if (current.scope === "shared") inventory = null;
    } catch (e) {
      if (alive) {
        error = reportPanelError("hygiene", e);
        plan = null;
        pending = null;
      }
    } finally {
      if (alive) executing = false;
    }
  }

  async function copyIgnore(path: string) {
    const rule = ignoreRule(path);
    if (!rule) {
      error = "This path requires manual ignore-rule review.";
      return;
    }
    try {
      if (!(await copyText(rule + "\n"))) {
        error = "Clipboard is unavailable. Add this reviewed rule manually: " + rule;
        return;
      }
      notice = `Copied ${rule} — review it in the repository's .gitignore. Tracked files remain tracked.`;
      // prettier-ignore
    } catch (e) {
      error = formatError(e);
    }
  }

  onMount(() => {
    ({ defaults, override } = loadHygieneSettings(storage(), key));
    // Only inventory runs on a timer. Every deletion still needs a fresh
    // preview and the user's explicit click, with backend revalidation.
    const tick = () => {
      clock = Date.now();
      if (
        !readBackgroundDocument() &&
        clock >= retryAfter &&
        reviewDue(defaults, clock) &&
        !busy &&
        !executing &&
        !scanning
      )
        void scanCaches();
    };
    tick();
    const stopTimer = createAdaptiveTimer(tick, 30_000);
    return () => {
      alive = false;
      epoch++;
      stopTimer();
      if (pending)
        void invoke<void>("cmd_hygiene_cancel", {
          repoPath: pending.repo_path,
          planId: pending.id,
        }).catch((e) => console.warn("Could not cancel hygiene preview", formatErrorRaw(e)));
    };
  });
</script>

<section class="gp-card space-y-4 p-4" aria-label="Repository hygiene">
  <div class="flex items-start justify-between gap-3">
    <div>
      <h3 class="flex items-center gap-2 text-sm font-semibold text-textPrimary">
        <ShieldCheck size={16} /> Repository hygiene
      </h3>
      <p class="mt-1 text-xs text-textMuted">
        Review stale build output, protect local work, and maintain shared caches with their owning
        tools.
      </p>
    </div>
    <button
      class="gp-btn shrink-0"
      data-size="sm"
      onclick={scanCaches}
      disabled={scanning || executing || busy}
    >
      <RefreshCw size={12} class={scanning ? "animate-spin" : ""} />{scanning
        ? "Inspecting…"
        : "Inspect shared caches"}
    </button>
  </div>

  <div class="space-y-2 rounded-xl bg-surface/50 p-3 text-xs text-textSecondary">
    <label class="flex flex-wrap items-center gap-2">
      <Clock size={12} /> Previews in this repository keep output modified within
      <select
        aria-label="Retention for this repository"
        class="gp-select"
        bind:value={override.retentionDays}
        onchange={persistOverride}
        disabled={busy || executing}
      >
        <option value={null}>Use the default · {defaults.retentionDays} days</option>
        {#each RETENTION_CHOICES as days (days)}<option value={days}>{days} days</option>{/each}
      </select>
      <span class="text-textMuted">
        {retention.source === "default"
          ? "Inherited from your hygiene default."
          : `Only this repository. The default stays ${defaults.retentionDays} days.`}
      </span>
    </label>
    <label class="flex items-center gap-2">
      <Checkbox
        ariaLabel="Review shared caches weekly"
        checked={defaults.reviewSharedCaches}
        onchange={(next) => {
          defaults.reviewSharedCaches = next;
          persistDefaults();
        }}
      />Review shared caches weekly while a Storage page is open
    </label>
    <p class="text-textMuted">
      Shared caches belong to the host, not to one repository, so this switch and its weekly timer
      are shared by every repository — reviewing once covers them all. Change the inherited default,
      roots and scheduled cleanup in the repository hygiene section of Settings.
    </p>
  </div>
  <div class="rounded-xl p-3 text-xs bg-surface/50 flex items-center justify-between gap-4">
    <div class="flex items-center gap-3 min-w-0">
      <div class="w-8 h-8 rounded-lg bg-ok/15 text-ok flex items-center justify-center shrink-0">
        <GitBranch size={15} />
      </div>
      <div class="min-w-0">
        <strong class="text-textPrimary flex items-center gap-1.5">
          Stale & Dead Branches
          <span class="gp-chip font-mono" data-tone="accent" data-kind="label">deadbranch</span>
        </strong>
        <p class="text-textMuted mt-0.5">
          Detect merged, squash-merged, or inactive branches and prune safely with restorable
          backups.
        </p>
      </div>
    </div>
    <button
      type="button"
      class="gp-btn shrink-0"
      data-size="sm"
      onclick={() => window.dispatchEvent(new CustomEvent("gitpulse:branch-cleanup"))}
    >
      <Trash2 size={12} />
      <span>Clean branches…</span>
    </button>
  </div>

  <p class="text-xs text-textMuted">
    Cleanup checks ignore rules, tracked files, producer markers, modification times and open files.
    Stop builds first. Recent output, environments and persistent state are preserved.
  </p>

  {#if error}<p role="alert" class="gp-notice" data-tone="danger">{error}</p>{/if}
  {#if notice}<p role="status" class="text-xs text-textSecondary">{notice}</p>{/if}
  {#if result}
    <div role="status" class="rounded-xl bg-surface p-3 text-xs space-y-1">
      <strong class={result.success ? "text-ok" : "text-warn"}>
        {result.success ? "Maintenance completed" : "Maintenance incomplete"}
      </strong>
      <p>{result.message}</p>
      <p class="font-mono text-textMuted">
        Before: {humanBytes(result.bytes_before)} · After: {result.bytes_after === null
          ? "measurement unavailable"
          : humanBytes(result.bytes_after)}
      </p>
    </div>
  {/if}
  {#if plan}
    <div
      role="region"
      aria-label="Cleanup preview"
      class="rounded-xl bg-warn/10 p-4 space-y-2 text-xs"
    >
      <div class="flex justify-between">
        <strong class="text-textPrimary">
          {plan.scope === "shared" ? "Shared cache maintenance" : "Cleanup preview"} · {plan.label}
        </strong><span>
          {expired
            ? "Expired — preview again"
            : `Expires in ${Math.ceil((plan.expires_at * 1000 - clock) / 60_000)} min`}
        </span>
      </div>
      <p class="break-all font-mono">{plan.path}</p>
      <p>{plan.files.toLocaleString()} files · {humanBytes(plan.bytes)} current logical size</p>
      <p>{plan.warning}</p>
      <p class="break-all font-mono text-textMuted">{plan.command}</p>
      <div class="flex gap-2 pt-2">
        <button
          class="gp-btn"
          data-variant="danger"
          onclick={execute}
          disabled={expired || executing}
        >
          {executing
            ? "Maintaining…"
            : plan.scope === "shared"
              ? "Run shared cache maintenance"
              : "Remove reviewed output"}
        </button>
        <button class="gp-btn" onclick={cancelPreview}>
          <X size={12} />{executing ? "Stop" : "Cancel"}
        </button>
      </div>
    </div>
  {/if}

  <details open>
    <summary class="cursor-pointer text-xs font-semibold text-textSecondary">
      Repository output ({report.artifacts.length} shown)
    </summary>
    {#if report.scan.truncated}<p class="mt-2 text-xs text-warn">
        Inventory is partial. Every selected directory must pass a separate complete inspection.
      </p>{/if}
    <div class="mt-2 space-y-2">
      {#each previewSlice(report.artifacts, expandedLists.artifacts, LIST_PREVIEW_ROWS) as artifact (artifact.path)}
        {@const blocked = report.reclaim.find(
          (item) => item.label === artifact.path,
        )?.blocked_reason}
        <div class="flex flex-wrap items-center gap-2 py-2 text-xs">
          <FolderTree size={12} class="text-textMuted" /><span
            class="flex-1 min-w-32 font-mono break-all"
          >
            {artifact.path}
          </span>
          <span class="text-textMuted">{humanBytes(artifact.bytes)}</span>
          {#if artifact.checks_unexamined}<span class="text-warn">
              Ignore check did not run
            </span>{/if}
          {#if !artifact.scan_complete}<span
              class="text-warn"
              title="The walk did not reach the end of this directory, so its size is a floor and what the rest of it holds is unknown"
            >
              Not read in full
            </span>{/if}
          {#if artifact.tracked_files > 0}<span class="text-warn">
              {artifact.tracked_files} tracked · preserved
            </span>{/if}
          {#if artifact.unignored && artifact.tracked_files === 0 && !artifact.checks_unexamined}<button
              class="gp-btn"
              onclick={() => copyIgnore(artifact.path)}
            >
              Copy ignore rule
            </button>{/if}
          {#if blocked}<span class="text-warn" title={blocked}>
              Preserved · review required
            </span>{/if}
          <button
            class="gp-btn"
            disabled={busy ||
              executing ||
              scanning ||
              !artifact.scan_complete ||
              artifact.tracked_files > 0 ||
              artifact.unignored ||
              artifact.checks_unexamined ||
              !!blocked}
            onclick={() => preview(`local:${artifact.path}`)}
          >
            Preview cleanup
          </button>
        </div>
      {:else}<p class="py-2 text-xs text-textMuted">
          No build or cache directories were found in this scan.
        </p>{/each}
    </div>
    <ListPreviewToggle
      class="mt-2"
      total={report.artifacts.length}
      noun="directories"
      bind:expanded={expandedLists.artifacts}
    />
  </details>
  {#if inventory}
    <div class="space-y-3">
      <h4 class="text-xs font-semibold text-textSecondary">
        Shared caches and profile backups · measured {new Date(
          inventory.measured_at * 1000,
        ).toLocaleString()}
      </h4>
      {#each previewSlice(inventory.entries, expandedLists.entries, LIST_PREVIEW_ROWS) as entry (entry.id)}
        <div class="rounded-xl bg-surface/60 p-3 text-xs space-y-1">
          <div class="flex items-center justify-between gap-2">
            <strong>{entry.label}</strong><span class="font-mono">
              {entry.bytes === null ? "Not measured" : humanBytes(entry.bytes)}
            </span>
          </div>
          {#if entry.path}<p class="break-all font-mono text-textMuted">{entry.path}</p>{/if}
          {#if entry.modified_at !== null}<p class="text-textMuted">
              Modified {new Date(entry.modified_at * 1000).toLocaleString()} · {Math.max(
                0,
                Math.floor((Date.now() / 1000 - entry.modified_at) / 86400),
              )} days old
            </p>{/if}
          <p class="text-textSecondary">{entry.note}</p>
          {#if entry.error}<p class="text-warn">Unavailable: {entry.error}</p>{/if}
          {#if entry.action}<button
              class="gp-btn mt-2"
              disabled={busy || executing || scanning}
              onclick={() => preview(`${entry.confirm_only ? "backup" : "cache"}:${entry.id}`)}
            >
              {entry.action}…
            </button>{/if}
        </div>
      {/each}
      <ListPreviewToggle
        total={inventory.entries.length}
        noun="entries"
        bind:expanded={expandedLists.entries}
      />
    </div>
  {/if}
  <details class="text-xs text-textMuted">
    <summary class="cursor-pointer">Efficient maintenance strategies</summary>
    <ul class="list-disc pl-4 mt-2 space-y-1">
      <li>
        Cargo: keep automatic global GC enabled; clean stale repository output separately. Give each
        concurrent worktree its own target folder and remove it when the worktree ends; do not share
        one target folder across worktrees or add a compiler cache.
      </li>
      <li>
        Go: let automatic build-cache expiry work. Module downloads and fuzzing inputs are
        preserved.
      </li>
      <li>
        Gradle: use native cache retention; preserve wrappers, module caches and daemon state.
      </li>
      <li>
        Swift / Xcode: use native build cleanup after stopping builds; .build can contain dependency
        checkouts.
      </li>
      <li>
        Python / Node: prune unused shared entries while retaining environments, installed packages,
        models and datasets.
      </li>
    </ul>
  </details>
</section>
