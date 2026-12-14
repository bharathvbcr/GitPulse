<script lang="ts">
  import { Copy, Check, FileCode2 } from "@lucide/svelte";

  interface Props {
    path: string;
    diff: Record<string, unknown>;
    modifiedCount: number;
    onEditJson: () => void;
  }

  let { path, diff, modifiedCount, onEditJson }: Props = $props();
  let copied = $state(false);

  let prettyJson = $derived(JSON.stringify(diff, null, 2));
  let lines = $derived(prettyJson.split("\n"));
  let displayPath = $derived(path || "~/.config/waylode/settings.json");

  async function copyPath() {
    try {
      await navigator.clipboard?.writeText(displayPath);
      copied = true;
      setTimeout(() => {
        copied = false;
      }, 1500);
    } catch {
      /* clipboard may be unavailable in headless tests */
    }
  }
</script>

<aside
  class="flex flex-col bg-surfaceHover/30 w-72 xl:w-80 shrink-0 min-h-0"
  aria-label="settings.json live diff inspector"
  data-testid="settings-json-inspector"
>
  <div class="flex items-center justify-between gap-2 px-3.5 pt-3 pb-2">
    <div class="flex items-center gap-2 min-w-0">
      <span class="font-mono text-meta font-semibold text-textMain truncate">settings.json</span>
      {#if modifiedCount > 0}
        <span
          class="px-1.5 py-0.5 rounded-full text-micro font-medium bg-accent/15 text-accent shrink-0"
          data-testid="inspector-modified-count"
        >
          {modifiedCount} modified
        </span>
      {:else}
        <span class="px-1.5 py-0.5 rounded-full text-micro text-textMuted bg-surfaceElevated shrink-0">
          Defaults
        </span>
      {/if}
    </div>
    <button
      type="button"
      class="gp-btn text-micro text-textMuted hover:text-textMain inline-flex items-center gap-1 shrink-0"
      data-size="sm"
      onclick={copyPath}
      title="Copy settings.json path"
    >
      {#if copied}
        <Check class="w-3 h-3 text-success" />
        Copied
      {:else}
        <Copy class="w-3 h-3" />
        Copy path
      {/if}
    </button>
  </div>

  <div class="flex-1 min-h-0 overflow-y-auto px-3.5 py-3">
    {#if modifiedCount === 0}
      <div class="rounded-md border border-borderSubtle bg-surface/60 p-3 font-mono text-micro text-textMuted leading-relaxed">
        <div>&#123;&#125;</div>
        <p class="mt-2 font-sans text-micro text-textMuted">
          All settings match defaults. Changes you make appear here live as a minimal diff.
        </p>
      </div>
    {:else}
      <pre
        class="rounded-md border border-borderSubtle bg-surface/70 p-3 font-mono text-micro leading-relaxed overflow-x-auto text-textMain m-0"
        data-testid="inspector-json-preview"
      >{#each lines as line, idx (idx)}<div class="flex gap-2"><span class="select-none text-textMuted/60 w-5 text-right shrink-0">{idx + 1}</span><span class="whitespace-pre">{line}</span></div>{/each}</pre>
    {/if}
  </div>

  <div class="px-3.5 py-2.5 flex items-center justify-between gap-2">
    <span class="font-mono text-micro text-textMuted truncate" title={displayPath}>
      {displayPath}
    </span>
    <button
      type="button"
      class="gp-btn text-micro inline-flex items-center gap-1 shrink-0"
      data-size="sm"
      onclick={onEditJson}
    >
      <FileCode2 class="w-3 h-3" />
      Edit JSON
    </button>
  </div>
</aside>
