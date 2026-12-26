<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * A pull request as one small chip, toned by its checks: `#12`. Hover or
   * focus shows its card, a click opens it in the app.
   *
   * `interactive={false}` draws a plain span for places that are already
   * inside a button (a branch row): a button may not hold another. Give the
   * row its own way to open the pull request there.
   */
  import GitPullRequest from "@lucide/svelte/icons/git-pull-request";
  import type { PullRequestInfo } from "../../github/types";
  import { ciFact, pullRequestLine } from "../../github/prPresentation";
  import { openPullRequest } from "../../github/openPullRequest";

  let {
    pr,
    repoPath,
    interactive = true,
    iconOnly = false,
    inline = false,
    class: className = "",
  }: {
    pr: PullRequestInfo;
    /** The checkout the pull request was read for; the card and the click use it. */
    repoPath: string;
    interactive?: boolean;
    iconOnly?: boolean;
    /** Sized for a line of text (a row), not standalone. */
    inline?: boolean;
    class?: string;
  } = $props();

  const label = $derived(pullRequestLine(pr));
  const attrs = $derived({
    "data-pr-chip": pr.number,
    "data-tip-pr": pr.number,
    "data-tip-pr-repo": repoPath,
    "data-tone": ciFact(pr.ci_status).tone,
    "data-size": inline ? "inline" : undefined,
  });

  function open(event: MouseEvent) {
    event.stopPropagation();
    void openPullRequest(pr.number, { repoPath, url: pr.url });
  }
</script>

{#snippet content()}
  <GitPullRequest size={inline ? 10 : 12} class="shrink-0" aria-hidden="true" />
  {#if !iconOnly}<span class="font-mono tabular-nums" aria-hidden="true">#{pr.number}</span>{/if}
{/snippet}

{#if interactive}
  <button
    type="button"
    class="gp-chip shrink-0 cursor-pointer {className}"
    {...attrs}
    aria-label="{label}. Open"
    onclick={open}
    ondblclick={(event) => event.stopPropagation()}
  >{@render content()}</button>
{:else}
  <span class="gp-chip shrink-0 {className}" {...attrs}>
    {@render content()}<span class="sr-only">{label}</span>
  </span>
{/if}
