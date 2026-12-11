<script lang="ts">
  import { untrack } from "svelte";
  import { invoke } from "../ipc/invoke";
  import { shortHash } from "../format";
  import { formatError } from "../ui/formatError";
  import type { LandIdentityRecord } from "../provenance/types";

  let {
    repoPath,
    refreshToken = 0,
  }: {
    repoPath: string;
    refreshToken?: number;
  } = $props();

  let records = $state<LandIdentityRecord[]>([]);
  let loading = $state(false);
  let error = $state("");
  let requestToken = 0;

  function shortRef(ref: string): string {
    return ref.startsWith("refs/heads/") ? ref.slice("refs/heads/".length) : ref;
  }

  function badgeInfo(row: LandIdentityRecord): { label: string; tone: string } {
    if (row.reverted_by) {
      return { label: `Reverted by ${shortHash(row.reverted_by, 7)}`, tone: "danger" };
    }
    if (row.status === "confirmed") {
      return { label: "Confirmed", tone: "ok" };
    }
    if (row.status === "intent") {
      return { label: "Pending", tone: "warn" };
    }
    return { label: "Aborted", tone: "neutral" };
  }

  async function load(path: string) {
    const token = ++requestToken;
    loading = true;
    error = "";
    try {
      const rows = await invoke<LandIdentityRecord[]>("cmd_list_land_identities", {
        repoPath: path,
        targetRef: null,
        limit: 50,
      });
      if (token !== requestToken) return;
      records = rows;
    } catch (cause) {
      if (token !== requestToken) return;
      error = formatError(cause);
    } finally {
      if (token === requestToken) loading = false;
    }
  }

  $effect(() => {
    const path = repoPath;
    void refreshToken;
    if (!path) {
      records = [];
      return;
    }
    untrack(() => {
      void load(path);
    });
  });
</script>

<div class="space-y-1 pt-1" data-testid="worktrees-landed-commits-list">
  {#if error}
    <p class="text-micro text-danger px-1" role="alert">{error}</p>
  {:else if loading && records.length === 0}
    <p class="text-micro text-textMuted px-1">Loading landed commits…</p>
  {:else if records.length === 0}
    <p class="text-micro text-textMuted px-1">No landed commits recorded yet.</p>
  {:else}
    {#each records as row (row.id)}
      {@const badge = badgeInfo(row)}
      <div
        class="px-2 py-1.5 rounded-lg bg-surface/60 border border-border/35 flex flex-col gap-0.5"
        data-testid="landed-commit-row"
      >
        <div class="flex items-center justify-between gap-1.5 min-w-0">
          <span class="font-mono text-micro text-textPrimary truncate" title={row.target_ref}>
            {shortRef(row.target_ref)}
          </span>
          <span
            class="gp-chip shrink-0 whitespace-nowrap"
            data-tone={badge.tone}
            data-testid={row.reverted_by ? "landed-commit-reverted-badge" : "landed-commit-status-badge"}
          >
            {badge.label}
          </span>
        </div>
        <div class="font-mono text-micro text-textMuted truncate" title="{row.source_oid} -> {row.landed_oid}">
          {shortHash(row.source_oid, 7)} → {shortHash(row.landed_oid, 7)}
        </div>
      </div>
    {/each}
  {/if}
</div>
