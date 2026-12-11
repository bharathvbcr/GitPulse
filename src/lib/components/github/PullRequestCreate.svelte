<script lang="ts">
  import Checkbox from "../Checkbox.svelte";
  /**
   * Opens a pull request from the current branch with `gh pr create`.
   *
   * The backend always passes `--head`, so gh never pushes or forks. When the
   * branch is unpushed (no upstream or ahead of upstream), the reader can opt
   * into pushing it first through `repoStore.push` (preserving secret scanning
   * and push policies) before `confirmAndRunPrAction` opens the PR.
   */
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { invoke } from "../../ipc/invoke";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import { verdictLabel } from "../../stores/harnessStore";
  import { repoStore } from "../../stores/repoStore";
  import { confirmAndRunPrAction } from "../../github/prActions";

  let {
    repoPath,
    slug,
    headBranch,
    defaultBase,
    headNeedsPush = false,
    onCreated,
    onCancel,
  }: {
    repoPath: string;
    slug: string;
    /** Null when HEAD is detached: there is nothing to open a PR from. */
    headBranch: string | null;
    defaultBase: string;
    /** True when the current branch has no upstream or has unpushed commits. */
    headNeedsPush?: boolean;
    onCreated: (message: string) => void;
    onCancel: () => void;
  } = $props();

  let title = $state("");
  let body = $state("");
  // Seeded once from the repository's default branch; the reader owns it after.
  let base = $state((() => defaultBase)());
  let reviewersInput = $state("");
  let labelsInput = $state("");
  let draft = $state(false);
  let pushBeforeCreate = $state((() => headNeedsPush)());
  let busy = $state(false);
  let error = $state<string | null>(null);
  let templateInflight: AsyncGuard | null = null;

  function parseTagList(raw: string): string[] {
    return raw
      .split(",")
      .map((item) => item.trim())
      .filter((item) => item.length > 0);
  }

  $effect(() => {
    const path = repoPath;
    if (!path) return;
    templateInflight?.cancel();
    const guard = createAsyncGuard();
    templateInflight = guard;
    void (async () => {
      try {
        const template = await invoke<string>("cmd_get_file_content", {
          repoPath: path,
          filePath: ".github/PULL_REQUEST_TEMPLATE.md",
          commitId: null,
        });
        if (guard.isLive() && !body.trim() && template.trim()) {
          body = template;
        }
      } catch {
        // Missing template or unreadable file is normal; leave description blank.
      }
    })();
    return () => guard.cancel();
  });

  const ready = $derived(!!headBranch && title.trim().length > 0 && base.trim().length > 0 && base.trim() !== headBranch);

  async function submit() {
    if (!ready || busy || !headBranch) return;
    busy = true;
    error = null;
    try {
      if (headNeedsPush && pushBeforeCreate) {
        const target = repoStore.captureTarget() ?? undefined;
        const pushed = await repoStore.push(undefined, headBranch, false, target);
        if (!pushed.ok) {
          throw pushed.cause ?? new Error(pushed.error ?? `Couldn't push ${headBranch}.`);
        }
      }
      const reviewers = parseTagList(reviewersInput);
      const labels = parseTagList(labelsInput);
      const result = await confirmAndRunPrAction(
        repoPath,
        {
          kind: "create",
          title,
          body,
          base: base.trim(),
          draft,
          ...(reviewers.length > 0 ? { reviewers } : {}),
          ...(labels.length > 0 ? { labels } : {}),
        },
        slug,
        { headBranch },
      );
      if (!result) return;
      onCreated(`${result.output || "Pull request opened."}${result.policy ? ` — ${verdictLabel(result.policy)}` : ""}`);
    } catch (err) {
      const copy = describeFailure({ verb: "open", object: "the pull request" }, err);
      error = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
    } finally {
      busy = false;
    }
  }
</script>

<form
  data-pr-create
  class="mb-3 p-3 rounded-xl border border-edge bg-background/60 text-xs space-y-2.5"
  onsubmit={(event) => { event.preventDefault(); void submit(); }}
>
  {#if !headBranch}
    <div class="text-warn">HEAD is detached. Check out a branch to open a pull request from it.</div>
  {:else}
    <div class="text-meta text-textMuted font-mono">{headBranch} → <input class="gp-field inline-block w-40 text-meta!" data-size="sm" aria-label="Base branch" bind:value={base} disabled={busy} /></div>
    {#if headNeedsPush}
      <label class="flex items-center gap-2 rounded-lg border border-edge bg-surface/60 px-2.5 py-1.5 text-meta text-textPrimary">
        <Checkbox
          ariaLabel="Push local branch before opening"
          checked={pushBeforeCreate}
          disabled={busy}
          onchange={(next) => (pushBeforeCreate = next)}
        />
        <span>Push local branch <span class="font-mono text-accent">{headBranch}</span> before opening</span>
      </label>
    {/if}
    <input class="gp-field w-full" placeholder="Title" aria-label="Pull request title" bind:value={title} disabled={busy} />
    <textarea class="gp-field-multi w-full min-h-24 font-sans" placeholder="Description" aria-label="Pull request description" bind:value={body} disabled={busy}></textarea>
    <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
      <label class="flex items-center gap-2 rounded-lg border border-edge bg-surface/60 px-2.5 py-1">
        <span class="text-micro text-textMuted shrink-0">Reviewers</span>
        <input
          class="w-full bg-transparent text-meta text-textPrimary placeholder:text-textMuted focus:outline-none"
          placeholder="Add reviewers…"
          aria-label="Pull request reviewers"
          bind:value={reviewersInput}
          disabled={busy}
        />
      </label>
      <label class="flex items-center gap-2 rounded-lg border border-edge bg-surface/60 px-2.5 py-1">
        <span class="text-micro text-textMuted shrink-0">Labels</span>
        <input
          class="w-full bg-transparent text-meta text-textPrimary placeholder:text-textMuted focus:outline-none"
          placeholder="Add labels…"
          aria-label="Pull request labels"
          bind:value={labelsInput}
          disabled={busy}
        />
      </label>
    </div>
    <div class="flex items-center gap-3 pt-1">
      <label class="flex items-center gap-1.5 text-meta text-textMuted"><Checkbox ariaLabel="Draft" checked={draft} disabled={busy} onchange={(next) => (draft = next)} /> draft</label>
      <span class="flex-1"></span>
      <button type="button" class="gp-btn" data-size="sm" onclick={onCancel} disabled={busy}>Cancel</button>
      <button type="submit" class="gp-btn" data-variant="primary" data-size="sm" disabled={!ready || busy}>Open pull request…</button>
    </div>
  {/if}
  {#if error}<div class="gp-notice" data-tone="danger" role="alert">{error}</div>{/if}
</form>
