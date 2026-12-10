<script lang="ts">
  /**
   * The crash dialog: shown at most once per launch, in the main window, when
   * the last session ended in a crash and the person has not turned the offer
   * off. It shows an editable, redacted preview of what Waylode recorded.
   * Nothing leaves the machine until one of the two send buttons is pressed.
   *
   * Every way out closes it here, even when the backend cannot record the
   * answer: a dialog that stays open because of a bookkeeping failure is worse
   * than one that may be offered again at the next launch, and says so.
   */
  import { onMount } from "svelte";
  import { AlertTriangle, X } from "@lucide/svelte";
  import { interfaceStore } from "../stores/interfaceStore";
  import { toastStore } from "../stores/toastStore";
  import { modStore } from "../mods/modStore";
  import { crashDeps as deps } from "../diagnostics/crashIpc";
  import { describeError } from "../ui/copy/describeFailure";
  import { trapFocus } from "../ui/focusTrap";
  import { portal } from "../dom/portal";
  import { LAYERS } from "../ui/layers";
  import Checkbox from "./Checkbox.svelte";
  import {
    buildReport,
    commentOnIssue,
    crashHeadline,
    crashSummary,
    defaultTitle,
    isQuietCrash,
    loadPendingCrash,
    loadPreflight,
    openInBrowser as openReportInBrowser,
    payloadProblem,
    postBlockedReason,
    postPayload,
    postToUpstream,
    resolveCrash,
    withLogs,
    type CrashReportView,
    type IssueHit,
    type Preflight,
    type SafeModeStatus,
  } from "../diagnostics/crashReport";

  let view = $state<CrashReportView | null>(null);
  let title = $state("");
  let text = $state("");
  let includeLogs = $state(false);
  /** The compact notice for a quiet crash opens the full dialog on request. */
  let expanded = $state(false);
  let step = $state<"review" | "confirm-post">("review");
  let busy = $state(false);
  let error = $state<string | null>(null);
  let preflight = $state<Preflight | null>(null);
  let postAnyway = $state(false);
  let bundleNote = $state<string | null>(null);
  let safeMode = $state<SafeModeStatus | null>(null);

  const quiet = $derived(view ? isQuietCrash(view.marker) : false);
  const open = $derived(view !== null && (!quiet || expanded));
  const outgoing = $derived(view ? postPayload(view, title, text) : null);
  const problem = $derived(outgoing ? payloadProblem(outgoing) : null);
  const blocked = $derived(preflight?.blocked ?? (view ? postBlockedReason(view.marker) : null));
  const hits = $derived(preflight?.duplicates.status === "found" ? preflight.duplicates.hits : []);
  /** Posting waits for the duplicate answer, and for "Post anyway" when there is one. */
  const mayPost = $derived(
    !!preflight && !blocked && !problem && (hits.length === 0 || postAnyway),
  );

  onMount(() => {
    // Only the main window mounts this, and only once per launch.
    void (async () => {
      try {
        safeMode = await deps.safeMode();
      } catch (failure) {
        toastStore.warning(
          "Couldn't tell whether Waylode started in safe mode: " +
            describeError(failure, "crash-report"),
        );
      }
    })();
    void (async () => {
      try {
        const pending = await loadPendingCrash(deps, $interfaceStore.offerCrashReports);
        if (!pending) return;
        view = pending;
        title = defaultTitle(pending);
        text = buildReport(pending, { includeLogs: false });
      } catch (failure) {
        // A crash we could not read is not "no crash": say so, once.
        toastStore.error(
          "Couldn't read the last crash report: " + describeError(failure, "crash-report"),
        );
      }
    })();
  });

  function close() {
    view = null;
    expanded = false;
    step = "review";
    preflight = null;
    postAnyway = false;
    bundleNote = null;
    error = null;
  }

  function toggleLogs(next: boolean) {
    if (!view) return;
    includeLogs = next;
    text = withLogs(text, view, next);
  }

  /** Records the answer, and closes whether or not it could be recorded. */
  async function resolve(dontAskAgain: boolean) {
    if (!view || busy) return;
    busy = true;
    try {
      await resolveCrash(deps, view, dontAskAgain);
    } catch (failure) {
      toastStore.warning(
        "Couldn't record your answer (" +
          describeError(failure, "crash-report") +
          "). The report was closed here and may be offered again at the next launch.",
      );
    } finally {
      busy = false;
      close();
    }
  }

  async function openInBrowser() {
    if (!view || busy) return;
    busy = true;
    error = null;
    try {
      const { copied, recorded } = await openReportInBrowser(deps, view, title, text);
      toastStore.info(
        copied
          ? "The full report is on your clipboard. Paste it into the issue form."
          : "The issue form is open, but the clipboard was unavailable, so the form holds only a shortened report.",
      );
      if (!recorded) {
        toastStore.warning(
          "Couldn't record that the report was opened, so it may be offered again at the next launch.",
        );
      }
      close();
    } catch (failure) {
      error = describeError(failure, "crash-report");
    } finally {
      busy = false;
    }
  }

  async function review() {
    if (!view) return;
    step = "confirm-post";
    postAnyway = false;
    preflight = null;
    error = null;
    const shown = view;
    const answer = await loadPreflight(deps, shown);
    if (view === shown) preflight = answer;
  }

  async function post() {
    if (!view || !outgoing || !mayPost || busy) return;
    busy = true;
    error = null;
    try {
      const outcome = await postToUpstream(deps, view, title, text);
      toastStore.success(
        outcome.already_posted
          ? "This report was already posted: " + outcome.url
          : outcome.url
            ? "Crash report posted: " + outcome.url
            : "Crash report posted.",
      );
      close();
    } catch (failure) {
      error = describeError(failure, "crash-report");
      step = "review";
    } finally {
      busy = false;
    }
  }

  async function plusOne(hit: IssueHit) {
    if (!view || busy) return;
    busy = true;
    error = null;
    try {
      const url = await commentOnIssue(deps, view, hit.number);
      toastStore.success(url ? "Comment added: " + url : "Comment added to #" + hit.number + ".");
      close();
    } catch (failure) {
      error = describeError(failure, "crash-report");
    } finally {
      busy = false;
    }
  }

  async function openIssue(hit: IssueHit) {
    try {
      await deps.open(hit.url);
    } catch (failure) {
      error = describeError(failure, "crash-report");
    }
  }

  async function attachBundle() {
    if (!view || busy) return;
    busy = true;
    error = null;
    try {
      const bundle = await deps.bundle({ signature: view.signature });
      bundleNote =
        "Saved " +
        bundle.path +
        " (" +
        bundle.redacted_count +
        " secret(s) redacted) and opened its folder. Drag the file into the issue: the posting tool cannot attach files.";
    } catch (failure) {
      error = describeError(failure, "crash-report");
    } finally {
      busy = false;
    }
  }

  async function startNormally() {
    try {
      const after = await deps.clearSafeMode();
      if (after.active) {
        // Safe mode the person asked for (a flag or WAYLODE_SAFE_MODE) is not
        // this button's to end; the backend left it on and says why.
        safeMode = after;
        toastStore.info(
          after.reason ??
            "Safe mode was requested at launch and stays on until Waylode is restarted without it.",
        );
        return;
      }
      await modStore.setSafeMode(false);
      safeMode = { active: false, reason: null };
      toastStore.info(
        "Safe mode is off. Restart Waylode to bring back everything that was skipped.",
      );
    } catch (failure) {
      toastStore.error("Couldn't leave safe mode: " + describeError(failure, "crash-report"));
    }
  }
</script>

{#if safeMode?.active}
  <div
    class="fixed top-2 left-1/2 -translate-x-1/2 gp-card p-3 flex items-center gap-3 text-xs shadow-float max-w-xl"
    style="z-index: {LAYERS.MODAL}"
    role="status"
    data-testid="crash-safe-mode-banner"
  >
    <AlertTriangle size={16} class="text-warning shrink-0" />
    <span class="text-textMuted">
      {safeMode.reason ?? "Waylode started in safe mode after repeated crashes."}
    </span>
    <button type="button" class="gp-btn" data-size="sm" onclick={startNormally}>
      Start normally
    </button>
  </div>
{/if}

{#if view && quiet && !expanded}
  <div
    class="fixed bottom-4 right-4 gp-card p-3 flex items-center gap-3 text-xs shadow-float max-w-sm"
    style="z-index: {LAYERS.MODAL}"
    role="status"
    data-testid="crash-report-notice"
  >
    <span class="text-textMuted">{crashHeadline(view.marker)}.</span>
    <button type="button" class="gp-btn" data-size="sm" onclick={() => (expanded = true)}>
      Review
    </button>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      disabled={busy}
      onclick={() => resolve(false)}
    >
      Dismiss
    </button>
  </div>
{/if}

{#if view && open}
  <div
    use:portal={"body"}
    role="dialog"
    aria-modal="true"
    aria-labelledby="crash-report-title"
    aria-describedby="crash-report-description"
    class="gp-scrim bg-black/40 flex items-center justify-center p-4"
    style="z-index: {LAYERS.MODAL}"
    data-testid="crash-report-dialog"
  >
    <div
      use:trapFocus={{ autofocus: false }}
      class="gp-card w-full max-w-2xl max-h-[90vh] rounded-2xl shadow-float flex flex-col overflow-hidden text-textPrimary text-xs"
    >
      <div class="p-5 pb-3 flex items-start justify-between gap-3">
        <div>
          <h2 id="crash-report-title" class="flex items-center gap-2 text-base font-semibold">
            <AlertTriangle size={18} class="text-accent" />
            {crashHeadline(view.marker)}
          </h2>
          <p id="crash-report-description" class="mt-1.5 text-textMuted">
            {crashSummary(view.marker)}
          </p>
        </div>
        <button
          type="button"
          class="gp-icon-btn shrink-0"
          data-size="md"
          aria-label="Close without sending"
          disabled={busy}
          onclick={() => resolve(false)}
        >
          <X size={16} />
        </button>
      </div>

      <div class="px-5 pb-3 flex flex-col gap-3 overflow-y-auto">
        {#if step === "review"}
          <label class="flex flex-col gap-1">
            <span class="font-medium">Title (editable)</span>
            <input
              class="gp-field w-full"
              maxlength="256"
              spellcheck="false"
              bind:value={title}
              disabled={busy}
              data-testid="crash-report-title-input"
            />
          </label>
          <label class="flex flex-col gap-1">
            <span class="font-medium">
              {view.home_dir.trim().length >= 2
                ? "Report (editable; secrets are already removed and your home folder is shown as ~)"
                : "Report (editable; secrets are already removed and account folders such as /Users/name are shown as ~, but other local paths may still appear)"}
            </span>
            <textarea
              class="gp-field gp-field-multi font-mono text-micro min-h-[16rem] w-full"
              spellcheck="false"
              bind:value={text}
              disabled={busy}
              data-testid="crash-report-text"></textarea>
          </label>
          <Checkbox
            label="Include recent logs (up to 200 lines from the crashed session, redacted)"
            checked={includeLogs}
            disabled={busy}
            onchange={toggleLogs}
          />
          <div class="flex flex-col gap-1">
            <button
              type="button"
              class="gp-btn self-start"
              data-size="sm"
              disabled={busy}
              onclick={attachBundle}
              data-testid="crash-report-bundle"
            >
              Save a diagnostics bundle…
            </button>
            {#if bundleNote}
              <p class="text-textMuted" data-testid="crash-report-bundle-note">{bundleNote}</p>
            {/if}
          </div>
        {:else if outgoing}
          <p class="text-textMuted">
            This exact title and body will be posted to the Waylode issue tracker, using your own
            GitHub account through the <code>gh</code> command-line tool.
          </p>
          <div data-testid="crash-report-identity">
            {#if !preflight}
              <span class="text-textMuted">
                Checking which GitHub account will post and whether this crash was already reported…
              </span>
            {:else if preflight.identity}
              Will post as <strong>@{preflight.identity}</strong>
            {:else}
              <span class="text-warning">
                Couldn't tell which GitHub account will post{preflight.identity_error
                  ? ": " + preflight.identity_error
                  : ""}.
              </span>
            {/if}
          </div>
          {#if preflight}
            <div data-testid="crash-report-duplicates">
              {#if preflight.duplicates.status === "found"}
                <div class="font-medium">Already reported</div>
                <ul class="mt-1 flex flex-col gap-1">
                  {#each preflight.duplicates.hits as hit (hit.number)}
                    <li class="flex flex-wrap items-center gap-2">
                      <span>#{hit.number} {hit.title} ({hit.state.toLowerCase()})</span>
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        disabled={busy}
                        onclick={() => openIssue(hit)}
                      >
                        Open issue
                      </button>
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        disabled={busy}
                        onclick={() => plusOne(hit)}
                      >
                        Add a +1 comment
                      </button>
                    </li>
                  {/each}
                </ul>
                {#if !postAnyway}
                  <button
                    type="button"
                    class="gp-btn mt-2"
                    data-size="sm"
                    disabled={busy}
                    onclick={() => (postAnyway = true)}
                  >
                    Post anyway
                  </button>
                {/if}
              {:else if preflight.duplicates.status === "none"}
                <span class="text-textMuted">No similar report was found.</span>
              {:else}
                <span class="text-warning">
                  Couldn't check for duplicates{preflight.duplicates.reason
                    ? ": " + preflight.duplicates.reason
                    : ""}.
                </span>
              {/if}
            </div>
          {/if}
          {#if blocked}
            <p class="text-warning" role="status" data-testid="crash-report-blocked">
              {blocked} Use Open in browser instead.
            </p>
          {/if}
          <div>
            <div class="font-medium">Title</div>
            <pre
              class="gp-field whitespace-pre-wrap break-words"
              data-testid="crash-report-confirm-title">{outgoing.title}</pre>
          </div>
          <div>
            <div class="font-medium">Body</div>
            <pre
              class="gp-field gp-field-multi font-mono text-micro whitespace-pre-wrap break-words max-h-64 overflow-auto"
              data-testid="crash-report-confirm-body">{outgoing.body}</pre>
          </div>
        {/if}
        {#if problem && step === "review"}
          <p class="text-warning" role="status">A post would be refused: {problem}</p>
        {/if}
        {#if error}
          <p class="text-danger" role="alert" data-testid="crash-report-error">{error}</p>
        {/if}
      </div>

      <div class="p-5 pt-3 flex flex-wrap items-center justify-between gap-2">
        <div class="flex gap-2">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={busy}
            onclick={() => resolve(false)}
          >
            Don't send
          </button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={busy}
            onclick={() => resolve(true)}
          >
            Don't ask again for this crash
          </button>
        </div>
        <div class="flex gap-2">
          {#if step === "review"}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={busy || !text.trim()}
              onclick={openInBrowser}
            >
              Open in browser
            </button>
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              disabled={busy || !!problem || !!blocked}
              onclick={review}
            >
              Post with my GitHub account…
            </button>
          {:else}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={busy}
              onclick={() => (step = "review")}
            >
              Back
            </button>
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              disabled={busy || !mayPost}
              onclick={post}
            >
              Post this issue
            </button>
          {/if}
        </div>
      </div>
    </div>
  </div>
{/if}
