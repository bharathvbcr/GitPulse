<script lang="ts">
  import { GitPullRequest } from "@lucide/svelte";
  import { prBadgeMeta } from "../../github/prLookup";
  import { prPopoverStore, togglePullRequestPopover } from "../../github/prPopoverStore";
  import type { PullRequestInfo } from "../../github/types";

  let {
    pr,
    repoPath,
    readAt = null,
    testId,
    extraClass = "",
    onBeforeOpen,
  }: {
    pr: PullRequestInfo;
    repoPath: string;
    readAt?: number | null;
    testId: string;
    extraClass?: string;
    onBeforeOpen?: () => void;
  } = $props();

  const badge = $derived(prBadgeMeta(pr, readAt));
</script>

<button
  type="button"
  class="gp-chip shrink-0 cursor-pointer {extraClass}"
  data-tone={badge.tone}
  data-kind="count"
  data-pr-badge
  data-testid={testId}
  aria-label="{badge.label}. Inspect pull request"
  aria-haspopup="dialog"
  aria-expanded={$prPopoverStore?.pr?.number === pr.number}
  title={badge.label}
  onclick={(e) => {
    onBeforeOpen?.();
    if (repoPath) togglePullRequestPopover(e, { repoPath, pr, readAt });
  }}
>
  <GitPullRequest size={10} aria-hidden="true" />
  <span class="font-mono tabular-nums" aria-hidden="true">{badge.text}</span>
</button>
