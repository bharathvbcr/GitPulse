<script lang="ts">
  /**
   * Categorized per-check list for GitHub `statusCheckRollup` entries.
   *
   * Used both in full mode inside `PullRequestDetail.svelte` and in compact
   * mode inside the `GitHubPanel.svelte` hover preview popover. Only `https://`
   * URLs validated by `isSafeHttpsUrl` become clickable log links.
   */
  import { CheckCircle2, Clock, ExternalLink, HelpCircle, XCircle } from "@lucide/svelte";
  import { openExternal } from "../../desktop/openExternal";
  import { categorizeChecks, isSafeHttpsUrl } from "../../github/checks";
  import type { CheckItem } from "../../github/types";

  let {
    checks,
    compact = false,
  }: {
    checks: readonly CheckItem[];
    /** Limits passing check rows in hover previews so failures stay prominent. */
    compact?: boolean;
  } = $props();

  const grouped = $derived(categorizeChecks(checks));

  const sections = $derived([
    { id: "failure" as const, label: "Failing", tone: "text-danger", items: grouped.failure },
    { id: "pending" as const, label: "Pending", tone: "text-warn", items: grouped.pending },
    { id: "unknown" as const, label: "Unknown", tone: "text-textMuted", items: grouped.unknown },
    { id: "success" as const, label: "Passing", tone: "text-ok", items: grouped.success },
  ].filter((section) => section.items.length > 0));

  function visibleItems(sectionId: "failure" | "pending" | "unknown" | "success", items: readonly CheckItem[]): readonly CheckItem[] {
    if (!compact) return items;
    if (sectionId === "success") return items.slice(0, 3);
    return items.slice(0, 8);
  }
</script>

{#if sections.length > 0}
  <div class="space-y-2" data-pr-checks-list>
    {#each sections as section (section.id)}
      {@const shown = visibleItems(section.id, section.items)}
      {@const hiddenCount = section.items.length - shown.length}
      <div class="space-y-1" data-check-group={section.id}>
        <div class="flex items-center justify-between gap-2 text-micro font-mono {section.tone}">
          <span>{section.label} ({section.items.length})</span>
        </div>
        <ul class="space-y-1">
          {#each shown as check, index (`${section.id}:${check.name}:${check.workflow ?? ""}:${index}`)}
            <li class="flex items-center justify-between gap-2 text-meta">
              <span class="flex items-center gap-1.5 min-w-0">
                {#if section.id === "failure"}
                  <XCircle size={12} class="text-danger shrink-0" aria-hidden="true" />
                {:else if section.id === "pending"}
                  <Clock size={12} class="text-warn shrink-0" aria-hidden="true" />
                {:else if section.id === "success"}
                  <CheckCircle2 size={12} class="text-ok shrink-0" aria-hidden="true" />
                {:else}
                  <HelpCircle size={12} class="text-textMuted shrink-0" aria-hidden="true" />
                {/if}
                <span class="truncate text-textPrimary" title={check.workflow ? `${check.workflow} / ${check.name}` : check.name}>
                  {#if check.workflow}
                    <span class="text-textMuted">{check.workflow} / </span>
                  {/if}
                  {check.name}
                </span>
              </span>
              <span class="flex items-center gap-2 shrink-0 font-mono text-micro text-textMuted">
                {#if check.state}
                  <span class={section.tone}>{check.state.toLowerCase().replace(/_/g, " ")}</span>
                {/if}
                {#if isSafeHttpsUrl(check.details_url)}
                  <button
                    type="button"
                    class="inline-flex items-center gap-1 text-accent hover:underline"
                    onclick={(event) => {
                      event.stopPropagation();
                      void openExternal(check.details_url);
                    }}
                    title={`Open logs for ${check.name}`}
                    aria-label={`Open logs for ${check.name}`}
                    data-check-log-link={check.details_url}
                  >
                    <span>Logs</span>
                    <ExternalLink size={10} aria-hidden="true" />
                  </button>
                {/if}
              </span>
            </li>
          {/each}
        </ul>
        {#if hiddenCount > 0}
          <div class="text-micro text-textMuted font-mono">+{hiddenCount} more {section.label.toLowerCase()}</div>
        {/if}
      </div>
    {/each}
  </div>
{/if}
