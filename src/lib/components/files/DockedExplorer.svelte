<script lang="ts" module>
  /** One click or double-click on a file in a docked Explorer, with the keys it carried. */
  export interface DockedExplorerOpen {
    readonly path: string;
    readonly line: number | null;
    readonly column: number | null;
    /** A double-click: keep the file open where its click sent it. */
    readonly keep: boolean;
    readonly altKey: boolean;
    readonly metaOrCtrlKey: boolean;
  }
</script>

<script lang="ts">
  import type { Snippet } from "svelte";
  import { Columns2, FileCode, FileText, Maximize2, Sparkles } from "@lucide/svelte";
  import ExplorerRail from "./ExplorerRail.svelte";
  import { opensExplorerPage } from "../../files/explorerPageGesture";
  import { sidebarNavStore, type SidebarFileOpenTarget } from "../../sidebar/layoutStore";
  import { platformChord } from "../../ui/platformCopy";
  import { hostPlatform } from "../../stores/platformStore";

  /**
   * The Explorer as it docks beside other content, in the app sidebar or in
   * the terminal: the "open clicked files in" control, the host's own buttons,
   * and the tree. Both docks are this one component so they cannot drift; only
   * one of them is on screen at a time (`explorerHome`).
   */
  let {
    surface,
    repoPath,
    selectedFile = null,
    revealRequest = null,
    showCodeTarget = true,
    onOpen,
    onOpenExplorerPage,
    trailing,
  }: {
    /** Which dock this is: names its test ids and says what Auto does here. */
    surface: "sidebar" | "terminal";
    repoPath: string | null;
    selectedFile?: string | null;
    revealRequest?: { path: string; nonce: number; at?: number } | null;
    /** False where there is no Code view to send a file to. */
    showCodeTarget?: boolean;
    onOpen: (request: DockedExplorerOpen) => void;
    onOpenExplorerPage?: () => void;
    /** The host's own buttons, after "Open the Explorer page". */
    trailing?: Snippet;
  } = $props();

  const prefix = $derived(surface === "sidebar" ? "sidebar-explorer" : "terminal-explorer");
  const openTarget = $derived($sidebarNavStore.openTarget);
  const codeViewClick = $derived(platformChord("⌘/Ctrl+Click", "Ctrl+Click", $hostPlatform.os));

  const targets = $derived([
    {
      id: "auto" as const,
      label: "Auto",
      Icon: Sparkles,
      title:
        surface === "terminal"
          ? "Auto: files clicked here open beside the terminal. The setting is shared with every docked Explorer"
          : "Auto: files open beside the terminal when it was the last thing you used, otherwise in Code view",
    },
    ...(showCodeTarget
      ? [
          {
            id: "code" as const,
            label: "Code",
            Icon: FileCode,
            title: "Open clicked files in Code view · Alt+Click opens in a terminal split",
          },
        ]
      : []),
    {
      id: "tab" as const,
      label: "Tab",
      Icon: FileText,
      title: `Open clicked files in a terminal Files tab, or in the file pane already showing · ${codeViewClick} opens in Code view`,
    },
    {
      id: "split" as const,
      label: "Split",
      Icon: Columns2,
      title: `Open clicked files side by side in a terminal split · ${codeViewClick} opens in Code view`,
    },
  ]);

  /** The keys the last pointer press carried; a click on a row reads them once. */
  let lastMods = { altKey: false, metaOrCtrlKey: false };

  function open(path: string, line: number | null, column: number | null, keep: boolean) {
    const mods = lastMods;
    lastMods = { altKey: false, metaOrCtrlKey: false };
    onOpen({ path, line, column, keep, ...mods });
  }

  function setTarget(target: SidebarFileOpenTarget) {
    sidebarNavStore.setOpenTarget(target);
  }
</script>

<!-- The double-click is a mouse shortcut for the "Open the Explorer page"
     button in the header, which is the keyboard's way to the same place;
     `opensExplorerPage` leaves rows, fields and controls their own. -->
<!-- Justified: the capture-phase pointerdown only records which modifier keys
     a click on a file row carried (Alt, ⌘/Ctrl); it handles nothing itself,
     and every row and button inside keeps its own keyboard handling. -->
<!-- svelte-ignore a11y_no_static_element_interactions -->
<div
  class="flex-1 min-h-0 flex flex-col overflow-hidden"
  data-testid="{prefix}-pane"
  ondblclick={(event) => {
    if (onOpenExplorerPage && opensExplorerPage(event)) onOpenExplorerPage();
  }}
  onpointerdowncapture={(event) => {
    lastMods = { altKey: event.altKey, metaOrCtrlKey: event.metaKey || event.ctrlKey };
  }}
>
  <div class="h-8 shrink-0 px-2 flex items-center gap-1 select-none">
    <!-- Its own size container: too narrow for every label, the labels fold
         to icons (still read out) instead of running under the buttons. -->
    <div
      class="gp-segmented @container flex-1 min-w-0"
      data-size="sm"
      role="group"
      aria-label="Open clicked files in"
    >
      {#each targets as target (target.id)}
        <button
          type="button"
          data-testid="{prefix}-target-{target.id}"
          aria-pressed={openTarget === target.id}
          data-active={openTarget === target.id ? "true" : "false"}
          class="gp-seg-btn flex-1 min-w-0 inline-flex justify-center items-center gap-1"
          title={target.title}
          onclick={() => setTarget(target.id)}
        >
          <target.Icon size={11} class="shrink-0" aria-hidden="true" />
          <span class="truncate @max-[15rem]:sr-only">{target.label}</span>
        </button>
      {/each}
    </div>
    <div class="flex items-center gap-0.5 shrink-0">
      {#if onOpenExplorerPage}
        <button
          type="button"
          class="gp-icon-btn hover:text-accent"
          data-size="sm"
          data-testid="{prefix}-open-page"
          aria-label="Open the Explorer page"
          title="Open the Explorer page · or double-click empty space here"
          onclick={onOpenExplorerPage}
        >
          <Maximize2 size={12} />
        </button>
      {/if}
      {@render trailing?.()}
    </div>
  </div>

  <div class="flex-1 min-h-0 overflow-hidden">
    <ExplorerRail
      {repoPath}
      {selectedFile}
      {revealRequest}
      onSelectFile={(path) => open(path, null, null, false)}
      onPinFile={(path) => open(path, null, null, true)}
      onSelectMatch={(path, line, column) => open(path, line, column, false)}
    />
  </div>
</div>
