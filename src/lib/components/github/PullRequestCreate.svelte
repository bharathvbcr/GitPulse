<script lang="ts">
  import Checkbox from "../Checkbox.svelte";
  /**
   * Opens a pull/merge request from the current branch.
   *
   * Sending goes through `confirmAndRunPrAction`, which routes GitHub through
   * `gh pr create` and GitLab/Bitbucket through their REST providers.
   */
  import { describeFailure } from "../../ui/copy/describeFailure";
  import { verdictLabel } from "../../stores/harnessStore";
  import { confirmAndRunPrAction } from "../../github/prActions";
  import {
    defaultForgeCapabilities,
    forgePrNoun,
    type ForgeCapabilities,
    type ForgeRepoRef,
  } from "../../forge/client";

  let {
    repoPath,
    slug,
    headBranch,
    headSha = null,
    defaultBase,
    forge = null,
    capabilities = null,
    onCreated,
    onCancel,
  }: {
    repoPath: string;
    slug: string;
    /** Null when HEAD is detached: there is nothing to open a PR/MR from. */
    headBranch: string | null;
    headSha?: string | null;
    defaultBase: string;
    forge?: ForgeRepoRef | null;
    capabilities?: ForgeCapabilities | null;
    onCreated: (message: string) => void;
    onCancel: () => void;
  } = $props();

  const forgeKind = $derived(forge?.kind ?? "git_hub");
  const caps = $derived(capabilities ?? defaultForgeCapabilities(forgeKind));
  const prNoun = $derived(forgePrNoun(forgeKind));
  const prNounLower = $derived(prNoun.toLowerCase());

  let title = $state("");
  let body = $state("");
  // Seeded once from the repository's default branch; the reader owns it after.
  let base = $state((() => defaultBase)());
  let draft = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);

  const ready = $derived(!!headBranch && title.trim().length > 0 && base.trim().length > 0 && base.trim() !== headBranch);

  async function submit() {
    if (!ready || busy) return;
    busy = true;
    error = null;
    try {
      const result = await confirmAndRunPrAction(
        repoPath,
        { kind: "create", title, body, base: base.trim(), draft: caps.supports_draft_pr ? draft : false },
        slug,
        { headBranch, headSha, forge },
      );
      if (!result) return;
      onCreated(`${result.output || `${prNoun} opened.`}${result.policy ? ` — ${verdictLabel(result.policy)}` : ""}`);
    } catch (err) {
      const copy = describeFailure({ verb: "open", object: `the ${prNounLower}` }, err);
      error = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
    } finally {
      busy = false;
    }
  }
</script>

<form
  data-pr-create
  class="mb-3 p-3 rounded-xl border border-edge bg-background/60 text-xs space-y-2"
  onsubmit={(event) => { event.preventDefault(); void submit(); }}
>
  {#if !headBranch}
    <div class="text-warn">HEAD is detached. Check out a branch to open a {prNounLower} from it.</div>
  {:else}
    <div class="text-meta text-textMuted font-mono">{headBranch} → <input class="gp-field inline-block w-40 text-meta!" data-size="sm" aria-label="Base branch" bind:value={base} disabled={busy} /></div>
    <input class="gp-field w-full" placeholder="Title" aria-label="{prNoun} title" bind:value={title} disabled={busy} />
    <textarea class="gp-field-multi w-full min-h-20 font-sans" placeholder="Description" aria-label="{prNoun} description" bind:value={body} disabled={busy}></textarea>
    <div class="flex items-center gap-3">
      {#if caps.supports_draft_pr}
        <label class="flex items-center gap-1.5 text-meta text-textMuted"><Checkbox ariaLabel="Draft" checked={draft} disabled={busy} onchange={(next) => (draft = next)} /> draft</label>
      {/if}
      <span class="flex-1"></span>
      <button type="button" class="gp-btn" data-size="sm" onclick={onCancel} disabled={busy}>Cancel</button>
      <button type="submit" class="gp-btn" data-variant="primary" data-size="sm" disabled={!ready || busy}>Open {prNounLower}…</button>
    </div>
  {/if}
  {#if error}<div class="gp-notice" data-tone="danger" role="alert">{error}</div>{/if}
</form>
