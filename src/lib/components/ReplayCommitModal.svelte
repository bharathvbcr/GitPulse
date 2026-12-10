<script lang="ts">
  import Dialog from "./Dialog.svelte";
  import Checkbox from "./Checkbox.svelte";
  import { shortHash } from "../format";
  import {
    cancelReplayPrompt,
    completeReplayPrompt,
    replayPromptState,
  } from "../stores/modalStore";

  let pending = $derived($replayPromptState);
  let options = $derived(pending?.options ?? null);

  let mainline = $state(1);
  let noCommit = $state(false);

  $effect(() => {
    const current = pending;
    if (!current) return;
    mainline = current.options.parents[0]?.index ?? 1;
    noCommit = current.options.initialNoCommit ?? false;
  });

  const isCherryPick = $derived(options?.action === "cherry-pick");
  const title = $derived(
    isCherryPick ? "Cherry-pick merge commit" : "Revert merge commit",
  );
  const submitLabel = $derived(
    isCherryPick
      ? noCommit
        ? "Stage cherry-pick"
        : "Cherry-pick"
      : noCommit
        ? "Stage revert"
        : "Revert",
  );

  function submit(event?: SubmitEvent) {
    event?.preventDefault();
    if (!options) return;
    completeReplayPrompt({ mainline, noCommit });
  }
</script>

<Dialog open={pending !== null} size="md" {title} onclose={cancelReplayPrompt}>
  {#if options}
    <form id="replay-commit-form" class="space-y-4" onsubmit={submit}>
      <div class="space-y-1">
        <p class="text-xs text-textMuted leading-relaxed">
          Choose which parent to treat as the mainline (<code class="font-mono text-textPrimary">-m</code>)
          when {isCherryPick ? "cherry-picking" : "reverting"}
          <span class="font-mono text-textPrimary">{shortHash(options.commitId, 7)}</span>.
        </p>
        {#if options.summary}
          <p class="text-xs font-medium text-textPrimary truncate" title={options.summary}>
            {options.summary}
          </p>
        {/if}
      </div>

      <fieldset class="space-y-1.5">
        <legend class="gp-label mb-1.5">Mainline parent</legend>
        {#each options.parents as parent (parent.id)}
          <label
            class="flex items-start gap-2.5 rounded-lg p-2 cursor-pointer transition-colors {mainline === parent.index
              ? 'bg-accent/10 ring-1 ring-inset ring-accent/40'
              : 'hover:bg-surfaceHover'}"
          >
            <input
              type="radio"
              name="replay-mainline"
              value={parent.index}
              bind:group={mainline}
              class="accent-accent mt-0.5 shrink-0"
            />
            <span class="min-w-0 flex-1">
              <span class="flex items-center gap-2">
                <span class="text-meta font-medium text-textPrimary">Parent {parent.index}</span>
                <span class="font-mono text-micro text-textMuted">{shortHash(parent.id, 7)}</span>
              </span>
              {#if parent.summary}
                <span class="mt-0.5 block truncate text-micro text-textMuted" title={parent.summary}>
                  {parent.summary}
                </span>
              {/if}
            </span>
          </label>
        {/each}
      </fieldset>

      <div class="rounded-xl bg-background/50 px-3 py-2">
        <Checkbox
          label="Stage changes without committing"
          description="Applies the changes to your working tree and index (--no-commit) so you can inspect or edit before committing."
          checked={noCommit}
          onchange={(next) => (noCommit = next)}
        />
      </div>
    </form>
  {/if}

  {#snippet footer()}
    <button type="button" class="gp-btn" onclick={cancelReplayPrompt}>
      Cancel
    </button>
    <button
      type="submit"
      form="replay-commit-form"
      class="gp-btn"
      data-variant="primary"
    >
      {submitLabel}
    </button>
  {/snippet}
</Dialog>
