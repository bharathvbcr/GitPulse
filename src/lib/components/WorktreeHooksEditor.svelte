<script lang="ts">
  import { ArrowDown, ArrowUp, X } from "@lucide/svelte";
  import type { WorktreeHooksConfig } from "../branches/types";
  import {
    addHookCommand,
    HOOK_SECTIONS,
    moveHookCommand,
    removeHookCommand,
    updateHookCommand,
    type WorktreeHookKey,
  } from "../worktrees/hooksEditor";

  interface Props {
    draft: WorktreeHooksConfig;
    busy: boolean;
    onChange: (next: WorktreeHooksConfig) => void;
    onCancel: () => void;
    onSave: () => void;
  }

  let { draft, busy, onChange, onCancel, onSave }: Props = $props();
</script>

<div class="space-y-2" data-testid="worktree-hooks-inline-editor">
  <div class="flex items-center justify-between gap-1">
    <span class="font-medium text-textPrimary">Edit .waylode/hooks.json</span>
    <button
      type="button"
      class="text-textMuted hover:text-textPrimary"
      onclick={onCancel}
    >
      Cancel
    </button>
  </div>
  {#each HOOK_SECTIONS as section (section.key)}
    <div class="space-y-1">
      <div class="flex items-center justify-between gap-1">
        <span class="font-mono text-textPrimary">{section.label}</span>
        <button
          type="button"
          class="px-1.5 py-0.5 rounded text-micro hover:bg-surfaceHover text-accent"
          data-testid={`hook-add-${section.key}`}
          onclick={() => onChange(addHookCommand(draft, section.key))}
        >
          + Add
        </button>
      </div>
      {#if draft[section.key].length === 0}
        <p class="text-textMuted/80 italic">No commands</p>
      {:else}
        <div class="space-y-1">
          {#each draft[section.key] as cmd, idx (`${section.key}-${idx}`)}
            <div class="flex items-center gap-1">
              <input
                type="text"
                value={cmd}
                placeholder={section.placeholder}
                aria-label={`${section.label} command ${idx + 1}`}
                class="gp-field flex-1 min-w-0 font-mono text-micro py-0.5!"
                oninput={(e) => {
                  onChange(
                    updateHookCommand(
                      draft,
                      section.key as WorktreeHookKey,
                      idx,
                      (e.currentTarget as HTMLInputElement).value,
                    ),
                  );
                }}
              />
              <button
                type="button"
                class="p-0.5 rounded hover:bg-surfaceHover disabled:opacity-35"
                title="Move up"
                aria-label={`Move ${section.label} command ${idx + 1} up`}
                disabled={idx === 0}
                onclick={() => onChange(moveHookCommand(draft, section.key, idx, -1))}
              >
                <ArrowUp size={10} />
              </button>
              <button
                type="button"
                class="p-0.5 rounded hover:bg-surfaceHover disabled:opacity-35"
                title="Move down"
                aria-label={`Move ${section.label} command ${idx + 1} down`}
                disabled={idx === draft[section.key].length - 1}
                onclick={() => onChange(moveHookCommand(draft, section.key, idx, 1))}
              >
                <ArrowDown size={10} />
              </button>
              <button
                type="button"
                class="p-0.5 rounded hover:bg-surfaceHover hover:text-danger"
                title="Delete command"
                aria-label={`Delete ${section.label} command ${idx + 1}`}
                onclick={() => onChange(removeHookCommand(draft, section.key, idx))}
              >
                <X size={10} />
              </button>
            </div>
          {/each}
        </div>
      {/if}
    </div>
  {/each}
  <div class="flex items-center justify-end gap-1.5 pt-1">
    <button
      type="button"
      class="gp-btn"
      data-variant="ghost"
      data-size="sm"
      disabled={busy}
      onclick={onCancel}
    >
      Cancel
    </button>
    <button
      type="button"
      class="gp-btn"
      data-variant="primary"
      data-size="sm"
      data-testid="worktree-hooks-save-approve"
      disabled={busy}
      onclick={onSave}
    >
      {busy ? "Saving…" : "Save & Approve"}
    </button>
  </div>
</div>
