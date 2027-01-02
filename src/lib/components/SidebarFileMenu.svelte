<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import EyeOff from "@lucide/svelte/icons/eye-off";
  import FileCode from "@lucide/svelte/icons/file-code";
  import FilePlus from "@lucide/svelte/icons/file-plus";
  import Minus from "@lucide/svelte/icons/minus";
  import Plus from "@lucide/svelte/icons/plus";
  import SquareTerminal from "@lucide/svelte/icons/square-terminal";
  import Undo2 from "@lucide/svelte/icons/undo-2";
  import { portal } from "../dom/portal";
  import { runFileDiscard } from "../files/discardFlow";
  import { ignoreRulesFor } from "../files/ignoreRules";
  import { askConfirm } from "../stores/modalStore";
  import { reportFailure } from "../stores/mutationOutcome";
  import { repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import { cycleFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import { popover, popoverExit, type PopoverOptions } from "../ui/popover";

  let {
    path,
    staged,
    untracked,
    x,
    y,
    onClose,
  }: {
    path: string;
    /** The row is in the staged list. */
    staged: boolean;
    untracked: boolean;
    x: number;
    y: number;
    onClose: (restoreFocus?: boolean) => void;
  } = $props();

  let menuEl: HTMLDivElement | undefined = $state();
  // An ignore rule does nothing to a file that Git already tracks.
  const rules = $derived(untracked && !staged ? ignoreRulesFor(path) : []);

  const dismissal = $derived<PopoverOptions>({
    anchor: { kind: "point", x, y },
    inset: 8,
    revision: `${path}:${staged}`,
    dismiss: {
      inside: "[data-sidebar-file-menu]",
      contextmenu: true,
      scroll: true,
      resize: true,
      escape: "none",
    },
    onDismiss: () => onClose(false),
  });

  function rows(): HTMLElement[] {
    return menuEl ? [...menuEl.querySelectorAll<HTMLElement>("button")] : [];
  }

  $effect(() => {
    void path;
    void staged;
    if (!menuEl) return;
    const timer = window.setTimeout(() => rows()[0]?.focus(), 0);
    return () => window.clearTimeout(timer);
  });

  function onKey(event: KeyboardEvent) {
    event.stopPropagation();
    if (event.key === "Escape" || event.key === "Tab") {
      event.preventDefault();
      onClose(true);
      return;
    }
    if (!menuEl) return;
    if (event.key === "ArrowDown") cycleFocus(menuEl, true);
    else if (event.key === "ArrowUp") cycleFocus(menuEl, false);
    else if (event.key === "Home") rows()[0]?.focus();
    else if (event.key === "End") rows().at(-1)?.focus();
    else return;
    event.preventDefault();
  }

  async function stage(file: string) {
    onClose();
    reportFailure(await repoStore.stageFile(file), "Couldn't stage the file");
  }

  async function unstage(file: string) {
    onClose();
    reportFailure(await repoStore.unstageFile(file), "Couldn't unstage the file");
  }

  async function intentToAdd(file: string) {
    onClose();
    reportFailure(await repoStore.intentToAddFile(file), "Couldn't mark intent to add");
  }

  async function setExecutable(file: string, executable: boolean) {
    onClose();
    reportFailure(
      await repoStore.setExecutableMode(file, executable),
      executable ? "Couldn't mark file as executable" : "Couldn't remove executable mode",
    );
  }

  async function discard(file: string) {
    onClose();
    await runFileDiscard({ store: repoStore, ask: askConfirm, say: toastStore.add, path: file });
  }

  async function ignore(pattern: string) {
    onClose();
    const outcome = await repoStore.addToGitignore(pattern, repoStore.captureTarget());
    if (!reportFailure(outcome, "Couldn't add to .gitignore")) return;
    if (outcome.output) toastStore.success(`Added ${pattern} to .gitignore`);
    else toastStore.info(`${pattern} is already in .gitignore`);
  }
</script>

<div
  bind:this={menuEl}
  use:portal={"body"}
  use:popover={dismissal}
  out:popoverExit
  data-sidebar-file-menu
  class="gp-menu gp-pop fixed min-w-52 max-w-[min(20rem,calc(100vw-1rem))] text-xs text-textPrimary py-1"
  style="z-index: {LAYERS.MENU}"
  role="menu"
  aria-label={`Actions for ${path}`}
  tabindex="-1"
  onkeydown={onKey}
>
  {#if staged}
    <button type="button" role="menuitem" class="gp-menu-item text-warn" onclick={() => void unstage(path)}>
      <Minus size={13} />
      <span>Unstage file</span>
    </button>
  {:else}
    <button type="button" role="menuitem" class="gp-menu-item text-ok" onclick={() => void stage(path)}>
      <Plus size={13} />
      <span>Stage file</span>
    </button>
    {#if untracked}
      <button type="button" role="menuitem" class="gp-menu-item" onclick={() => void intentToAdd(path)}>
        <FilePlus size={13} class="text-info" />
        <span>Mark intent to add</span>
      </button>
    {/if}
    <button type="button" role="menuitem" class="gp-menu-item text-danger" onclick={() => void discard(path)}>
      <Undo2 size={13} />
      <span>{untracked ? "Delete new file…" : "Discard changes…"}</span>
    </button>
  {/if}
  {#if !untracked}
    <div class="gp-menu-sep" role="separator"></div>
    <button type="button" role="menuitem" class="gp-menu-item" onclick={() => void setExecutable(path, true)}>
      <SquareTerminal size={13} class="text-textMuted" />
      <span>Make executable (+x)</span>
    </button>
    <button type="button" role="menuitem" class="gp-menu-item" onclick={() => void setExecutable(path, false)}>
      <FileCode size={13} class="text-textMuted" />
      <span>Remove executable (-x)</span>
    </button>
  {/if}
  {#if rules.length > 0}
    <div class="gp-menu-sep" role="separator"></div>
    {#each rules as rule (rule.kind)}
      <button
        type="button"
        role="menuitem"
        class="gp-menu-item"
        title={`Add ${rule.pattern} to .gitignore`}
        onclick={() => void ignore(rule.pattern)}
      >
        <EyeOff size={13} class="text-textMuted" />
        <span class="min-w-0 truncate">{rule.label}</span>
      </button>
    {/each}
  {/if}
</div>
