<script lang="ts" module>
  import type { ImportedMcpEntry, ImportedRepoEntry } from "../../settings/platformOps";
  import { copyText } from "../../desktop/clipboard";
  import { listWorkspaces, type WorkspaceCard } from "../../workbench/client";
  import {
    importTabGroups,
    tabGroups,
    type ImportReport,
    type TabGroupPlan,
  } from "../../workbench/workspaceImport";

  export interface MergedImportedRepo {
    /** Normalized path used as the unique Svelte list key and selection identifier. */
    key: string;
    path: string;
    name: string;
    sources: string[];
    group: string | null;
    exists: boolean;
  }

  /**
   * Normalizes a discovered repository path for cross-tool deduplication.
   * Strips trailing path separators while preserving root `/` and Windows drive roots (`C:\`).
   */
  export function normalizeImportRepoPath(rawPath: string): string {
    const trimmed = rawPath.trim();
    if (!trimmed) return "";
    if (/^[a-zA-Z]:[\\/]+$/.test(trimmed)) {
      return trimmed.slice(0, 3);
    }
    const stripped = trimmed.replace(/[\\/]+$/, "");
    return stripped || (trimmed.startsWith("/") ? "/" : trimmed);
  }

  /**
   * Groups discovered repositories by normalized path so multi-source scans
   * never emit duplicate Svelte `{#each}` keys, while merging tool badges
   * and preserving the first non-empty workspace group.
   */
  export function deduplicateImportedRepos(
    repositories: readonly ImportedRepoEntry[],
  ): MergedImportedRepo[] {
    const byKey = new Map<string, MergedImportedRepo>();
    for (const repo of repositories) {
      const key = normalizeImportRepoPath(repo.path);
      if (!key) continue;
      const trimmedGroup = repo.group?.trim() || null;
      const existing = byKey.get(key);
      if (existing) {
        if (repo.source && !existing.sources.includes(repo.source)) {
          existing.sources.push(repo.source);
        }
        if (!existing.group && trimmedGroup) {
          existing.group = trimmedGroup;
        }
        if (!existing.name.trim() && repo.name.trim()) {
          existing.name = repo.name.trim();
        }
        existing.exists = existing.exists || repo.exists;
      } else {
        byKey.set(key, {
          key,
          path: repo.path,
          name: repo.name,
          sources: repo.source ? [repo.source] : [],
          group: trimmedGroup,
          exists: repo.exists,
        });
      }
    }
    return [...byKey.values()];
  }

  /** Formats a single MCP server definition in the standard `mcpServers` JSON shape. */
  export function formatMcpServerJson(mcp: ImportedMcpEntry): string {
    return `${JSON.stringify(
      {
        mcpServers: {
          [mcp.name]: {
            command: mcp.command,
            args: mcp.args,
          },
        },
      },
      null,
      2,
    )}\n`;
  }

  /**
   * Formats all discovered MCP servers into one `mcpServers` JSON object.
   * Duplicate server names are suffixed with `-${source}` (and a numeric suffix
   * if even `${name}-${source}` collides) so no server overwrites another.
   */
  export function formatAllMcpServersJson(servers: readonly ImportedMcpEntry[]): string {
    const nameCounts = new Map<string, number>();
    for (const mcp of servers) {
      nameCounts.set(mcp.name, (nameCounts.get(mcp.name) ?? 0) + 1);
    }
    const mcpServers: Record<string, { command: string; args: string[] }> = {};
    for (const mcp of servers) {
      const baseKey =
        (nameCounts.get(mcp.name) ?? 0) > 1 && mcp.source
          ? `${mcp.name}-${mcp.source}`
          : mcp.name;
      let key = baseKey;
      let suffix = 2;
      while (Object.prototype.hasOwnProperty.call(mcpServers, key)) {
        key = `${baseKey}-${suffix++}`;
      }
      mcpServers[key] = {
        command: mcp.command,
        args: mcp.args,
      };
    }
    return `${JSON.stringify({ mcpServers }, null, 2)}\n`;
  }

  export type OpenImportedRepoFn = (
    path: string,
    extras?: { group?: string; activate?: boolean },
  ) => Promise<boolean | void>;

  /**
   * Opens one or more existing discovered repositories while preserving each
   * row's group. For bulk opens, passes `activate: false` for every repository
   * except the last so only the final tab takes focus.
   */
  export async function openImportedRepos(
    repos: readonly Pick<MergedImportedRepo, "key" | "path" | "group" | "exists">[],
    openRepoFn: OpenImportedRepoFn,
  ): Promise<string[]> {
    const valid = repos.filter((repo) => repo.exists);
    const openedKeys: string[] = [];
    for (let i = 0; i < valid.length; i++) {
      const repo = valid[i];
      const isLast = i === valid.length - 1;
      const extras: { group?: string; activate?: boolean } = {
        group: repo.group ?? undefined,
      };
      if (!isLast) {
        extras.activate = false;
      }
      const opened = await openRepoFn(repo.path, extras);
      if (opened !== false) {
        openedKeys.push(repo.key);
      }
    }
    return openedKeys;
  }

  /**
   * Builds tab-group import plans from discovered existing repositories, reads
   * every existing workspace page, and imports missing groups as durable workspaces.
   */
  export async function importDiscoveredGroups(
    repos: readonly Pick<MergedImportedRepo, "path" | "group" | "exists">[],
    deps: {
      listWorkspacesFn?: typeof listWorkspaces;
      importTabGroupsFn?: typeof importTabGroups;
      maxPages?: number;
    } = {},
  ): Promise<ImportReport> {
    const plans: TabGroupPlan[] = tabGroups(repos.filter((repo) => repo.exists && repo.group));
    if (plans.length === 0) {
      return { created: [], skipped: [], failed: [] };
    }
    const listFn = deps.listWorkspacesFn ?? listWorkspaces;
    const importFn = deps.importTabGroupsFn ?? importTabGroups;
    const maxPages = deps.maxPages ?? 50;
    const existing: Pick<WorkspaceCard, "name" | "position">[] = [];
    let cursor: string | undefined;
    for (let page = 0; page < maxPages; page++) {
      const result = await listFn(cursor);
      existing.push(...result.items);
      if (!result.next_cursor) {
        cursor = undefined;
        break;
      }
      cursor = result.next_cursor;
    }
    if (cursor) {
      throw new Error(
        "Not every workspace could be read, so the import could not tell which groups already have one.",
      );
    }
    return importFn(plans, existing);
  }

  /**
   * Writes text to the clipboard, propagating clipboard API errors so callers
   * can surface them via `formatError`, and falling back to `copyText` when
   * `navigator.clipboard` is unavailable.
   */
  export async function writeClipboardText(
    text: string,
    deps: {
      clipboard?: { writeText(value: string): Promise<void> } | null;
      fallbackCopy?: typeof copyText;
    } = {},
  ): Promise<void> {
    const clipboard =
      deps.clipboard !== undefined
        ? deps.clipboard
        : typeof navigator !== "undefined"
          ? navigator.clipboard
          : null;
    if (clipboard?.writeText) {
      await clipboard.writeText(text);
      return;
    }
    const fallback = deps.fallbackCopy ?? copyText;
    const ok = await fallback(text, { clipboard: null });
    if (!ok) {
      throw new Error("Clipboard is unavailable in this environment.");
    }
  }
</script>

<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import { Check, Copy, FolderGit2, Plug, RefreshCw, X } from "@lucide/svelte";
  import {
    previewWorkspaceImport,
    type WorkspaceImportPreview,
  } from "../../settings/platformOps";
  import { repoStore } from "../../stores/repoStore";
  import { importSummary } from "../../workbench/workspaceImport";
  import { LAYERS } from "../../ui/layers";
  import { trapFocus } from "../../ui/focusTrap";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../../ui/transitions";
  import { formatError } from "../../ui/formatError";
  import Checkbox from "../Checkbox.svelte";

  let {
    isOpen = false,
    onClose,
    initialPreview = null,
  }: {
    isOpen?: boolean;
    onClose?: () => void;
    initialPreview?: WorkspaceImportPreview | null;
  } = $props();

  let sourceKind = $state("");
  let customPath = $state("");
  let loading = $state(false);
  let error = $state<string | null>(null);
  let actionError = $state<string | null>(null);
  let importNotice = $state<{ tone: "ok" | "info"; text: string } | null>(null);
  let scannedPreview = $state<WorkspaceImportPreview | null>(null);
  const preview = $derived(scannedPreview ?? initialPreview);
  let selectedPaths = $state<Set<string>>(new Set());
  let openedPaths = $state<Set<string>>(new Set());
  let openingBulk = $state(false);
  let importingWorkspaces = $state(false);
  let copiedKey = $state<string | null>(null);
  let copyTimer: ReturnType<typeof setTimeout> | null = null;

  const mergedRepos = $derived(preview ? deduplicateImportedRepos(preview.repositories) : []);
  const selectedRepos = $derived(
    mergedRepos.filter((repo) => repo.exists && selectedPaths.has(repo.key)),
  );
  const importableGroups = $derived(
    tabGroups(mergedRepos.filter((repo) => repo.exists && repo.group)),
  );

  async function scan() {
    loading = true;
    error = null;
    actionError = null;
    importNotice = null;
    try {
      scannedPreview = await previewWorkspaceImport(sourceKind || null, customPath || null);
      selectedPaths = new Set();
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    if (isOpen && !preview && !loading) void scan();
  });

  $effect(() => {
    return () => {
      if (copyTimer) {
        clearTimeout(copyTimer);
        copyTimer = null;
      }
    };
  });

  function toggleRepoSelection(key: string, checked: boolean) {
    const next = new Set(selectedPaths);
    if (checked) {
      next.add(key);
    } else {
      next.delete(key);
    }
    selectedPaths = next;
  }

  function markOpened(keys: readonly string[]) {
    if (keys.length === 0) return;
    const next = new Set(openedPaths);
    for (const key of keys) {
      next.add(key);
    }
    openedPaths = next;
  }

  async function openImportedRepo(repo: MergedImportedRepo) {
    if (!repo.exists || openingBulk) return;
    actionError = null;
    try {
      const opened = await openImportedRepos([repo], (path, extras) =>
        repoStore.openRepo(path, extras),
      );
      markOpened(opened);
    } catch (err) {
      actionError = formatError(err);
    }
  }

  async function openSelectedRepos() {
    if (selectedRepos.length === 0 || openingBulk) return;
    openingBulk = true;
    actionError = null;
    try {
      const opened = await openImportedRepos(selectedRepos, (path, extras) =>
        repoStore.openRepo(path, extras),
      );
      markOpened(opened);
    } catch (err) {
      actionError = formatError(err);
    } finally {
      openingBulk = false;
    }
  }

  async function importGroupsAsWorkspaces() {
    if (importingWorkspaces || importableGroups.length === 0) return;
    importingWorkspaces = true;
    actionError = null;
    importNotice = null;
    try {
      const report = await importDiscoveredGroups(mergedRepos);
      const summary = importSummary(report);
      if (report.failed.length > 0) {
        actionError = `${summary} ${report.failed.map((entry) => `${entry.name}: ${entry.error}`).join(" ")}`;
      }
      if (report.created.length > 0 || report.skipped.length > 0 || report.failed.length === 0) {
        importNotice = {
          tone: report.created.length > 0 ? "ok" : "info",
          text: summary,
        };
      }
    } catch (err) {
      actionError = formatError(err);
    } finally {
      importingWorkspaces = false;
    }
  }

  async function copyMcpSnippet(key: string, json: string) {
    actionError = null;
    try {
      await writeClipboardText(json);
      copiedKey = key;
      if (copyTimer) clearTimeout(copyTimer);
      copyTimer = setTimeout(() => {
        copiedKey = null;
        copyTimer = null;
      }, 1500);
    } catch (err) {
      actionError = formatError(err);
    }
  }
</script>

{#if isOpen}
  <div
    class="gp-scrim bg-black/50 flex items-center justify-center p-4 gp-gpu"
    style:z-index={LAYERS.MODAL}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
  >
    <div
      use:trapFocus
      role="dialog"
      aria-modal="true"
      aria-labelledby="workspace-importer-title"
      class="gp-card w-full max-w-3xl max-h-[82vh] flex flex-col bg-surface shadow-float overflow-hidden"
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      data-testid="workspace-import-modal"
    >
      <header class="flex items-center justify-between gap-2 px-4 py-3 bg-background/40">
        <h2 id="workspace-importer-title" class="text-sm font-semibold text-textPrimary">
          Import from Cursor / VS Code / GitKraken
        </h2>
        <button type="button" class="gp-icon-btn" aria-label="Close" onclick={onClose}>
          <X size={14} />
        </button>
      </header>
      <div class="flex-1 overflow-y-auto p-4 flex flex-col gap-3">
        <div class="flex items-center gap-2 flex-wrap">
          <select class="gp-select" bind:value={sourceKind} aria-label="Import source">
            <option value="">All sources</option>
            <option value="cursor">Cursor</option>
            <option value="vscode">VS Code (.code-workspace)</option>
            <option value="gitkraken">GitKraken</option>
            <option value="claude">Claude Code MCP</option>
            <option value="codex">Codex MCP</option>
          </select>
          <input
            type="text"
            class="gp-field flex-1"
            placeholder="Optional .code-workspace or config path"
            bind:value={customPath}
            aria-label="Custom workspace file path"
          />
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={loading}
            onclick={() => void scan()}
            data-testid="workspace-import-scan-btn"
          >
            <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
            <span>Preview</span>
          </button>
        </div>

        {#if error}
          <div class="gp-notice text-meta" data-tone="danger" role="alert">{error}</div>
        {:else if preview}
          {#if preview.warnings.length > 0}
            <div class="gp-notice text-micro" data-tone="warn">
              {preview.warnings.join(" · ")}
            </div>
          {/if}
          {#if actionError}
            <div class="gp-notice text-meta" data-tone="danger" role="alert" data-testid="workspace-import-action-error">
              {actionError}
            </div>
          {/if}
          {#if importNotice}
            <div
              class="gp-notice text-meta"
              data-tone={importNotice.tone}
              role="status"
              data-testid="workspace-import-status"
            >
              {importNotice.text}
            </div>
          {/if}
          <div class="text-micro text-textMuted font-mono truncate">
            Scanned: {preview.scanned_sources.join(", ") || "default locations"}
          </div>

          <div class="flex flex-col gap-1.5">
            <div class="flex items-center justify-between gap-2 flex-wrap">
              <h3 class="gp-label">Discovered Repositories ({mergedRepos.length})</h3>
              {#if mergedRepos.length > 0}
                <div class="flex items-center gap-1.5 flex-wrap">
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    disabled={selectedRepos.length === 0 || openingBulk}
                    onclick={() => void openSelectedRepos()}
                    data-testid="open-selected-repos-btn"
                  >
                    {selectedRepos.length > 0
                      ? `Open selected (${selectedRepos.length})`
                      : "Open selected"}
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={importableGroups.length === 0 || importingWorkspaces}
                    onclick={() => void importGroupsAsWorkspaces()}
                    data-testid="import-groups-workspaces-btn"
                  >
                    Import groups as workspaces
                  </button>
                </div>
              {/if}
            </div>
            {#if mergedRepos.length === 0}
              <p class="text-meta text-textMuted">No repositories discovered.</p>
            {:else}
              <ul class="flex flex-col gap-1 max-h-52 overflow-y-auto">
                {#each mergedRepos as entry (entry.key)}
                  {@const isOpened = openedPaths.has(entry.key)}
                  <li
                    class="gp-card p-2 flex items-center justify-between gap-2 bg-background/40"
                    data-testid="imported-repo-row"
                  >
                    <div class="flex items-center gap-2 min-w-0 flex-1">
                      <Checkbox
                        checked={selectedPaths.has(entry.key)}
                        disabled={!entry.exists}
                        ariaLabel={`Select ${entry.name}`}
                        testId="imported-repository-checkbox"
                        onchange={(next) => toggleRepoSelection(entry.key, next)}
                      />
                      <div class="min-w-0 flex-1">
                        <div class="text-xs font-medium text-textPrimary flex items-center gap-1.5 flex-wrap">
                          <FolderGit2 size={12} class="text-accent shrink-0" />
                          <span class="truncate">{entry.name}</span>
                          {#each entry.sources as source (source)}
                            <span class="gp-chip" data-tone="neutral" data-size="inline">{source}</span>
                          {/each}
                          {#if entry.group}
                            <span
                              class="gp-chip"
                              data-tone="accent"
                              data-size="inline"
                              data-testid="imported-repo-group"
                            >
                              {entry.group}
                            </span>
                          {/if}
                        </div>
                        <div class="text-micro text-textMuted font-mono truncate">{entry.path}</div>
                      </div>
                    </div>
                    <button
                      type="button"
                      class="gp-btn shrink-0"
                      data-size="sm"
                      disabled={!entry.exists || isOpened || openingBulk}
                      onclick={() => void openImportedRepo(entry)}
                      data-testid="imported-repo-open-btn"
                    >
                      {!entry.exists ? "Missing" : isOpened ? "Opened" : "Open"}
                    </button>
                  </li>
                {/each}
              </ul>
            {/if}
          </div>

          <div class="flex flex-col gap-1.5">
            <div class="flex items-center justify-between gap-2 flex-wrap">
              <h3 class="gp-label">Discovered MCP Servers ({preview.mcp_servers.length})</h3>
              {#if preview.mcp_servers.length > 0}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  onclick={() =>
                    void copyMcpSnippet("__all__", formatAllMcpServersJson(preview!.mcp_servers))}
                  data-testid="copy-all-mcp-json-btn"
                >
                  {#if copiedKey === "__all__"}
                    <Check size={11} />
                    <span>Copied</span>
                  {:else}
                    <Copy size={11} />
                    <span>Copy all MCP JSON</span>
                  {/if}
                </button>
              {/if}
            </div>
            {#if preview.mcp_servers.length === 0}
              <p class="text-meta text-textMuted">No MCP server definitions discovered.</p>
            {:else}
              <ul class="flex flex-col gap-1 max-h-44 overflow-y-auto">
                {#each preview.mcp_servers as mcp, idx (`${mcp.source}:${mcp.name}:${mcp.command}:${idx}`)}
                  {@const mcpKey = `${mcp.source}:${mcp.name}:${mcp.command}:${idx}`}
                  <li
                    class="gp-card p-2 flex items-center justify-between gap-2 bg-background/40"
                    data-testid="imported-mcp-row"
                  >
                    <div class="min-w-0 flex-1">
                      <div class="text-xs font-medium text-textPrimary flex items-center gap-1.5 flex-wrap">
                        <Plug size={12} class="text-accent shrink-0" />
                        <span class="truncate">{mcp.name}</span>
                        <span class="gp-chip" data-tone="neutral" data-size="inline">{mcp.source}</span>
                      </div>
                      <div class="text-micro text-textMuted font-mono truncate">
                        {mcp.command} {mcp.args.join(" ")}
                      </div>
                    </div>
                    <button
                      type="button"
                      class="gp-btn shrink-0"
                      data-size="sm"
                      onclick={() => void copyMcpSnippet(mcpKey, formatMcpServerJson(mcp))}
                      data-testid="copy-mcp-json-btn"
                    >
                      {#if copiedKey === mcpKey}
                        <Check size={11} />
                        <span>Copied</span>
                      {:else}
                        <Copy size={11} />
                        <span>Copy JSON</span>
                      {/if}
                    </button>
                  </li>
                {/each}
              </ul>
            {/if}
          </div>
        {/if}
      </div>
    </div>
  </div>
{/if}
