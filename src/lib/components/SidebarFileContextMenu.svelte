<script lang="ts">
  import { ArrowLeft, ChevronRight, EyeOff, Minus, Plus, Trash2, Undo2 } from "@lucide/svelte";
  import { portal } from "../dom/portal";
  import { addFileRuleToGitignore, confirmAndDiscardFile, gitignoreRulesForPath } from "../files/workingTreeActions";
  import { reportFailure } from "../stores/mutationOutcome";
  import { repoStore } from "../stores/repoStore";
  import { cycleFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import { popover, popoverExit, type PopoverOptions } from "../ui/popover";

  export interface SidebarFileMenuState {
    path: string;
    isStaged: boolean;
    isUntracked: boolean;
    x: number;
    y: number;
    opener: HTMLElement | null;
  }

  let {
    menu,
    repoPath,
    onClose,
  }: {
    menu: SidebarFileMenuState;
    repoPath: string | null;
    onClose: (restoreFocus?: boolean) => void;
  } = $props();

  let page = $state<"root" | "gitignore">("root");
  let menuEl = $state<HTMLDivElement | null>(null);

  const rules = $derived(gitignoreRulesForPath(menu.path));

  const popoverOpts = $derived<PopoverOptions>({
    anchor: { kind: "point", x: menu.x, y: menu.y },
    inset: 8,
    revision: `${menu.path}:${menu.isStaged}:${page}`,
    dismiss: {
      inside: "[data-sidebar-file-menu]",
      contextmenu: true,
      scroll: true,
      resize: true,
      escape: "none",
    },
    onDismiss: () => onClose(false),
  });

  function menuButtons(): HTMLElement[] {
    return menuEl
      ? [...menuEl.querySelectorAll<HTMLElement>("button:not([disabled])")]
      : [];
  }

  $effect(() => {
    void menu.path;
    void menu.isStaged;
    page = "root";
  });

  $effect(() => {
    if (!menuEl) return;
    void page;
    const timer = window.setTimeout(() => {
      menuButtons()[0]?.focus();
    }, 0);
    return () => window.clearTimeout(timer);
  });

  function onKeydown(event: KeyboardEvent) {
    event.stopPropagation();
    if (event.key === "Escape") {
      event.preventDefault();
      if (page !== "root") page = "root";
      else onClose(true);
      return;
    }
    if (event.key === "ArrowLeft" && page !== "root") {
      event.preventDefault();
      page = "root";
      return;
    }
    if (event.key === "Tab") {
      event.preventDefault();
      onClose(false);
      return;
    }
    if (!menuEl) return;
    if (event.key === "ArrowDown") {
      event.preventDefault();
      cycleFocus(menuEl, true);
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      cycleFocus(menuEl, false);
    } else if (event.key === "Home") {
      event.preventDefault();
      menuButtons()[0]?.focus();
    } else if (event.key === "End") {
      event.preventDefault();
      menuButtons().at(-1)?.focus();
    } else if (event.key === "ArrowRight") {
      const focused = event.target;
      if (focused instanceof HTMLElement && focused.dataset.submenu === "gitignore") {
        event.preventDefault();
        page = "gitignore";
      }
    }
  }

  async function runStage(path: string) {
    onClose(false);
    const outcome = await repoStore.stageFile(path);
    reportFailure(outcome, "Couldn't stage the file");
  }

  async function runUnstage(path: string) {
    onClose(false);
    const outcome = await repoStore.unstageFile(path);
    reportFailure(outcome, "Couldn't unstage the file");
  }

  async function runDiscard(path: string, isUntracked: boolean) {
    onClose(false);
    await confirmAndDiscardFile(path, { isUntracked, repoPath });
  }

  async function runGitignore(pattern: string, filePath: string, isTracked: boolean) {
    onClose(false);
    await addFileRuleToGitignore(pattern, { filePath, isTracked });
  }
</script>

<div
  bind:this={menuEl}
  use:portal
  use:popover={popoverOpts}
  out:popoverExit
  role="menu"
  aria-label={`Actions for ${menu.path}`}
  tabindex="-1"
  data-sidebar-file-menu
  data-testid="sidebar-file-context-menu"
  onkeydown={onKeydown}
  class="gp-menu min-w-[210px] max-w-[300px]"
  style="position:fixed; z-index:{LAYERS.MENU};"
>
  {#if page === "root"}
    {#if menu.isStaged}
      <button
        type="button"
        role="menuitem"
        class="gp-menu-item"
        data-testid="sidebar-ctx-unstage"
        onclick={() => void runUnstage(menu.path)}
      >
        <Minus size={13} class="text-warn" />
        <span>Unstage file</span>
      </button>
      <button
        type="button"
        role="menuitem"
        class="gp-menu-item text-textMuted opacity-50 cursor-not-allowed"
        disabled
        aria-disabled="true"
        data-testid="sidebar-ctx-discard-disabled"
        title="Unstage this file before discarding its changes"
      >
        <Undo2 size={13} />
        <span>Discard changes</span>
      </button>
    {:else}
      <button
        type="button"
        role="menuitem"
        class="gp-menu-item"
        data-testid="sidebar-ctx-stage"
        onclick={() => void runStage(menu.path)}
      >
        <Plus size={13} class="text-ok" />
        <span>Stage file</span>
      </button>
      <button
        type="button"
        role="menuitem"
        class="gp-menu-item text-danger"
        data-testid="sidebar-ctx-discard"
        onclick={() => void runDiscard(menu.path, menu.isUntracked)}
      >
        {#if menu.isUntracked}
          <Trash2 size={13} />
          <span>Delete untracked file…</span>
        {:else}
          <Undo2 size={13} />
          <span>Discard changes…</span>
        {/if}
      </button>
    {/if}

    {#if rules.length > 0}
      <div class="gp-menu-sep" role="separator"></div>
      <button
        type="button"
        role="menuitem"
        aria-haspopup="menu"
        data-submenu="gitignore"
        data-testid="sidebar-ctx-gitignore-submenu"
        class="gp-menu-item justify-between"
        onclick={() => {
          page = "gitignore";
        }}
      >
        <span class="flex items-center gap-2 min-w-0">
          <EyeOff size={13} class="text-textMuted shrink-0" />
          <span>Add to .gitignore</span>
        </span>
        <ChevronRight size={12} class="text-textMuted shrink-0" />
      </button>
    {/if}
  {:else}
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item text-textMuted"
      data-testid="sidebar-ctx-gitignore-back"
      onclick={() => {
        page = "root";
      }}
    >
      <ArrowLeft size={13} />
      <span>Add to .gitignore</span>
    </button>
    <div class="gp-menu-sep" role="separator"></div>
    {#each rules as rule (rule.kind)}
      <button
        type="button"
        role="menuitem"
        class="gp-menu-item"
        data-testid={`sidebar-ctx-gitignore-${rule.kind}`}
        title={rule.pattern}
        onclick={() => void runGitignore(rule.pattern, menu.path, !menu.isUntracked)}
      >
        <EyeOff size={13} class="text-textMuted shrink-0" />
        <span class="truncate">{rule.label}</span>
      </button>
    {/each}
  {/if}
</div>
