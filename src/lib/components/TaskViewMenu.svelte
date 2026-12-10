<script lang="ts">
  /**
   * The Tasks board's "View" popover: density, card order, grouping, which
   * columns are on screen and which chips a card carries.
   *
   * Follows the Fleet grid's Columns menu deliberately — same `gp-menu` shell,
   * same `role="switch"` rows, same "Show all" escape hatch — because these
   * are the same kind of choice and a reader should not have to learn two.
   */
  import { Settings2, Square, SquareCheck, X } from "@lucide/svelte";
  import { interfaceStore } from "../stores/interfaceStore";
  import { portal } from "../dom/portal";
  import { popover, restoreFocusTo, popoverExit } from "../ui/popover";
  import { LAYERS } from "../ui/layers";
  import { STATUSES, STATUS_LABELS } from "../workbench/vocabulary";
  import { TASK_CARD_FIELDS, TASK_CARD_FIELD_LABELS, canHideStatus } from "../ui/taskView";
  import { MAX_VIEW_NAME, MAX_WIP_LIMIT, SWIMLANES, SWIMLANE_LABELS, TASK_ORDERS, TASK_ORDER_LABELS, boardPrefs, effectiveSwimlane, sameSnapshot, sanitizeWipLimit, type SavedTaskView, type TaskViewSnapshot } from "../ui/taskBoardViews";
  import { newID } from "../workbench/client";

  let { disabled = false, board, boardName, current, onApply }: {
    disabled?: boolean;
    /** `boardKey` of the board on screen: limits and saved views belong to one board, not to every board. */
    board: string;
    boardName: string;
    /** What the board is showing now, which Save stores. */
    current?: TaskViewSnapshot;
    onApply?: (view: SavedTaskView) => void;
  } = $props();
  const prefs = $derived(boardPrefs($interfaceStore.taskBoards, board));
  const limits = $derived(prefs.wip);
  const views = $derived(prefs.views);
  const showing = $derived(current ? views.find((view) => sameSnapshot(view, current)) ?? null : null);
  const lane = $derived($interfaceStore.taskSwimlane);
  const order = $derived($interfaceStore.taskOrder);
  const laneIgnored = $derived(lane !== "none" && effectiveSwimlane($interfaceStore.taskLayout, lane) === "none");

  let open = $state(false);
  let name = $state("");
  let message = $state("");
  let failed = $state(false);
  let toggleEl: HTMLButtonElement | undefined = $state();

  // A different board's draft name and message must not carry over.
  $effect(() => { board; name = ""; message = ""; failed = false; });

  const hidden = $derived(new Set($interfaceStore.taskHiddenColumns));
  const fields = $derived(new Set($interfaceStore.taskCardFields));
  const compact = $derived($interfaceStore.taskDensity === "compact");
  // Layout is not listed here: the header segmented control owns it. It still
  // counts as customization, so "Reset board view" can put it back.
  const customized = $derived(
    hidden.size > 0 ||
      compact ||
      fields.size !== TASK_CARD_FIELDS.length ||
      $interfaceStore.taskLayout !== "board" ||
      lane !== "none" ||
      order !== "priority",
  );

  function save(event: SubmitEvent) {
    event.preventDefault();
    if (!current) return;
    const result = interfaceStore.saveTaskView(board, name, current, newID);
    failed = !result.ok;
    if (!result.ok) { message = result.reason; return; }
    message = result.replaced ? `Updated “${result.view.name}”.` : `Saved “${result.view.name}”.`;
    name = "";
  }
  function apply(view: SavedTaskView) {
    onApply?.(view);
    failed = false;
    message = `Showing “${view.name}”.`;
  }
  function remove(view: SavedTaskView) {
    interfaceStore.deleteTaskView(board, view.id);
    failed = false;
    message = `Deleted “${view.name}”.`;
  }

  /**
   * Placed and dismissed by the shared popover owner: portaled to the body
   * (the board's `.gp-pane` is paint-contained and would clip an `absolute`
   * panel at its edge), anchored under its trigger, right-aligned, and
   * clamped to the window. The panel grows and shrinks with the saved views,
   * columns and chips it lists, so a count of what is shown re-places it.
   *
   * Escape bubbles rather than capturing — nothing behind the board menu also
   * closes on Escape, so there is nothing to stop propagation from.
   */
  const dismissal = $derived({
    anchor: { kind: "element" as const, element: toggleEl, gap: 4, align: "end" as const },
    inset: 8,
    revision: `${views.length}|${message}|${hidden.size}|${fields.size}|${lane}|${order}`,
    dismiss: { inside: "[data-task-view-menu]", escape: "bubble" as const, resize: true },
    onDismiss: (reason: string) => {
      open = false;
      // Only Escape hands focus back. A pointer dismissal means the reader is
      // already somewhere else, and pulling focus to the trigger would take
      // them off whatever they just clicked.
      if (reason === "escape") restoreFocusTo(toggleEl);
    },
  });
</script>

<div class="relative" data-task-view-menu>
  <button
    type="button"
    class="gp-btn"
    data-task-view-toggle
    bind:this={toggleEl}
    aria-expanded={open}
    aria-haspopup="true"
    {disabled}
    onclick={() => { open = !open; }}
    title="Saved views, card density, ordering, grouping, visible columns and card fields."
  >
    <Settings2 size={12} />
    <span>{showing ? showing.name : "View"}</span>
    <span class="tabular-nums text-textMuted">{STATUSES.length - hidden.size}/{STATUSES.length}</span>
  </button>
  {#if open}
    <div
      use:portal={"body"}
      use:popover={dismissal} out:popoverExit
      data-task-view-menu
      class="view-panel fixed gp-menu gp-pop p-2 w-64 flex flex-col gap-0.5"
      style="z-index: {LAYERS.MENU}"
      role="group"
      aria-label="Board view"
      data-testid="task-view-menu"
    >
      {#if current && onApply}
        <section class="saved-section" aria-label={`Saved views for ${boardName}`} data-testid="task-saved-views">
          <p class="gp-label px-1.5 pb-1">Views on {boardName}</p>
          {#if views.length === 0}<p class="note">None yet. Arrange the board, then save it here by name.</p>{/if}
          {#each views as view (view.id)}
            <div class="view-row" data-task-view={view.id}>
              <button type="button" class="apply" aria-pressed={showing?.id === view.id} onclick={() => apply(view)}>{view.name}</button>
              <button type="button" class="gp-icon-btn" aria-label={`Delete view ${view.name}`} onclick={() => remove(view)}><X size={11} /></button>
            </div>
          {/each}
          <form class="save" onsubmit={save}>
            <input class="gp-field" data-size="sm" aria-label="View name" placeholder="Name this view" maxlength={MAX_VIEW_NAME} bind:value={name} />
            <button type="submit" class="gp-btn">Save</button>
          </form>
          {#if message}<p class="note" role="status" class:failed>{message}</p>{/if}
        </section>
        <div class="gp-menu-sep" role="separator"></div>
      {/if}
      <button
        type="button"
        class="row"
        role="switch"
        aria-checked={compact}
        onclick={() => interfaceStore.setTaskDensity(compact ? "comfortable" : "compact")}
      >
        {@render mark(compact)}<span class="flex-1 text-textPrimary">Compact cards</span>
      </button>

      <p class="gp-label px-1.5 pt-2 pb-1" id="task-order-label">Order</p>
      <div role="radiogroup" aria-labelledby="task-order-label" class="flex flex-col gap-0.5">
        {#each TASK_ORDERS as option (option)}
          <button
            type="button"
            class="row"
            role="radio"
            aria-checked={order === option}
            data-task-order-option={option}
            title={option === "priority" ? "Most urgent first, then the earlier due date. Cards cannot be moved within a column in this order." : "Cards in the board's own order, where they can be moved."}
            onclick={() => interfaceStore.setTaskOrder(option)}
          >
            {@render mark(order === option)}<span class="flex-1 text-textPrimary">{TASK_ORDER_LABELS[option]}</span>
          </button>
        {/each}
      </div>
      {#if order === "priority"}<p class="note" data-testid="task-order-note">The List layout puts the most urgent rows first across every status. A search ranked by relevance keeps its own order. Priority first is priority, then due date. Suggest next also weighs severity, blockers, age, and verification.</p>{/if}

      <p class="gp-label px-1.5 pt-2 pb-1" id="task-lanes-label">Group by</p>
      <div role="radiogroup" aria-labelledby="task-lanes-label" class="flex flex-col gap-0.5">
        {#each SWIMLANES as option (option)}
          <button
            type="button"
            class="row"
            role="radio"
            aria-checked={lane === option}
            data-task-lane-option={option}
            onclick={() => interfaceStore.setTaskSwimlane(option)}
          >
            {@render mark(lane === option)}<span class="flex-1 text-textPrimary">{SWIMLANE_LABELS[option]}{option === "label" ? " (first label)" : ""}</span>
          </button>
        {/each}
      </div>
      {#if laneIgnored}<p class="note" data-testid="task-lanes-note">The board's columns are already statuses, so grouping by status applies to the List layout only.</p>{/if}
      {#if lane !== "none" && !laneIgnored}<p class="note">Dragging a card into another group changes its status only.</p>{/if}

      <p class="gp-label px-1.5 pt-2 pb-1">Columns</p>
      {#each STATUSES as status (status)}
        {@const hideable = canHideStatus($interfaceStore.taskHiddenColumns, status)}
        <button
          type="button"
          class="row"
          role="switch"
          aria-checked={!hidden.has(status)}
          data-task-column-toggle={status}
          disabled={!hideable}
          title={hideable ? "" : "The board always keeps one column — it is where a new task goes."}
          onclick={() => interfaceStore.toggleTaskColumn(status)}
        >
          {@render mark(!hidden.has(status))}<span class="flex-1 text-textPrimary">{STATUS_LABELS[status]}</span>
        </button>
      {/each}

      <p class="gp-label px-1.5 pt-2 pb-1">Work-in-progress limits</p>
      <p class="note">For {boardName} only. A column over its limit is marked; nothing is refused.</p>
      {#each STATUSES as status (status)}
        <label class="limit">
          <span class="flex-1 text-textPrimary">{STATUS_LABELS[status]}</span>
          <input
            class="gp-field"
            data-size="sm"
            type="number"
            inputmode="numeric"
            min="1"
            max={MAX_WIP_LIMIT}
            placeholder="None"
            data-task-wip-input={status}
            aria-label={`Work-in-progress limit for ${STATUS_LABELS[status]}`}
            value={limits[status] ?? ""}
            onchange={(e) => {
              const raw = e.currentTarget.value;
              const limit = sanitizeWipLimit(raw);
              interfaceStore.setTaskWipLimit(board, status, limit);
              // A value the limit cannot hold is put back to what is stored,
              // so the box never shows a limit the board is not applying.
              e.currentTarget.value = limit === null ? "" : String(limit);
            }}
          />
        </label>
      {/each}

      <p class="gp-label px-1.5 pt-2 pb-1">Card shows</p>
      {#each TASK_CARD_FIELDS as field (field)}
        <button
          type="button"
          class="row"
          role="switch"
          aria-checked={fields.has(field)}
          data-task-field-toggle={field}
          onclick={() => interfaceStore.toggleTaskCardField(field)}
        >
          {@render mark(fields.has(field))}<span class="flex-1 text-textPrimary">{TASK_CARD_FIELD_LABELS[field]}</span>
        </button>
      {/each}

      <div class="gp-menu-sep" role="separator"></div>
      <button
        type="button"
        class="reset"
        disabled={!customized}
        onclick={() => interfaceStore.resetTaskView()}
      >Reset board view</button>
    </div>
  {/if}
</div>

{#snippet mark(on: boolean)}
  {#if on}<SquareCheck size={11} class="text-accent shrink-0" />{:else}<Square size={11} class="text-textMuted shrink-0" />{/if}
{/snippet}

<style>
  .row{display:flex;align-items:center;gap:8px;padding:4px 6px;border-radius:var(--gp-r-sm);font-size:var(--text-meta);text-align:left;width:100%}
  .row:hover{background:rgb(var(--c-surface-hover) / 0.7)}
  .row:focus-visible,.reset:focus-visible{outline:2px solid rgb(var(--c-accent));outline-offset:-1px}
  .reset{width:100%;padding:4px 6px;border-radius:var(--gp-r-sm);font-size:var(--text-meta);text-align:left;color:rgb(var(--c-text-muted))}
  .reset:hover:not(:disabled){color:rgb(var(--c-text));background:rgb(var(--c-surface-hover) / 0.7)}
  .reset:disabled{opacity:.5}
  .row:disabled{opacity:.55;cursor:default}
  /* Lanes and limits made the panel taller than a short window; it scrolls rather than run off it. */
  .view-panel{max-height:min(70vh,36rem);overflow:hidden auto}
  .note{margin:0;padding:0 6px 4px;font-size:var(--text-micro);line-height:1.35;color:rgb(var(--c-text-muted))}
  .note.failed{color:rgb(var(--c-danger))}
  .saved-section{display:flex;flex-direction:column;gap:2px}
  .view-row{display:flex;align-items:center;gap:4px}
  .apply{flex:1;min-width:0;text-align:left;padding:4px 6px;border-radius:var(--gp-r-sm);font-size:var(--text-meta);overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
  .apply:hover{background:rgb(var(--c-surface-hover) / 0.7)}
  .apply[aria-pressed="true"]{color:rgb(var(--c-accent));font-weight:600}
  .apply:focus-visible{outline:2px solid rgb(var(--c-accent));outline-offset:-1px}
  .save{display:flex;gap:4px;padding:4px 0 2px}
  .save input{flex:1;min-width:0;font-size:var(--text-meta)}
  .limit{display:flex;align-items:center;gap:8px;padding:2px 6px;font-size:var(--text-meta)}
  .limit input{width:4.5rem;font-size:var(--text-meta)}
  .row:disabled:hover{background:transparent}
</style>
