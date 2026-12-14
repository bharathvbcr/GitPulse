<script module lang="ts">
  import type { MountLoader } from "../LazyMount.svelte";

  /**
   * `PullRequestDetail` stays behind a second lazy boundary so opening the
   * passive quick popover never parses the full diff/review component unless
   * the user explicitly clicks "Load full details".
   */
  const loadPullRequestDetail: MountLoader = () => import("./PullRequestDetail.svelte");
</script>

<script lang="ts">
  import {
    ArrowUpRight,
    ExternalLink,
    FileDiff,
    GitPullRequest,
    X,
  } from "@lucide/svelte";
  import { portal } from "../../dom/portal";
  import { LAYERS } from "../../ui/layers";
  import {
    popover,
    popoverExit,
    restoreFocusTo,
    type DismissReason,
    type PopoverOptions,
  } from "../../ui/popover";
  import { openExternal } from "../../desktop/openExternal";
  import { openPullRequestInRemote } from "../../github/prNavigation";
  import { prBadgeMeta, repoSlugFromPrUrl } from "../../github/prLookup";
  import { closePullRequestPopover, prPopoverStore } from "../../github/prPopoverStore";
  import type { PullRequestInfo } from "../../github/types";
  import { formatAge } from "../../storage/format";
  import { toastStore } from "../../stores/toastStore";
  import { repoStore } from "../../stores/repoStore";
  import { reportPanelError } from "../../diagnostics/report";
  import LazyMount from "../LazyMount.svelte";

  let {
    open: openProp,
    anchor: anchorProp,
    repoPath: repoPathProp,
    pr: prProp,
    prs: prsProp,
    repoLabel: repoLabelProp,
    readAt: readAtProp,
    slug = "",
    insideSelector: insideSelectorProp,
    align: alignProp,
    place = "below",
    onClose: onCloseProp,
  }: {
    open?: boolean;
    anchor?: HTMLElement | null;
    repoPath?: string;
    pr?: PullRequestInfo | null;
    prs?: readonly PullRequestInfo[] | null;
    repoLabel?: string;
    readAt?: number | null;
    slug?: string;
    insideSelector?: string;
    align?: "start" | "end";
    place?: "below" | "above";
    onClose?: (reason?: DismissReason) => void;
  } = $props();

  const fromStore = $derived(openProp === undefined);
  const open = $derived(fromStore ? $prPopoverStore !== null : openProp);
  const anchor = $derived(fromStore ? ($prPopoverStore?.anchor ?? null) : (anchorProp ?? null));
  const repoPath = $derived(fromStore ? ($prPopoverStore?.repoPath ?? "") : (repoPathProp ?? ""));
  const pr = $derived(fromStore ? ($prPopoverStore?.pr ?? null) : (prProp ?? null));
  const prs = $derived(fromStore ? ($prPopoverStore?.prs ?? null) : (prsProp ?? null));
  const repoLabel = $derived(fromStore ? ($prPopoverStore?.repoLabel ?? "") : (repoLabelProp ?? ""));
  const readAt = $derived(fromStore ? ($prPopoverStore?.readAt ?? null) : (readAtProp ?? null));
  const align = $derived(fromStore ? ($prPopoverStore?.align ?? "start") : (alignProp ?? "start"));
  const insideSelector = $derived(
    fromStore
      ? ($prPopoverStore?.insideSelector ?? "[data-pr-popover], [data-pr-badge]")
      : insideSelectorProp,
  );
  const onClose = $derived(onCloseProp ?? (() => closePullRequestPopover()));

  let showFullDetail = $state(false);
  let lastPrKey = $state("");

  // Reset on-demand detail view whenever a different PR or closed state is shown.
  $effect(() => {
    const key = open && pr ? `${repoPath}#${pr.number}` : "";
    if (key !== lastPrKey) {
      lastPrKey = key;
      showFullDetail = false;
    }
  });

  const now = $derived(open ? Date.now() : 0);
  const badge = $derived(pr ? prBadgeMeta(pr, readAt, now) : null);
  const resolvedSlug = $derived(slug || (pr ? repoSlugFromPrUrl(pr.url) : ""));
  const readAgeText = $derived(readAt !== null ? `as of ${formatAge(readAt, now)}` : "");

  function dismiss(reason?: DismissReason) {
    const trigger = anchor;
    onClose(reason);
    restoreFocusTo(trigger);
  }

  async function jumpToRemote(prNumber: number) {
    onClose();
    await openPullRequestInRemote(repoPath, prNumber);
  }

  async function openOnGitHub(url: string) {
    try {
      await openExternal(url);
    } catch (err) {
      toastStore.error(reportPanelError("github", err));
    }
  }

  const popoverOptions = $derived<PopoverOptions>({
    anchor: anchor
      ? { kind: "element", element: anchor, gap: 6, place, align }
      : undefined,
    estimate: { width: showFullDetail ? 460 : 340, height: showFullDetail ? 420 : 210 },
    inset: 10,
    revision: `${pr?.number ?? "list"}:${showFullDetail ? "full" : "compact"}:${prs?.length ?? 0}`,
    dismiss: {
      inside: insideSelector,
      pointer: "pointerdown",
      contextmenu: true,
      scroll: true,
      resize: true,
      escape: "capture",
    },
    onDismiss: (reason) => dismiss(reason),
  });
</script>

{#if open && (pr || prs !== null)}
  <div
    use:portal={"body"}
    use:popover={popoverOptions}
    out:popoverExit
    class="fixed gp-menu gp-pop p-3 text-xs text-textPrimary shadow-lg focus:outline-hidden {showFullDetail
      ? 'w-[min(32rem,calc(100vw-24px))]'
      : 'w-[min(22rem,calc(100vw-24px))]'}"
    style="z-index: {LAYERS.MENU};"
    role="dialog"
    aria-label={pr
      ? `Pull request #${pr.number}`
      : `Pull requests for ${repoLabel || repoPath}`}
    data-testid="pr-quick-popover"
    data-pr-popover
  >
    {#if pr && badge}
      <div class="flex items-start justify-between gap-2">
        <div class="min-w-0 flex-1">
          <div class="flex items-center gap-1.5 flex-wrap">
            <GitPullRequest size={13} class="text-accent shrink-0" aria-hidden="true" />
            <span class="font-mono font-semibold text-textPrimary">#{pr.number}</span>
            {#if pr.is_draft}
              <span class="gp-chip" data-tone="neutral">draft</span>
            {/if}
            <span class="gp-chip" data-tone={badge.ciTone}>{badge.ciLabel}</span>
            <span class="gp-chip" data-tone={badge.reviewTone}>{badge.reviewLabel}</span>
          </div>
          <p class="mt-1.5 font-medium text-textPrimary leading-snug break-words">
            {pr.title}
          </p>
          <p class="mt-1 font-mono text-micro text-textMuted truncate" title="{pr.head_ref} → {pr.base_ref}">
            {pr.head_ref} → {pr.base_ref}
          </p>
          {#if readAgeText}
            <p class="mt-1 text-micro text-textMuted">Cached {readAgeText}</p>
          {/if}
        </div>
        <button
          type="button"
          class="gp-icon-btn shrink-0"
          data-size="sm"
          title="Close"
          aria-label="Close pull request preview"
          onclick={() => dismiss()}
        >
          <X size={12} aria-hidden="true" />
        </button>
      </div>

      <div class="mt-3 flex flex-wrap items-center gap-1.5">
        <button
          type="button"
          class="gp-btn"
          data-tone="accent"
          data-size="sm"
          data-testid="pr-popover-open-remote"
          onclick={() => void jumpToRemote(pr.number)}
        >
          <ArrowUpRight size={12} aria-hidden="true" />
          <span>Open in Remote</span>
        </button>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-testid="pr-popover-open-github"
          onclick={() => void openOnGitHub(pr.url)}
        >
          <ExternalLink size={12} aria-hidden="true" />
          <span>Open on GitHub</span>
        </button>
        {#if !showFullDetail}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="pr-popover-load-detail"
            onclick={() => (showFullDetail = true)}
          >
            <FileDiff size={12} aria-hidden="true" />
            <span>Load full details</span>
          </button>
        {/if}
      </div>

      {#if showFullDetail}
        <div class="mt-3 max-h-[55vh] overflow-y-auto pt-2">
          <LazyMount
            load={loadPullRequestDetail}
            name="Pull request details"
            props={{
              repoPath,
              number: pr.number,
              slug: resolvedSlug,
              onChanged: (message: string) => toastStore.success(message),
              onCheckedOut: (message: string) => {
                toastStore.success(message);
                void repoStore.refresh(repoPath);
              },
              onWorktreeOpened: (message: string) => toastStore.success(message),
            }}
          />
        </div>
      {/if}
    {:else if prs !== null}
      <div class="flex items-start justify-between gap-2">
        <div class="min-w-0">
          <div class="flex items-center gap-1.5">
            <GitPullRequest size={13} class="text-accent shrink-0" aria-hidden="true" />
            <span class="font-medium text-textPrimary truncate">{repoLabel || repoPath}</span>
          </div>
          {#if readAgeText}
            <p class="mt-0.5 text-micro text-textMuted">
              {prs.length} open · cached {readAgeText}
            </p>
          {/if}
        </div>
        <button
          type="button"
          class="gp-icon-btn shrink-0"
          data-size="sm"
          title="Close"
          aria-label="Close pull request list"
          onclick={() => dismiss()}
        >
          <X size={12} aria-hidden="true" />
        </button>
      </div>

      {#if prs.length === 0}
        <p class="mt-2.5 text-meta text-textMuted">
          No open pull requests were reported in the last read.
        </p>
      {:else}
        <ul class="mt-2.5 max-h-64 space-y-1.5 overflow-y-auto">
          {#each prs as item (item.number)}
            {@const itemBadge = prBadgeMeta(item, readAt, now)}
            <li class="gp-card p-2">
              <div class="flex items-start justify-between gap-2">
                <div class="min-w-0 flex-1">
                  <div class="flex items-center gap-1.5 flex-wrap">
                    <span class="font-mono font-semibold text-textPrimary">#{item.number}</span>
                    {#if item.is_draft}
                      <span class="gp-chip" data-tone="neutral">draft</span>
                    {/if}
                    <span class="gp-chip" data-tone={itemBadge.ciTone}>{itemBadge.ciLabel}</span>
                  </div>
                  <p class="mt-1 truncate text-textPrimary" title={item.title}>{item.title}</p>
                  <p class="mt-0.5 truncate font-mono text-micro text-textMuted">
                    {item.head_ref} → {item.base_ref}
                  </p>
                </div>
                <div class="flex items-center gap-1 shrink-0">
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-testid="fleet-pr-open-remote"
                    onclick={() => void jumpToRemote(item.number)}
                  >
                    Remote
                  </button>
                  <button
                    type="button"
                    class="gp-icon-btn"
                    data-size="sm"
                    title="Open on GitHub"
                    aria-label="Open PR #{item.number} on GitHub"
                    onclick={() => void openOnGitHub(item.url)}
                  >
                    <ExternalLink size={11} aria-hidden="true" />
                  </button>
                </div>
              </div>
            </li>
          {/each}
        </ul>
      {/if}
    {/if}
  </div>
{/if}
