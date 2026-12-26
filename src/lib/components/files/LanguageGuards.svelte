<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!--
  Language checks for the text being edited: a one-line summary under the
  editor that opens into the findings, each with its line and, where there is
  one safe answer, a fix. The host owns the textarea and applies the edits.
-->
<script lang="ts">
  import { untrack } from "svelte";
  import type { TextEdit } from "../../files/editing/textEdit";
  import { guardPref } from "../../files/guards/guardPref";
  import {
    createGuardChecker,
    guardFixEdit,
    guardLines,
    guardSummary,
    hasLanguageGuards,
    type CheckedText,
  } from "../../files/guards/languageGuards";
  import type { GuardFinding } from "../../files/guards/types";

  let {
    path,
    text,
    disabled = false,
    onApply,
    onReveal,
    onLines,
  }: {
    path: string;
    /** The editor's current text. */
    text: string;
    /** True while the editor refuses changes, such as during a save. */
    disabled?: boolean;
    /** Makes a fix as one undoable edit. */
    onApply: (edit: TextEdit) => void;
    /** Selects the finding in the editor and scrolls to it. */
    onReveal: (start: number, end: number) => void;
    /** The worst severity per 1-based line, for the gutter. Empty while the marks would be stale. */
    onLines?: (lines: ReadonlyMap<number, string>) => void;
  } = $props();

  let report = $state.raw<CheckedText | null>(null);
  let open = $state(false);
  const listId = $props.id();

  const checker = createGuardChecker((next) => (report = next));
  const guarded = $derived(hasLanguageGuards(path));
  /** The report, unless it belongs to another file. */
  const shown = $derived(report?.path === path ? report : null);
  /** Offsets and line numbers hold only for the text that was checked. */
  const current = $derived(shown?.text === text ? shown : null);
  const findings = $derived(shown?.findings ?? []);

  $effect(() => {
    if (guarded && $guardPref) checker.check(path, text);
    else {
      checker.cancel();
      report = null;
    }
  });
  $effect(() => () => checker.cancel());

  $effect(() => {
    const lines = guardLines(current);
    untrack(() => onLines?.(lines));
  });

  const tone = (severity: string) =>
    severity === "error" ? "text-danger" : severity === "warning" ? "text-warn" : "text-textMuted";
  const label = (severity: string) =>
    severity === "error" ? "Error" : severity === "warning" ? "Warning" : "Style";

  function applyFix(finding: GuardFinding): void {
    const edit = current && guardFixEdit(current, finding, text);
    if (edit) onApply(edit);
  }
</script>

{#if guarded}
  <section class="shrink-0 bg-surface text-xs" aria-label="Language checks" data-testid="language-guards">
    <div class="flex items-center gap-2 px-3 py-1">
      <span class="min-w-0 flex-1 truncate text-textMuted" role="status">
        {#if !$guardPref}
          Language checks are off
        {:else if shown?.failed}
          <span class="text-warn">Couldn't run the language checks: {shown.failed}</span>
        {:else if shown?.skipped}
          {shown.skipped}
        {:else if !shown}
          Checking…
        {:else if findings.length === 0}
          No layout problems found
        {:else}
          <span class={tone(findings.some((f) => f.severity === "error") ? "error" : findings.some((f) => f.severity === "warning") ? "warning" : "style")}>
            {guardSummary(findings)}{shown.truncated ? " (only the first are listed)" : ""}
          </span>
        {/if}
      </span>
      {#if findings.length > 0}
        <button type="button" class="gp-btn" data-size="sm" aria-expanded={open} aria-controls={listId} onclick={() => (open = !open)}>
          {open ? "Hide" : "Show"}
        </button>
      {/if}
      <button type="button" class="gp-btn" data-size="sm" onclick={() => guardPref.set(!$guardPref)}>
        {$guardPref ? "Turn checks off" : "Turn checks on"}
      </button>
    </div>
    {#if open && findings.length > 0}
      <ul id={listId} class="max-h-40 overflow-y-auto px-3 pb-2">
        {#each findings as finding (`${finding.rule}:${finding.start}:${finding.end}`)}
          <li class="flex items-start gap-2 py-1">
            <button
              type="button"
              class="flex min-w-0 flex-1 items-start gap-2 text-left hover:text-textPrimary disabled:opacity-60"
              disabled={!current}
              onclick={() => onReveal(finding.start, finding.end)}
            >
              <span class="shrink-0 font-semibold {tone(finding.severity)}">{label(finding.severity)}</span>
              <span class="shrink-0 font-mono text-textMuted">Line {finding.line}</span>
              <span class="min-w-0 wrap-break-word">{finding.message}</span>
            </button>
            {#if finding.fix}
              <button type="button" class="gp-btn shrink-0" data-size="sm" disabled={disabled || !current} onclick={() => applyFix(finding)}>
                {finding.fix.label}
              </button>
            {/if}
          </li>
        {/each}
      </ul>
    {/if}
  </section>
{/if}
