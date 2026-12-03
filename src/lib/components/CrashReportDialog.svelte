<script lang="ts">
  /**
   * The crash dialog: shown at most once per launch, in the main window, when
   * the last session ended in a crash and the person has not turned the offer
   * off. It shows an editable, redacted preview of what Waylode recorded.
   * Nothing leaves the machine until one of the two send buttons is pressed.
   */
  import { onMount } from "svelte";
  import { AlertTriangle, X } from "@lucide/svelte";
  import { interfaceStore } from "../stores/interfaceStore";
  import { toastStore } from "../stores/toastStore";
  import { crashDeps as deps } from "../diagnostics/crashIpc";
  import { describeError } from "../ui/copy/describeFailure";
  import { trapFocus } from "../ui/focusTrap";
  import { portal } from "../dom/portal";
  import { LAYERS } from "../ui/layers";
  import Checkbox from "./Checkbox.svelte";
  import {
    buildReport,
    crashHeadline,
    crashSummary,
    defaultTitle,
    loadPendingCrash,
    openInBrowser as openReportInBrowser,
    payloadProblem,
    postPayload,
    postToUpstream,
    resolveCrash,
    withLogs,
    type CrashReportView,
  } from "../diagnostics/crashReport";

  let view = $state<CrashReportView | null>(null);
  let title = $state("");
  let text = $state("");
  let includeLogs = $state(false);
  /** The compact notice for an unclean exit opens the full dialog on request. */
  let expanded = $state(false);
  let step = $state<"review" | "confirm-post">("review");
  let busy = $state(false);
  let error = $state<string | null>(null);

  const quiet = $derived(view?.marker.kind === "unclean_exit");
  const open = $derived(view !== null && (!quiet || expanded));
  const outgoing = $derived(view ? postPayload(view, title, text) : null);
  const problem = $derived(outgoing ? payloadProblem(outgoing) : null);

  onMount(() => {
    // Only the main window mounts this, and only once per launch.
    void (async () => {
      try {
        const pending = await loadPendingCrash(deps, $interfaceStore.offerCrashReports);
        if (!pending) return;
        view = pending;
        title = defaultTitle(pending);
        text = buildReport(pending, { includeLogs: false });
      } catch (failure) {
        // A crash we could not read is not "no crash": say so, once.
        toastStore.error("Could not read the last crash report: " + describeError(failure, "crash-report"));
      }
    })();
  });

  function toggleLogs(next: boolean) {
    if (!view) return;
    includeLogs = next;
    text = withLogs(text, view, next);
  }

  async function resolve(dontAskAgain: boolean) {
    if (!view || busy) return;
    busy = true;
    error = null;
    try {
      await resolveCrash(deps, view, dontAskAgain);
      view = null;
    } catch (failure) {
      error = describeError(failure, "crash-report");
    } finally {
      busy = false;
    }
  }

  async function openInBrowser() {
    if (!view || busy) return;
    busy = true;
    error = null;
    try {
      const { copied } = await openReportInBrowser(deps, view, title, text);
      toastStore.info(
        copied
          ? "The full report is on your clipboard. Paste it into the issue form."
          : "The issue form is open, but the clipboard was unavailable, so the form holds only a shortened report.",
      );
      view = null;
    } catch (failure) {
      error = describeError(failure, "crash-report");
    } finally {
      busy = false;
    }
  }

  async function post() {
    if (!view || !outgoing || problem || busy) return;
    busy = true;
    error = null;
    try {
      const url = await postToUpstream(deps, view, title, text);
      toastStore.success(url ? "Crash report posted: " + url : "Crash report posted.");
      view = null;
    } catch (failure) {
      error = describeError(failure, "crash-report");
      step = "review";
    } finally {
      busy = false;
    }
  }
</script>

{#if view && quiet && !expanded}
  <div
    class="fixed bottom-4 right-4 gp-card p-3 flex items-center gap-3 text-xs shadow-float max-w-sm"
    style="z-index: {LAYERS.MODAL}"
    role="status"
    data-testid="crash-report-notice"
  >
    <span class="text-textMuted">Waylode did not shut down cleanly last time.</span>
    <button type="button" class="gp-btn" data-size="sm" onclick={() => (expanded = true)}>Review</button>
    <button type="button" class="gp-btn" data-size="sm" disabled={busy} onclick={() => resolve(false)}>Dismiss</button>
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
            <AlertTriangle size={18} class="text-accent" /> {crashHeadline(view.marker.kind)}
          </h2>
          <p id="crash-report-description" class="mt-1.5 text-textMuted">{crashSummary(view.marker.kind)}</p>
        </div>
        <button type="button" class="gp-icon-btn shrink-0" data-size="md" aria-label="Close without sending" disabled={busy} onclick={() => resolve(false)}>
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
            <span class="font-medium">Report (editable; secrets are already removed and your home folder is shown as ~)</span>
            <textarea
              class="gp-field gp-field-multi font-mono text-micro min-h-[16rem] w-full"
              spellcheck="false"
              bind:value={text}
              disabled={busy}
              data-testid="crash-report-text"
            ></textarea>
          </label>
          <Checkbox
            label="Include recent logs (up to 200 lines from the crashed session, redacted)"
            checked={includeLogs}
            disabled={busy}
            onchange={toggleLogs}
          />
        {:else if outgoing}
          <p class="text-textMuted">
            This exact title and body will be posted to the Waylode issue tracker, using your own GitHub account through the <code>gh</code> command-line tool.
          </p>
          <div>
            <div class="font-medium">Title</div>
            <pre class="gp-field whitespace-pre-wrap break-words" data-testid="crash-report-confirm-title">{outgoing.title}</pre>
          </div>
          <div>
            <div class="font-medium">Body</div>
            <pre class="gp-field gp-field-multi font-mono text-micro whitespace-pre-wrap break-words max-h-64 overflow-auto" data-testid="crash-report-confirm-body">{outgoing.body}</pre>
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
          <button type="button" class="gp-btn" data-size="sm" disabled={busy} onclick={() => resolve(false)}>Don't send</button>
          <button type="button" class="gp-btn" data-size="sm" disabled={busy} onclick={() => resolve(true)}>Don't ask again for this crash</button>
        </div>
        <div class="flex gap-2">
          {#if step === "review"}
            <button type="button" class="gp-btn" data-size="sm" disabled={busy || !text.trim()} onclick={openInBrowser}>Open in browser</button>
            <button type="button" class="gp-btn" data-variant="primary" data-size="sm" disabled={busy || !!problem} onclick={() => (step = "confirm-post")}>Post with my GitHub account…</button>
          {:else}
            <button type="button" class="gp-btn" data-size="sm" disabled={busy} onclick={() => (step = "review")}>Back</button>
            <button type="button" class="gp-btn" data-variant="primary" data-size="sm" disabled={busy || !!problem} onclick={post}>Post this issue</button>
          {/if}
        </div>
      </div>
    </div>
  </div>
{/if}
