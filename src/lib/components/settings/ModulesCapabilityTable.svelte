<script lang="ts">
  import { featureStore } from "../../features/featureStore";
  import {
    MODULE_CAPABILITY_REGISTRY,
    isModuleEnabled,
    isWorkerActive,
    type BackgroundWorkerId,
    type OptionalModuleId,
  } from "../../features/catalog";

  interface ModuleRow {
    readonly key: string;
    readonly label: string;
    readonly summary: string;
    readonly moduleIds: readonly OptionalModuleId[];
    readonly featureIds: readonly string[];
    readonly workers: readonly BackgroundWorkerId[];
  }

  function buildRow(
    key: string,
    label: string,
    summary: string,
    moduleIds: readonly OptionalModuleId[],
  ): ModuleRow {
    const featureIds = moduleIds.flatMap((id) => MODULE_CAPABILITY_REGISTRY[id].featureIds);
    const workers = moduleIds.flatMap((id) => MODULE_CAPABILITY_REGISTRY[id].workerIds);
    return { key, label, summary, moduleIds, featureIds, workers };
  }

  const MODULE_ROWS: readonly ModuleRow[] = [
    buildRow("code-map", "Code Map & Docs", "Symbol graph, call hierarchy & live vault", ["code:map"]),
    buildRow("insights", "Insights", "Churn, hotspots, contributor metrics", ["insights"]),
    buildRow("mavi", "Mavi", "Visual diagram canvas", ["mavi"]),
    buildRow("fleet-tasks", "Fleet & Tasks", "Multi-repo overview & CI status watch", ["fleet", "tasks"]),
  ];

  const disabled = $derived($featureStore.disabled);
  const locked = $derived($featureStore.unreadable);

  function rowSurfaceEnabled(row: ModuleRow): boolean {
    return row.moduleIds.some((id) => isModuleEnabled(id, disabled));
  }

  function rowBackgroundEnabled(row: ModuleRow): boolean {
    if (row.workers.length === 0) return false;
    return row.workers.some((worker) => isWorkerActive(worker, disabled));
  }

  function rowStatus(row: ModuleRow): "Active" | "Paused" | "Surface only" {
    const surfaceOn = rowSurfaceEnabled(row);
    if (!surfaceOn) return "Paused";
    if (row.workers.length === 0) return "Active";
    return rowBackgroundEnabled(row) ? "Active" : "Surface only";
  }

  async function toggleIds(ids: readonly string[], enable: boolean) {
    if (locked || ids.length === 0) return;
    const next = new Set(disabled);
    for (const id of ids) {
      if (enable) next.delete(id);
      else next.add(id);
    }
    await featureStore.save([...next]);
  }
</script>

<section class="gp-card p-4 flex flex-col gap-3" data-group="modules-overview">
  <div class="flex flex-col gap-0.5">
    <h3 class="gp-label">Optional Modules &amp; Background Workers</h3>
    <p class="text-micro text-textMuted">
      Optional workspace surfaces and the background indexing bound to them. Core Git and agent policy gates stay active.
    </p>
  </div>

  <div class="overflow-x-auto rounded-lg border border-edge bg-background/40">
    <table class="w-full text-left border-collapse">
      <thead class="bg-surfaceHover/40">
        <tr class="text-micro font-medium text-textMuted">
          <th class="py-2 px-3">Module</th>
          <th class="py-2 px-3 text-center">Surface</th>
          <th class="py-2 px-3 text-center">Background work</th>
          <th class="py-2 px-3 text-right">Status</th>
        </tr>
      </thead>
      <tbody class="text-xs">
        <tr>
          <td class="py-2.5 px-3">
            <div class="font-medium text-textPrimary">Work (Core Git)</div>
            <div class="text-micro text-textMuted">Staging, diffs, commits, conflict editor</div>
          </td>
          <td class="py-2.5 px-3 text-center text-micro text-textMuted">Always on</td>
          <td class="py-2.5 px-3 text-center text-micro text-textMuted">Always on</td>
          <td class="py-2.5 px-3 text-right">
            <span class="inline-flex items-center px-2 py-0.5 rounded-full text-micro font-medium bg-accent/15 text-accent">
              Core
            </span>
          </td>
        </tr>

        {#each MODULE_ROWS as row (row.key)}
          {@const surfaceOn = rowSurfaceEnabled(row)}
          {@const bgOn = rowBackgroundEnabled(row)}
          {@const status = rowStatus(row)}
          <tr data-module-row={row.key}>
            <td class="py-2.5 px-3">
              <div class="font-medium text-textPrimary">{row.label}</div>
              <div class="text-micro text-textMuted">{row.summary}</div>
            </td>
            <td class="py-2.5 px-3 text-center">
              <button
                type="button"
                role="switch"
                aria-checked={surfaceOn}
                aria-label="{row.label} surface"
                disabled={locked}
                onclick={() => void toggleIds(row.featureIds, !surfaceOn)}
                class="relative inline-flex h-5 w-9 shrink-0 items-center rounded-full border transition-colors cursor-pointer disabled:opacity-50 {surfaceOn
                  ? 'bg-accent border-accent'
                  : 'bg-surfaceHover border-edge'}"
              >
                <span
                  class="inline-block h-3.5 w-3.5 rounded-full bg-surface shadow-sm transition-transform {surfaceOn
                    ? 'translate-x-4'
                    : 'translate-x-0.5'}"
                ></span>
              </button>
            </td>
            <td class="py-2.5 px-3 text-center">
              {#if row.workers.length === 0}
                <span class="text-micro text-textMuted">None</span>
              {:else}
                <button
                  type="button"
                  role="switch"
                  aria-checked={bgOn}
                  aria-label="{row.label} background work"
                  disabled={locked || !surfaceOn}
                  onclick={() => void toggleIds(row.workers, !bgOn)}
                  class="relative inline-flex h-5 w-9 shrink-0 items-center rounded-full border transition-colors cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed {bgOn
                    ? 'bg-accent border-accent'
                    : 'bg-surfaceHover border-edge'}"
                >
                  <span
                    class="inline-block h-3.5 w-3.5 rounded-full bg-surface shadow-sm transition-transform {bgOn
                      ? 'translate-x-4'
                      : 'translate-x-0.5'}"
                  ></span>
                </button>
              {/if}
            </td>
            <td class="py-2.5 px-3 text-right">
              {#if status === "Active"}
                <span class="inline-flex items-center px-2 py-0.5 rounded-full text-micro font-medium bg-ok/15 text-ok">
                  Active
                </span>
              {:else if status === "Surface only"}
                <span class="inline-flex items-center px-2 py-0.5 rounded-full text-micro font-medium bg-surfaceHover text-textSecondary">
                  Surface only
                </span>
              {:else}
                <span class="inline-flex items-center px-2 py-0.5 rounded-full text-micro font-medium bg-surfaceHover text-textMuted">
                  Paused
                </span>
              {/if}
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>

  <p class="text-micro text-textMuted">
    Turning a module off immediately stops its background indexing without touching Git repository files. Agent policy protections stay active.
  </p>
</section>
