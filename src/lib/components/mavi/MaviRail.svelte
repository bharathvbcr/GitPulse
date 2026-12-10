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
  import { reportFailure } from "../../stores/mutationOutcome";
  import { toastStore } from "../../stores/toastStore";
  import { pullRequestReads } from "../../github/pullRequestReads";
  import { maviGitHubCache, projectThreadGitStatus } from "../../mavi/gitStatus";
  import { maviStore } from "../../mavi/store.svelte";
  import { stepRailThreadKey } from "../../mavi/triageJump";
  import { STATUS_LABEL, STATUS_PRIORITY, statusTone, targetLabel, type ThreadRecord } from "../../mavi/threads";
  import { canRemoveThreadWorktree, removeOwnedThreadWorktree } from "../../mavi/worktreeCleanup";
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

  let groups = $derived.by(() => {
    const tokens = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
    const byTarget = new Map<string, { label: string; ssh: boolean; records: ThreadRecord[] }>();
    for (const record of maviStore.records) {
      const label = targetLabel(record.target);
      if (tokens.length > 0) {
        const statusText = STATUS_LABEL[maviStore.status(record)].toLowerCase();
        const haystack = `${record.title.toLowerCase()} ${label.toLowerCase()} ${statusText}`;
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
  let removeTargetRecord = $state<ThreadRecord | null>(null);
  let removeWorktreeChecked = $state(false);
  let removingThread = $state(false);

  async function remove(record: ThreadRecord) {
    if (canRemoveThreadWorktree(record)) {
      removeTargetRecord = record;
      removeWorktreeChecked = false;
      removeDialogOpen = true;
      return;
    }
    const summary = maviStore.summaryOf(record);
    const live = !!summary && summary.phase !== "ended";
    const ok = await askConfirm({
      title: "Remove this thread",
      message:
        `Removes “${record.title}” from Mavi's list` +
        (live ? " and ends its agent" : "") +
        ". Claude Code keeps the conversation's transcript" +
        (record.conversationId ? `, so it can still be resumed in a terminal with its id ${record.conversationId}.` : "."),
      confirmLabel: "Remove",
    });
    if (ok) maviStore.forget(record.key);
  }

  async function confirmRemoveDialog() {
    const record = removeTargetRecord;
    if (!record || removingThread) return;
    const shouldRemoveWorktree = removeWorktreeChecked && canRemoveThreadWorktree(record);
    if (!shouldRemoveWorktree) {
      removeDialogOpen = false;
      removeTargetRecord = null;
      maviStore.forget(record.key);
      return;
    }
    removingThread = true;
    try {
      const summary = maviStore.summaryOf(record);
      if (summary && summary.phase !== "ended") {
        await maviStore.stop(record.key);
        await maviStore.waitForEnd(record.key, 5000);
      }
      const removed = await removeOwnedThreadWorktree(record.worktree);
      if (!removed.ok) {
        if (removed.outcome) reportFailure(removed.outcome, "Couldn't remove the worktree");
        else toastStore.warning(removed.error);
        removeDialogOpen = false;
        removeTargetRecord = null;
        return;
      }
      removeDialogOpen = false;
      removeTargetRecord = null;
      maviStore.forget(record.key);
    } catch (e) {
      toastStore.warning(`Couldn't remove the thread: ${e instanceof Error ? e.message : String(e)}`);
    } finally {
      removingThread = false;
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
          {@const gitStatus = projectThreadGitStatus(record, $pullRequestReads, $maviGitHubCache, now)}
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
                  {#if gitStatus.branch}
                    <span class="mt-1 flex flex-wrap items-center gap-1 text-micro text-textMuted min-w-0" data-testid="mavi-rail-git">
                      <span class="inline-flex items-center gap-0.5 font-mono truncate max-w-28" title={`Branch: ${gitStatus.branch}`}>
                        <GitBranch size={10} class="shrink-0" aria-hidden="true" />
                        <span class="truncate">{gitStatus.branch}</span>
                      </span>
                      {#if gitStatus.pr}
                        <span
                          class="gp-chip font-mono tabular-nums"
                          data-tone={gitStatus.ciTone}
                          title={`${gitStatus.pr.is_draft ? "Draft PR" : "PR"} #${gitStatus.pr.number}: ${gitStatus.pr.title}`}
                        >
                          <GitPullRequest size={9} aria-hidden="true" />
                          <span>#{gitStatus.pr.number}</span>
                        </span>
                      {/if}
                      {#if gitStatus.ciLabel}
                        <span class="gp-chip" data-tone={gitStatus.ciTone}>{gitStatus.ciLabel}</span>
                      {:else if gitStatus.cacheState === "stale"}
                        <span class="text-textMuted">· stale</span>
                      {:else if gitStatus.cacheState === "unavailable"}
                        <span class="text-textMuted">· GH not loaded</span>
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

<Dialog
  bind:open={removeDialogOpen}
  size="md"
  title="Remove this thread"
  onclose={() => {
    if (!removingThread) removeTargetRecord = null;
  }}
>
  {#if removeTargetRecord}
    {@const live = !!maviStore.summaryOf(removeTargetRecord) && maviStore.summaryOf(removeTargetRecord)?.phase !== "ended"}
    <p class="text-xs text-textMuted leading-relaxed">
      Removes “{removeTargetRecord.title}” from Mavi's list{live ? " and ends its agent" : ""}. Claude Code keeps the conversation's transcript{removeTargetRecord.conversationId ? `, so it can still be resumed in a terminal with its id ${removeTargetRecord.conversationId}.` : "."}
    </p>
    {#if removeTargetRecord.worktree?.ownedByMavi}
      <div class="rounded-xl bg-background/50 px-3 py-2.5 mt-3" data-testid="mavi-rail-remove-worktree">
        <Checkbox
          label="Remove worktree"
          description={`Deletes Mavi's sibling worktree (${removeTargetRecord.worktree.branch}) if clean. Dirty worktrees are refused cleanly and keep this thread intact.`}
          checked={removeWorktreeChecked}
          disabled={removingThread}
          onchange={(next) => (removeWorktreeChecked = next)}
        />
      </div>
    {/if}
  {/if}
  {#snippet footer()}
    <button
      type="button"
      class="gp-btn"
      data-variant="ghost"
      disabled={removingThread}
      onclick={() => {
        removeDialogOpen = false;
        removeTargetRecord = null;
      }}
    >
      Cancel
    </button>
    <button
      type="button"
      class="gp-btn"
      data-variant="danger"
      data-testid="mavi-rail-remove-confirm"
      disabled={removingThread}
      onclick={() => void confirmRemoveDialog()}
    >
      <Trash2 size={12} aria-hidden="true" />
      <span>{removingThread ? "Removing…" : removeWorktreeChecked ? "Remove & delete worktree" : "Remove"}</span>
    </button>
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
