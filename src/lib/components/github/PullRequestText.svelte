<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Plain text whose pull-request references are links: hover shows the card,
   * a click opens the pull request in the app. For text that is not Markdown
   * (a message a person typed, a notice, an ask); rendered Markdown gets the
   * same treatment in `files/markdownLinks.ts`.
   *
   * `repoPath` is the repository the text speaks about, never assumed to be
   * the open one. Without it, or without a read of it, the text is unchanged.
   */
  import { segmentPullRequestRefs } from "../../github/pullRequestRefs";
  import { knownFor } from "../../github/knownPullRequests";
  import { handlePullRequestLink } from "../../github/pullRequestLink";

  let { text, repoPath = null }: { text: string; repoPath?: string | null } = $props();

  const known = $derived(knownFor(repoPath));
  const segments = $derived(segmentPullRequestRefs(text, $known));
</script>

{#each segments as segment, index (index)}{#if segment.kind === "ref"}<a
      class="gp-pr-ref"
      href={segment.url}
      data-tip-pr={segment.number}
      data-tip-pr-repo={repoPath}
      onclick={handlePullRequestLink}
      onauxclick={handlePullRequestLink}
    >{segment.text}</a>{:else}{segment.text}{/if}{/each}
