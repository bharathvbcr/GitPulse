<script lang="ts">
  /**
   * A run of tool calls as one row: a verb summary, the files it edited as
   * chips (edits are never folded out of sight), a failure count that
   * survives collapse, and the call running now. Expanded, each call is a
   * line; a call with output expands again to show it.
   */
  import { onDestroy, untrack } from "svelte";
  import { ChevronRight, LoaderCircle, TriangleAlert, FileCode2, Ban, Copy, Check, ExternalLink } from "@lucide/svelte";
  import type { ToolItem } from "../../mavi/types";
  import { describeTool, isEditTool, toolPath, shortPath } from "../../mavi/rows";
  import { formatBytes } from "../../mavi/telemetry";
  import { copyText } from "../../desktop/clipboard";
  import MaviHunks from "./MaviHunks.svelte";

  let {
    tools,
    summary,
    failed,
    running,
    editedFiles,
    childTools = {},
    root,
    activity = null,
    defaultExpanded = false,
    canInspectOutput = false,
    onOpenFile,
    onInspectOutput,
  }: {
    tools: readonly ToolItem[];
    summary: string;
    failed: number;
    running: ToolItem | null;
    editedFiles: readonly string[];
    childTools?: Readonly<Record<string, readonly ToolItem[]>>;
    root: string | null;
    activity?: string | null;
    defaultExpanded?: boolean;
    canInspectOutput?: boolean;
    onOpenFile: (path: string) => void;
    onInspectOutput?: (tool: ToolItem) => void;
  } = $props();

  let userToggled = false;
  let expanded = $state(untrack(() => defaultExpanded));
  let openCall = $state<string | null>(null);
  let openChildCall = $state<string | null>(null);
  let copiedCallId = $state<string | null>(null);
  let copyTimer: ReturnType<typeof setTimeout> | undefined;

  onDestroy(() => {
    if (copyTimer !== undefined) clearTimeout(copyTimer);
  });

  $effect(() => {
    const next = defaultExpanded;
    if (!userToggled) expanded = next;
  });

  function toggleGroup() {
    userToggled = true;
    expanded = !expanded;
  }

  async function copyOutput(callId: string, text: string) {
    if (!(await copyText(text))) return;
    copiedCallId = callId;
    if (copyTimer !== undefined) clearTimeout(copyTimer);
    copyTimer = setTimeout(() => {
      copiedCallId = null;
      copyTimer = undefined;
    }, 1600);
  }

  function statusWord(tool: ToolItem): string {
    switch (tool.status) {
      case "running":
        return tool.background ? "In the background" : "Running";
      case "error":
        return "Failed";
      case "denied":
        return "Denied";
      case "interrupted":
        return "Stopped";
      default:
        return tool.background ? "In the background" : "";
    }
  }
</script>

<div class="mavi-group">
  <button
    class="mavi-group-head flex items-center gap-1.5 w-full text-left text-xs text-textMuted"
    aria-expanded={expanded}
    onclick={toggleGroup}
  >
    <ChevronRight size={12} class="mavi-chevron shrink-0 {expanded ? 'mavi-chevron-open' : ''}" aria-hidden="true" />
    {#if running}
      <LoaderCircle size={12} class="shrink-0 text-accent animate-spin" aria-hidden="true" />
    {/if}
    <span class="truncate">{summary}</span>
    {#if failed > 0}
      <span class="gp-chip shrink-0" data-tone="danger" data-kind="count" title="{failed} failed or denied">
        <TriangleAlert size={10} aria-hidden="true" /> {failed}
      </span>
    {/if}
  </button>
  {#if running && !expanded}
    <div class="mavi-live text-meta text-textMuted truncate">
      <span class="animate-pulse">{activity ?? `${running.name}: ${describeTool(running, root)}`}</span>
    </div>
  {/if}
  {#if editedFiles.length}
    <div class="flex flex-wrap gap-1.5 mt-1.5 ml-4">
      {#each editedFiles.slice(0, 8) as file (file)}
        <button class="gp-chip" data-tone="accent" title="Show the change to {file}" onclick={() => onOpenFile(file)}>
          <FileCode2 size={10} aria-hidden="true" />{file}
        </button>
      {/each}
      {#if editedFiles.length > 8}<span class="gp-chip">+{editedFiles.length - 8}</span>{/if}
    </div>
  {/if}
  {#if expanded}
    <ul class="mavi-calls mt-1.5 ml-4">
      {#each tools as tool (tool.id)}
        {@const path = toolPath(tool)}
        {@const statusText = statusWord(tool)}
        {@const children = childTools[tool.id] ?? []}
        <li>
          <button
            class="mavi-call-row rounded flex items-center gap-2 w-full text-left text-meta"
            aria-expanded={openCall === tool.id}
            onclick={() => (openCall = openCall === tool.id ? null : tool.id)}
          >
            <ChevronRight size={11} class="mavi-chevron shrink-0 text-faint {openCall === tool.id ? 'mavi-chevron-open' : ''}" aria-hidden="true" />
            <span class="mavi-tool-name font-medium text-textPrimary shrink-0">{tool.name}</span>
            <span class="truncate font-mono text-textMuted flex-1 min-w-0">{describeTool(tool, root)}</span>
            {#if children.length > 0}
              <span class="gp-chip shrink-0" data-tone="neutral" data-kind="count">
                {children.length} {children.length === 1 ? "call" : "calls"}
              </span>
            {/if}
            {#if statusText}
              <span
                class="shrink-0 text-micro inline-flex items-center gap-1"
                class:text-danger={tool.status === "error"}
                class:text-warn={tool.status === "denied" || tool.status === "interrupted"}
                class:text-accent={tool.status === "running"}
                class:text-textMuted={tool.status === "ok"}
              >
                {#if tool.status === "denied"}<Ban size={10} aria-hidden="true" />{/if}
                {statusText}
              </span>
            {/if}
          </button>
          {#if openCall === tool.id}
            <div class="mavi-call-body">
              {#if children.length > 0}
                <ul class="mavi-child-calls mb-2" data-testid="mavi-child-tools">
                  {#each children as child (child.id)}
                    {@const childStatus = statusWord(child) || (child.status === "ok" ? "Done" : "")}
                    <li>
                      <button
                        type="button"
                        class="mavi-child-row rounded flex items-center gap-2 w-full text-left text-meta"
                        aria-expanded={openChildCall === child.id}
                        onclick={() => (openChildCall = openChildCall === child.id ? null : child.id)}
                      >
                        <ChevronRight size={10} class="mavi-chevron shrink-0 text-faint {openChildCall === child.id ? 'mavi-chevron-open' : ''}" aria-hidden="true" />
                        <span class="font-medium text-textPrimary shrink-0">{child.name}</span>
                        <span class="truncate font-mono text-textMuted flex-1 min-w-0">{describeTool(child, root)}</span>
                        {#if childStatus}
                          <span
                            class="shrink-0 text-micro inline-flex items-center gap-1"
                            class:text-danger={child.status === "error"}
                            class:text-warn={child.status === "denied" || child.status === "interrupted"}
                            class:text-accent={child.status === "running"}
                            class:text-ok={child.status === "ok"}
                          >
                            {#if child.status === "denied"}<Ban size={10} aria-hidden="true" />{/if}
                            {childStatus}
                          </span>
                        {/if}
                      </button>
                      {#if openChildCall === child.id}
                        {@const childOut = child.status === "running" && child.liveOutput ? child.liveOutput : child.result || JSON.stringify(child.input, null, 2).slice(0, 3000)}
                        <div class="mavi-child-body">
                          <div class="relative">
                            <pre class="mavi-output mavi-output-copyable font-mono text-meta select-text">{childOut}</pre>
                            <span class="mavi-copy-anchor">
                              <button
                                type="button"
                                class="gp-icon-btn bg-surface/90"
                                data-size="sm"
                                aria-label={copiedCallId === child.id ? "Copied output" : "Copy output"}
                                title={copiedCallId === child.id ? "Copied" : "Copy output"}
                                onclick={() => copyOutput(child.id, childOut)}
                              >
                                {#if copiedCallId === child.id}
                                  <Check size={12} class="text-ok" aria-hidden="true" />
                                {:else}
                                  <Copy size={12} aria-hidden="true" />
                                {/if}
                              </button>
                            </span>
                          </div>
                          {#if child.outputTruncated && canInspectOutput && onInspectOutput}
                            <div class="mavi-output-foot flex items-center justify-between gap-2 text-micro text-textMuted mt-1">
                              <span class="font-mono">Truncated{child.outputTotalBytes ? ` · ${formatBytes(child.outputTotalBytes)}` : ""}</span>
                              <button
                                type="button"
                                class="mavi-inspect-btn inline-flex items-center gap-1 text-accent hover:underline"
                                onclick={() => onInspectOutput(child)}
                              >
                                View full output <ExternalLink size={10} aria-hidden="true" />
                              </button>
                            </div>
                          {/if}
                        </div>
                      {/if}
                    </li>
                  {/each}
                </ul>
              {/if}
              {#if isEditTool(tool.name) && tool.patch}
                <MaviHunks hunks={tool.patch} maxLines={200} />
                {#if path}
                  <button class="gp-btn mt-1.5" data-variant="ghost" onclick={() => onOpenFile(shortPath(path, root))}>Show in changes</button>
                {/if}
              {:else if tool.status === "running" && tool.liveOutput}
                <div class="mavi-terminal-card rounded" data-testid="mavi-live-output">
                  <div class="mavi-terminal-bar flex items-center justify-between gap-2">
                    <span class="inline-flex items-center gap-1.5 font-mono text-micro text-textMuted">
                      <span class="mavi-live-dot" aria-hidden="true"></span>
                      stdout · live
                    </span>
                    <button
                      type="button"
                      class="gp-btn"
                      data-variant="ghost"
                      data-size="sm"
                      onclick={() => copyOutput(tool.id, tool.liveOutput)}
                    >
                      {#if copiedCallId === tool.id}
                        <Check size={11} class="text-ok" aria-hidden="true" /> Copied
                      {:else}
                        <Copy size={11} aria-hidden="true" /> Copy
                      {/if}
                    </button>
                  </div>
                  <pre class="mavi-output mavi-output-live font-mono text-meta select-text">{tool.liveOutput}</pre>
                  <div class="mavi-terminal-foot flex items-center justify-between gap-2 font-mono text-micro text-textMuted">
                    <span>Showing live tail · {formatBytes(tool.liveOutputBytes)} received</span>
                    {#if tool.outputTruncated && canInspectOutput && onInspectOutput}
                      <button
                        type="button"
                        class="mavi-inspect-btn inline-flex items-center gap-1 text-accent hover:underline"
                        onclick={() => onInspectOutput(tool)}
                      >
                        View full output <ExternalLink size={10} aria-hidden="true" />
                      </button>
                    {/if}
                  </div>
                </div>
              {:else if children.length === 0 || tool.result}
                {@const outputText = tool.result || JSON.stringify(tool.input, null, 2).slice(0, 3000)}
                <div class="relative">
                  <pre class="mavi-output mavi-output-copyable font-mono text-meta select-text">{outputText}</pre>
                  <span class="mavi-copy-anchor">
                    <button
                      type="button"
                      class="gp-icon-btn bg-surface/90"
                      data-size="sm"
                      aria-label={copiedCallId === tool.id ? "Copied output" : "Copy output"}
                      title={copiedCallId === tool.id ? "Copied" : "Copy output"}
                      onclick={() => copyOutput(tool.id, outputText)}
                    >
                      {#if copiedCallId === tool.id}
                        <Check size={12} class="text-ok" aria-hidden="true" />
                      {:else}
                        <Copy size={12} aria-hidden="true" />
                      {/if}
                    </button>
                  </span>
                </div>
                {#if tool.outputTruncated}
                  <div class="mavi-output-foot flex items-center justify-between gap-2 text-micro text-textMuted mt-1" data-testid="mavi-output-truncated">
                    <span class="gp-chip" data-tone="warn">
                      Trimmed{tool.outputTotalBytes ? ` · ${formatBytes(tool.outputTotalBytes)} total` : " at 32 KB"}
                    </span>
                    {#if canInspectOutput && onInspectOutput}
                      <button
                        type="button"
                        class="mavi-inspect-btn inline-flex items-center gap-1 text-accent hover:underline"
                        onclick={() => onInspectOutput(tool)}
                      >
                        View full output <ExternalLink size={10} aria-hidden="true" />
                      </button>
                    {/if}
                  </div>
                {/if}
              {/if}
            </div>
          {/if}
        </li>
      {/each}
    </ul>
  {/if}
</div>

<style>
  .mavi-group-head {
    padding: 4px 8px;
    margin-left: -8px;
    border-radius: var(--gp-r-sm);
    transition: color var(--gp-dur-fast) var(--gp-ease-effect), background-color var(--gp-dur-fast) var(--gp-ease-effect);
  }
  .mavi-group-head:hover {
    color: rgb(var(--c-text));
    background: rgb(var(--c-surface-hover) / 0.65);
  }
  :global(.mavi-chevron) {
    transition: transform var(--gp-dur-fast) var(--gp-ease-effect);
  }
  :global(.mavi-chevron-open) {
    transform: rotate(90deg);
  }
  .mavi-live {
    margin-left: 1.5rem;
    margin-top: 2px;
  }
  .mavi-calls {
    border-left: 1px solid var(--gp-edge);
    padding-left: 10px;
    display: grid;
    gap: 2px;
  }
  .mavi-call-row {
    padding: 3px 6px;
    transition: background-color var(--gp-dur-instant) var(--gp-ease-effect);
  }
  .mavi-call-row:hover {
    background: rgb(var(--c-surface-hover) / 0.65);
  }
  .mavi-tool-name {
    min-width: 4.5rem;
  }
  .mavi-call-body {
    margin: 4px 0 8px 18px;
  }
  .mavi-child-calls {
    border-left: 1px solid var(--gp-edge-soft);
    padding-left: 10px;
    display: grid;
    gap: 3px;
  }
  .mavi-child-row {
    padding: 3px 6px;
    background: rgb(var(--c-surface) / 0.55);
    transition: background-color var(--gp-dur-instant) var(--gp-ease-effect);
  }
  .mavi-child-row:hover {
    background: rgb(var(--c-surface-hover) / 0.75);
  }
  .mavi-child-body {
    margin: 4px 0 6px 14px;
  }
  .mavi-terminal-card {
    border: 1px solid var(--gp-edge);
    overflow: hidden;
    background: rgb(var(--c-bg) / 0.85);
  }
  .mavi-terminal-bar,
  .mavi-terminal-foot {
    padding: 4px 8px;
    background: rgb(var(--c-surface) / 0.8);
  }
  .mavi-terminal-bar {
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-terminal-foot {
    border-top: 1px solid var(--gp-edge-soft);
  }
  .mavi-live-dot {
    width: 6px;
    height: 6px;
    border-radius: var(--gp-r-full);
    background: rgb(var(--c-ok));
  }
  .mavi-output {
    max-height: 16rem;
    overflow: auto;
    padding: 8px 10px;
    border-radius: var(--gp-r-sm);
    background: rgb(var(--c-bg) / 0.65);
    border: 1px solid var(--gp-edge);
    white-space: pre-wrap;
    word-break: break-all;
  }
  .mavi-output-live {
    border: 0;
    border-radius: 0;
    background: transparent;
    margin: 0;
  }
  .mavi-output-copyable {
    padding-right: 36px;
  }
  .mavi-copy-anchor {
    position: absolute;
    top: 4px;
    right: 4px;
  }
  .mavi-output-foot {
    padding: 2px 2px 0;
  }
</style>
