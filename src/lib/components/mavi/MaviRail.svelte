<script lang="ts">
  /**
   * Threads, grouped by where they run, each with one status. The most urgent
   * status sorts first within a group ("Needs you" above "Working" above
   * finished work not yet looked at), then the most recent.
   *
   * Each thread can be renamed in place (the pencil, or a double-click on its
   * title) and removed after a confirmation that says what removal ends.
   */
  import { tick } from "svelte";
  import { Columns2, GitBranch, GitPullRequest, Plus, Server, Laptop, Trash2, Pencil, Search, X, MessagesSquare } from "@lucide/svelte";
  import { askConfirm } from "../../stores/modalStore";
  import { toastStore } from "../../stores/toastStore";
  import { maviStore } from "../../mavi/store.svelte";
  import { maviGitStatus } from "../../mavi/gitStatus.svelte";
  import { threadRepoPath } from "../../mavi/gitStatus";
  import { stepRailThreadKey } from "../../mavi/triageJump";
  import {
    STATUS_LABEL,
    STATUS_PRIORITY,
    ownedMaviWorktreeOf,
    statusTone,
    targetLabel,
    type OwnedMaviWorktree,
    type ThreadRecord,
  } from "../../mavi/threads";
  import { formatAge } from "../../storage/format";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";
  import Dialog from "../Dialog.svelte";
  import Checkbox from "../Checkbox.svelte";

  let {
    onNew,
    onOpen,
    onOpenSplit,
  }: { onNew: () => void; onOpen: (key: string) => void; onOpenSplit?: (key: string) => void } = $props();

  // Relative ages only need re-rendering while the rail is on screen.
  let now = $state(Date.now());
  $effect(() => createAdaptiveTimer(() => (now = Date.now()), 30_000));

  let query = $state("");

  $effect(() => {
    const repos = new Set<string>();
    for (const record of maviStore.records) {
      const repo = threadRepoPath(record);
      if (repo) repos.add(repo);
    }
    if (repos.size > 0) maviGitStatus.ensureRepos(repos);
  });

  let groups = $derived.by(() => {
    const tokens = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
    const byTarget = new Map<string, { label: string; ssh: boolean; records: ThreadRecord[] }>();
    for (const record of maviStore.records) {
      const label = targetLabel(record.target);
      if (tokens.length > 0) {
        const statusText = STATUS_LABEL[maviStore.status(record)].toLowerCase();
        const branchText = record.branch?.toLowerCase() ?? "";
        const haystack = `${record.title.toLowerCase()} ${label.toLowerCase()} ${statusText} ${branchText}`;
        if (!tokens.every((token) => haystack.includes(token))) continue;
      }
      const key = `${record.target.kind}:${label}`;
      const group = byTarget.get(key) ?? { label, ssh: record.target.kind === "ssh", records: [] };
      group.records.push(record);
      byTarget.set(key, group);
    }
    // Each status once, not once per comparison.
    const rank = new Map(maviStore.records.map((r) => [r.key, STATUS_PRIORITY.indexOf(maviStore.status(r))]));
    for (const group of byTarget.values()) {
      group.records.sort((a, b) => rank.get(a.key)! - rank.get(b.key)! || b.lastActivityAt - a.lastActivityAt);
    }
    return [...byTarget.values()];
  });

  let renaming = $state<string | null>(null);
  let draftTitle = $state("");
  let renameField: HTMLInputElement | undefined = $state();
  let navEl: HTMLElement | undefined = $state();
  let focusedKey = $state<string | null>(null);
  const flatKeys = $derived(groups.flatMap((group) => group.records.map((r) => r.key)));

  function focusThreadButton(key: string | null) {
    if (!key || !navEl) return;
    focusedKey = key;
    const target = [...navEl.querySelectorAll<HTMLButtonElement>("[data-thread-key]")].find(
      (btn) => btn.dataset.threadKey === key,
    );
    target?.focus();
  }

  function handleRailKeydown(event: KeyboardEvent) {
    if (event.defaultPrevented || event.isComposing || renaming !== null) return;
    if (event.metaKey || event.ctrlKey || event.altKey) return;
    const target = event.target as HTMLElement | null;
    const isInput =
      target?.tagName === "INPUT" ||
      target?.tagName === "TEXTAREA" ||
      target?.tagName === "SELECT" ||
      target?.isContentEditable === true;

    const lower = event.key.toLowerCase();
    const isDown = event.key === "ArrowDown" || (!isInput && lower === "j");
    const isUp = event.key === "ArrowUp" || (!isInput && lower === "k");

    if (isDown || isUp) {
      if (flatKeys.length === 0) return;
      event.preventDefault();
      const nextKey = stepRailThreadKey(flatKeys, focusedKey ?? maviStore.openKey, isDown ? 1 : -1);
      focusThreadButton(nextKey);
      return;
    }

    if (event.key === "Enter" && !isInput) {
      const activeKey =
        (target?.closest?.("[data-thread-key]") as HTMLElement | null)?.dataset.threadKey ??
        focusedKey ??
        maviStore.openKey;
      if (activeKey && flatKeys.includes(activeKey)) {
        event.preventDefault();
        onOpen(activeKey);
      }
    }
  }

  async function startRename(record: ThreadRecord) {
    renaming = record.key;
    draftTitle = record.title;
    await tick();
    renameField?.select();
  }

  function finishRename(save: boolean) {
    if (renaming && save) maviStore.rename(renaming, draftTitle);
    renaming = null;
  }

  let removeDialogOpen = $state(false);
  let removeTarget = $state<{ record: ThreadRecord; owned: OwnedMaviWorktree; live: boolean } | null>(null);
  let removeWorktree = $state(false);
  let deleteBranch = $state(false);
  let removeBusy = $state(false);
  let removeError = $state<string | null>(null);
  let removeDirtyBlocked = $state(false);

  function closeRemoveDialog() {
    if (removeBusy) return;
    removeDialogOpen = false;
    removeTarget = null;
    removeError = null;
    removeDirtyBlocked = false;
  }

  async function remove(record: ThreadRecord) {
    const summary = maviStore.summaryOf(record);
    const live = !!summary && summary.phase !== "ended";
    const owned = ownedMaviWorktreeOf(record);
    if (owned) {
      removeTarget = { record, owned, live };
      removeWorktree = false;
      deleteBranch = Boolean(owned.branch?.startsWith("mavi/"));
      removeError = null;
      removeDirtyBlocked = false;
      removeDialogOpen = true;
      return;
    }
    const ok = await askConfirm({
      title: "Remove this thread",
      message:
        `Removes “${record.title}” from Mavi's list` +
        (live ? " and ends its agent" : "") +
        ". Claude Code keeps the conversation's transcript" +
        (record.conversationId ? `, so it can still be resumed in a terminal with its id ${record.conversationId}.` : "."),
      confirmLabel: "Remove",
    });
    if (ok) void maviStore.forget(record.key);
  }

  async function confirmRemove(mode: "default" | "force" | "keep-worktree") {
    const target = removeTarget;
    if (!target || removeBusy) return;
    removeBusy = true;
    removeError = null;
    try {
      const shouldRemoveWorktree = mode !== "keep-worktree" && removeWorktree;
      const result = await maviStore.forget(target.record.key, {
        removeWorktree: shouldRemoveWorktree,
        deleteBranch: shouldRemoveWorktree && deleteBranch,
        forceWorktree: mode === "force",
      });
      if (result.ok) {
        for (const notice of result.notices) toastStore.warning(notice);
        removeDialogOpen = false;
        removeTarget = null;
        removeDirtyBlocked = false;
        return;
      }
      removeError = result.error ?? "Couldn't remove the worktree; the thread was kept.";
      removeDirtyBlocked = Boolean(result.dirtyBlocked);
    } finally {
      removeBusy = false;
    }
  }

  function age(ms: number): string {
    void now;
    return ms ? formatAge(ms) : "";
  }
</script>

<!-- Justified: ArrowUp/ArrowDown and j/k rove between the thread buttons and
     Enter opens the focused one; the keys bubble here from native buttons and
     the nav is not a focus stop. -->
<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<nav
  bind:this={navEl}
  class="mavi-rail flex flex-col min-h-0 h-full"
  aria-label="Mavi threads"
  onkeydown={handleRailKeydown}
>
  <div class="mavi-rail-head flex items-center gap-2">
    <span class="text-xs font-medium text-textPrimary">Threads</span>
    {#if maviStore.records.length > 0}
      <span class="gp-chip" data-kind="count" data-tone="neutral">{maviStore.records.length}</span>
    {/if}
    <button class="gp-btn ml-auto" data-variant="primary" onclick={onNew} title="Start a new thread">
      <Plus size={12} aria-hidden="true" /> New
    </button>
  </div>
  {#if maviStore.records.length >= 6}
    <div class="mavi-rail-search">
      <div class="relative flex items-center">
        <Search size={12} class="mavi-search-icon text-faint pointer-events-none" aria-hidden="true" />
        <input
          type="text"
          bind:value={query}
          class="gp-field w-full pl-7 {query.length > 0 ? 'pr-7' : ''}"
          data-size="sm"
          placeholder="Filter threads…"
          aria-label="Filter threads"
        />
        {#if query.length > 0}
          <span class="mavi-search-clear">
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              aria-label="Clear thread filter"
              title="Clear filter"
              onclick={() => (query = "")}
            >
              <X size={11} aria-hidden="true" />
            </button>
          </span>
        {/if}
      </div>
    </div>
  {/if}
  <div class="flex-1 min-h-0 overflow-y-auto py-1">
    {#if maviStore.records.length === 0}
      <div class="flex flex-col items-center text-center px-4 py-8 gap-2">
        <span class="mavi-empty-badge flex items-center justify-center rounded-xl text-textMuted">
          <MessagesSquare size={16} aria-hidden="true" />
        </span>
        <p class="text-xs font-medium text-textPrimary">No threads yet</p>
        <p class="text-meta text-textMuted">A thread is one conversation with an agent in one repository or on one host.</p>
      </div>
    {:else if groups.length === 0}
      <div class="px-3 py-4 text-meta text-textMuted">
        <p>No threads match “{query.trim()}”.</p>
        <button class="gp-btn mt-1.5" data-variant="ghost" onclick={() => (query = "")}>Clear filter</button>
      </div>
    {/if}
    {#each groups as group (group.label + group.ssh)}
      <div class="mavi-group-label flex items-center gap-1.5 gp-label">
        {#if group.ssh}<Server size={11} aria-hidden="true" />{:else}<Laptop size={11} aria-hidden="true" />{/if}
        <span class="truncate" title={group.label}>{group.label}</span>
      </div>
      <ul>
        {#each group.records as record (record.key)}
          {@const status = maviStore.status(record)}
          {@const tone = statusTone(status)}
          {@const git = maviGitStatus.statusFor(record)}
          <li
            class="mavi-thread"
            class:mavi-thread-open={maviStore.openKey === record.key}
            class:mavi-thread-shown={maviStore.openKey !== record.key && !!maviStore.paneShowing(record.key)}
          >
            {#if renaming === record.key}
              <form
                class="mavi-thread-row rounded-lg flex items-center gap-2"
                onsubmit={(e) => {
                  e.preventDefault();
                  finishRename(true);
                }}
              >
                <input
                  bind:this={renameField}
                  bind:value={draftTitle}
                  class="gp-field w-full text-xs"
                  aria-label="Thread name"
                  maxlength="200"
                  onblur={() => finishRename(true)}
                  onkeydown={(e) => {
                    if (e.key === "Escape") {
                      e.preventDefault();
                      finishRename(false);
                    }
                  }}
                />
              </form>
            {:else}
              <button
                class="mavi-thread-row rounded-lg flex items-start gap-2 w-full text-left"
                data-thread-key={record.key}
                aria-current={maviStore.openKey === record.key ? "true" : undefined}
                onfocus={() => (focusedKey = record.key)}
                onclick={() => {
                  focusedKey = record.key;
                  onOpen(record.key);
                }}
                ondblclick={() => void startRename(record)}
              >
                <span class="mavi-dot mt-1.5" class:animate-pulse={tone === "accent"} data-tone={tone} aria-hidden="true"></span>
                <span class="min-w-0 flex-1">
                  <span class="block truncate text-xs text-textPrimary">{record.title}</span>
                  <span class="block text-micro" class:text-warn={tone === "warn"} class:text-danger={tone === "danger"} class:text-textMuted={tone !== "warn" && tone !== "danger"}>
                    {STATUS_LABEL[status]}{record.lastActivityAt ? ` · ${age(record.lastActivityAt)}` : ""}
                  </span>
                  {#if git.branch || git.pr || git.ci || git.degraded}
                    <span class="mt-0.5 flex flex-wrap items-center gap-1 text-micro text-textMuted min-w-0">
                      {#if git.branch}
                        <span class="inline-flex items-center gap-0.5 font-mono truncate max-w-32" title={`Branch: ${git.branch}`} data-testid="mavi-rail-branch">
                          <GitBranch size={9} class="shrink-0" aria-hidden="true" />
                          <span class="truncate">{git.branch}</span>
                        </span>
                      {/if}
                      {#if git.pr}
                        <span class="gp-chip font-mono" data-tone={git.pr.isDraft ? "neutral" : "accent"} title={`PR #${git.pr.number}: ${git.pr.title}`} data-testid="mavi-rail-pr">
                          <GitPullRequest size={9} aria-hidden="true" />
                          <span>#{git.pr.number}</span>
                        </span>
                      {/if}
                      {#if git.ci}
                        <span class="gp-chip" data-tone={git.ci.tone} data-ci-outcome={git.ci.outcome} title={`${git.ci.workflowName}: ${git.ci.label}`} data-testid="mavi-rail-ci">
                          {git.ci.shortLabel}
                        </span>
                      {:else if git.degraded}
                        <span class="gp-chip" data-tone="warn" data-github-degraded={git.degraded.kind} title={git.degraded.detail} data-testid="mavi-rail-github-degraded">
                          {git.degraded.label}
                        </span>
                      {/if}
                    </span>
                  {/if}
                </span>
              </button>
              <span class="mavi-thread-actions rounded-full flex items-center gap-0.5">
                {#if onOpenSplit}
                  <button
                    class="gp-icon-btn"
                    data-size="sm"
                    aria-label="Open {record.title} in a split pane"
                    title="Open beside the current conversation"
                    onclick={() => onOpenSplit(record.key)}
                  >
                    <Columns2 size={11} aria-hidden="true" />
                  </button>
                {/if}
                <button
                  class="gp-icon-btn"
                  data-size="sm"
                  aria-label="Rename {record.title}"
                  title="Rename"
                  onclick={() => void startRename(record)}
                >
                  <Pencil size={11} aria-hidden="true" />
                </button>
                <button
                  class="gp-icon-btn"
                  data-size="sm"
                  aria-label="Remove {record.title} from the list"
                  title="Remove from the list (ends its agent)"
                  onclick={() => void remove(record)}
                >
                  <Trash2 size={11} aria-hidden="true" />
                </button>
              </span>
            {/if}
          </li>
        {/each}
      </ul>
    {/each}
  </div>
</nav>

<Dialog bind:open={removeDialogOpen} size="md" title="Remove this thread" onclose={closeRemoveDialog}>
  {#if removeTarget}
    <p class="text-xs font-medium text-textPrimary truncate mb-2" title={removeTarget.record.title}>
      {removeTarget.record.title}
    </p>
    <p class="text-xs text-textMuted leading-relaxed">
      Removes “{removeTarget.record.title}” from Mavi's list{removeTarget.live ? " and ends its agent" : ""}.
      Claude Code keeps the conversation's transcript{removeTarget.record.conversationId
        ? `, so it can still be resumed in a terminal with its id ${removeTarget.record.conversationId}.`
        : "."}
    </p>

    <div class="rounded-xl bg-background/50 px-3 py-2.5 flex flex-col gap-2 mt-3" data-testid="mavi-rail-worktree-cleanup">
      <Checkbox
        label="Also remove Mavi worktree"
        description={`Deletes the clean sibling worktree at ${removeTarget.owned.worktreePath}. Uncommitted files block removal unless force-confirmed.`}
        checked={removeWorktree}
        disabled={removeBusy}
        onchange={(next) => {
          removeWorktree = next;
          removeError = null;
          removeDirtyBlocked = false;
        }}
      />
      {#if removeWorktree && removeTarget.owned.branch?.startsWith("mavi/")}
        <div class="pl-5">
          <Checkbox
            label={`Delete local branch ${removeTarget.owned.branch}`}
            description="Only deletes the branch if Git considers it merged."
            checked={deleteBranch}
            disabled={removeBusy}
            onchange={(next) => (deleteBranch = next)}
          />
        </div>
      {/if}
    </div>

    {#if removeError}
      <div class="gp-notice text-meta mx-0 mt-3" data-tone={removeDirtyBlocked ? "warn" : "danger"} role="alert" data-testid="mavi-rail-remove-error">
        <p>{removeError}</p>
        {#if removeDirtyBlocked}
          <p class="mt-1">
            The thread and worktree were preserved. You can cancel, remove only the thread while keeping the worktree, or force-remove the worktree to discard uncommitted files.
          </p>
        {/if}
      </div>
    {/if}
  {/if}

  {#snippet footer()}
    <button type="button" class="gp-btn" data-variant="ghost" disabled={removeBusy} onclick={closeRemoveDialog}>
      Cancel
    </button>
    {#if removeDirtyBlocked}
      <button
        type="button"
        class="gp-btn"
        data-variant="secondary"
        data-testid="mavi-rail-keep-worktree-btn"
        disabled={removeBusy}
        onclick={() => void confirmRemove("keep-worktree")}
      >
        Keep worktree &amp; remove thread
      </button>
      <button
        type="button"
        class="gp-btn"
        data-variant="danger"
        data-testid="mavi-rail-force-remove-btn"
        disabled={removeBusy}
        onclick={() => void confirmRemove("force")}
      >
        Force remove worktree
      </button>
    {:else}
      <button
        type="button"
        class="gp-btn"
        data-variant={removeWorktree ? "danger" : "primary"}
        data-testid="mavi-rail-remove-confirm"
        disabled={removeBusy}
        onclick={() => void confirmRemove("default")}
      >
        {removeWorktree ? "Remove thread & worktree" : "Remove"}
      </button>
    {/if}
  {/snippet}
</Dialog>

<style>
  .mavi-rail {
    border-right: 1px solid var(--gp-edge-soft);
  }
  .mavi-rail-head {
    min-height: 44px;
    padding: 6px 10px 6px 12px;
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-empty-badge {
    width: 32px;
    height: 32px;
    background: rgb(var(--c-surface) / 0.9);
    border: 1px solid var(--gp-edge-soft);
  }
  .mavi-rail-search {
    padding: 8px 10px 4px;
  }
  .mavi-rail-search :global(.mavi-search-icon) {
    position: absolute;
    left: 9px;
  }
  .mavi-search-clear {
    position: absolute;
    right: 2px;
  }
  .mavi-group-label {
    padding: 10px 12px 4px;
  }
  .mavi-thread {
    position: relative;
    margin: 2px 6px;
  }
  .mavi-thread-row {
    padding: 8px 10px;
    transition: background-color var(--gp-dur-instant) var(--gp-ease-effect);
  }
  .mavi-thread-row:hover,
  .mavi-thread-open .mavi-thread-row {
    background: rgb(var(--c-surface-hover) / 0.65);
  }
  .mavi-thread-open .mavi-thread-row {
    box-shadow: inset 2px 0 0 rgb(var(--c-accent));
  }
  /* On screen in another pane: marked, but not as the one the rail acts on. */
  .mavi-thread-shown .mavi-thread-row {
    box-shadow: inset 2px 0 0 rgb(var(--c-accent) / 0.35);
  }
  .mavi-thread-actions {
    position: absolute;
    right: 6px;
    top: 50%;
    transform: translateY(-50%);
    padding: 1px 2px;
    background: rgb(var(--c-surface) / 0.9);
    border: 1px solid var(--gp-edge-soft);
    opacity: 0;
    pointer-events: none;
    transition: opacity var(--gp-dur-fast) var(--gp-ease-effect);
  }
  .mavi-thread:hover .mavi-thread-actions,
  .mavi-thread:focus-within .mavi-thread-actions {
    opacity: 1;
    pointer-events: auto;
  }
  .mavi-dot {
    flex: 0 0 auto;
    width: 7px;
    height: 7px;
    border-radius: var(--gp-r-full);
    background: rgb(var(--c-text-faint));
  }
  .mavi-dot[data-tone="warn"] {
    background: rgb(var(--c-warn));
    box-shadow: 0 0 0 3px rgb(var(--c-warn) / 0.2);
  }
  .mavi-dot[data-tone="accent"] {
    background: rgb(var(--c-accent));
  }
  .mavi-dot[data-tone="danger"] {
    background: rgb(var(--c-danger));
  }
  .mavi-dot[data-tone="ok"] {
    background: rgb(var(--c-ok));
  }
</style>
