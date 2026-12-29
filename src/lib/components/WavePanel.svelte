<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { onDestroy, onMount } from "svelte";
  import Checkbox from "./Checkbox.svelte";
  import { createSurfaceActivity } from "../runtime/surfaceActivity";
  import { getRepository } from "../workbench/client";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { priorityLabel } from "../workbench/taskOrganize";
  import { plural } from "../format";
  import { beginWave, currentWave, leftoverWave, resumeLeftover, stopLeftover, stopUnreadable, WaveChecksRefused, type LeftoverWave } from "../workbench/waveHost";
  import AutoVerifyQuestion from "./AutoVerifyQuestion.svelte";
  import type { UnreadableWave } from "../workbench/waveStore";
  import { DEFAULT_WAVES, DEFAULT_WAVE_SIZE, MAX_WAVES, MAX_WAVE_SIZE, clampWaveSize, clampWaves, type MemberPhase, type WaveRecord, type WaveRunner } from "../workbench/waveLaunch";

  /**
   * Run the board in waves: launch the top N suggested tasks, wait for each to
   * be verified, merge the passing ones one at a time, then launch the next N.
   * It only drives `waveHost`; the wave itself outlives this panel (closing
   * it does not stop it). A wave a restart left on the cards it was working on
   * waits here: it goes on when the person presses Resume, and not before.
   */
  interface Props {
    repositoryId: string | null;
    /** The Suggest next panel's priority filter (a level 0-3, or "all"); a wave asks Manvi for suggestions with the same one. */
    maxPriority?: number | "all";
    /** Whether this panel's surface is currently visible/active. */
    active?: boolean;
  }
  let { repositoryId, maxPriority = "all", active = true }: Props = $props();
  const surface = createSurfaceActivity(() => active);

  let size = $state(DEFAULT_WAVE_SIZE);
  let waves = $state(DEFAULT_WAVES);
  /** Raw: it is compared with the wave it was set to, and a proxy of it is never that one. */
  let runner = $state.raw<WaveRunner | null>(currentWave());
  let record = $state<WaveRecord | null>(currentWave()?.record() ?? null);
  let error = $state("");
  /** A start was refused because the question about checks has no answer yet. */
  let asks = $state(false);
  let partial = $state(false);
  /** A wave the board says is running that nothing here runs: only shown, until the person answers. */
  let left = $state<LeftoverWave | null>(null);
  /** Cards marked with a wave whose record cannot be read: it can be stopped, not resumed. */
  let unreadable = $state<readonly UnreadableWave[]>([]);
  let busy = $state(false);
  /** A stop was pressed and the wave has not settled: a merge in flight is let finish first. */
  let stopping = $state(false);
  let acceptUnchecked = $state(false);
  let overridePreflight = $state(false);
  let names = $state<Record<string, string>>({});
  let disposed = false;

  /** "Couldn't <verb> <object>. <Reason>." for an error line. */
  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  const running = $derived(record?.state === "running");
  /** Something was left running and the person has not answered for it yet. */
  const waiting = $derived(left !== null || unreadable.length > 0);
  /** The wave on screen belongs to another repository than the board being looked at. */
  const foreign = $derived(record !== null && record.repositoryId !== repositoryId);
  const nameOf = (id: string | null) => (id ? names[id] ?? id : "no repository");
  const LABELS: Record<MemberPhase, string> = {
    launching: "Starting", running: "Agent working", verifying: "Verifying", ready: "Verified, waiting to merge",
    merging: "Merging", verifying_merge: "Verifying the merge", merged: "Merged", held: "Held for review", stopped: "Stopped",
  };
  const STATES: Record<WaveRecord["state"], string> = {
    running: "Running", done: "Finished", cancelled: "Stopped", halted: "Halted after a failed re-verify", failed: "Stopped: its state couldn't be kept", refused: "Refused to start from a partial ranking",
  };

  function watch(next: WaveRunner) {
    runner = next; record = next.record();
    void next.finished.then((done) => {
      if (disposed || runner !== next) return;
      record = done;
      // Its last word may not have reached the cards, which then still say it is running.
      if (done.state === "failed") void look();
    });
  }

  $effect(() => {
    const watching = runner;
    if (!watching || !running) return;
    // Stops while the surface or window is hidden and catches up immediately when shown.
    return surface.createAdaptiveTimer(() => {
      if (!runner || runner !== watching || disposed) return;
      record = watching.record();
    }, 1000, { immediate: true });
  });

  $effect(() => {
    const watching = runner;
    if (!stopping || !watching) return;
    return surface.createAdaptiveTimer(() => {
      if (!disposed && runner === watching) record = watching.record();
    }, 250, { immediate: true });
  });
  /** Names the repositories a wave and this board belong to; an unread name falls back to its id, never to another repository's. */
  const asked = new Set<string>();
  function learnName(id: string) {
    if (asked.has(id)) return;
    asked.add(id);
    void getRepository(id).then((found) => { if (!disposed) names[id] = found.name; }, () => { asked.delete(id); });
  }
  $effect(() => {
    if (repositoryId) learnName(repositoryId);
    if (record) learnName(record.repositoryId);
    if (left) learnName(left.record.repositoryId);
  });

  /** Reads what a restart left; starts nothing. */
  async function look() {
    try {
      const found = await leftoverWave();
      if (disposed) return;
      partial = !found.complete;
      left = found.left; unreadable = found.unreadable;
      // Another panel may have started or resumed the wave that runs now.
      const now = currentWave();
      if (now && now !== runner) watch(now);
    } catch (cause) { if (!disposed) error = failure("look for", "a wave left running", cause); }
  }

  onMount(() => {
    if (runner) watch(runner);
    void look();
  });
  onDestroy(() => { disposed = true; });

  async function start() {
    if (!repositoryId || busy || running || waiting) return;
    busy = true; error = ""; asks = false;
    try { watch(await beginWave({ repositoryId, n: clampWaveSize(size), waves: clampWaves(waves), acceptUnchecked, ...(overridePreflight ? { overridePreflight: true } : {}), ...(maxPriority === "all" ? {} : { maxPriority }) })); }
    catch (cause) {
      if (disposed) return;
      if (cause instanceof WaveChecksRefused && cause.state === "ask") asks = true;
      // A refusal is already a sentence that says what to do.
      else error = cause instanceof WaveChecksRefused ? cause.message : failure("start", "the wave", cause);
    }
    finally { if (!disposed) busy = false; }
  }
  async function resume() {
    if (!left || busy || running) return;
    busy = true; error = ""; asks = false;
    try { watch(await resumeLeftover(left)); left = null; }
    catch (cause) {
      if (disposed) return;
      if (cause instanceof WaveChecksRefused && cause.state === "ask") asks = true;
      // A refusal is already a sentence that says what to do.
      else error = cause instanceof WaveChecksRefused ? cause.message : failure("resume", "the wave", cause);
      await look();
    }
    finally { if (!disposed) busy = false; }
  }
  async function stopLeft() {
    if (!left || busy) return;
    busy = true; error = "";
    try { await stopLeftover(left); }
    catch (cause) { if (!disposed) error = failure("stop", "the wave", cause); }
    finally { if (!disposed) { await look(); busy = false; } }
  }
  async function clear() {
    if (busy || unreadable.length === 0) return;
    busy = true; error = "";
    try { await stopUnreadable(unreadable); }
    catch (cause) { if (!disposed) error = failure("stop", "the wave", cause); }
    finally { if (!disposed) { await look(); busy = false; } }
  }
  async function stop() {
    if (!runner || busy) return;
    busy = true; stopping = true;
    // Every wait but a merge ends at once; a merge in flight finishes or rolls back first, and the panel says so meanwhile.
    const settling = runner.cancel();
    try { await settling; if (!disposed && runner) record = runner.record(); }
    catch (cause) { if (!disposed) error = failure("stop", "the wave", cause); }
    finally { if (!disposed) { busy = false; stopping = false; } }
  }
</script>

<section class="wave gp-card" data-testid="wave-panel" aria-label="Run the board in waves">
  <div class="head">
    <h2>Run in waves <span class="repo" data-testid="wave-repo">{repositoryId ? `in ${nameOf(repositoryId)}` : "(choose a repository)"}</span></h2>
    <label>Tasks per wave
      <input class="gp-field" type="number" min="1" max={MAX_WAVE_SIZE} bind:value={size} disabled={running || busy} data-testid="wave-size" />
    </label>
    <label>Waves
      <input class="gp-field" type="number" min="1" max={MAX_WAVES} bind:value={waves} disabled={running || busy} data-testid="wave-count" />
    </label>
    <div title="Allow a wave to start from a ranking in which some tasks were not checked for a failed verification. A board whose links were not read is never launched from.">
      <Checkbox label="Allow unchecked ranking" checked={acceptUnchecked} disabled={running || busy} testId="wave-accept-unchecked" onchange={(next) => { acceptUnchecked = next; }} />
    </div>
    <div title="Override preflight conflict and unscoped-launch blocks for this wave.">
      <Checkbox label="Override preflight" checked={overridePreflight} disabled={running || busy} testId="wave-override-preflight" onchange={(next) => { overridePreflight = next; }} />
    </div>
    {#if running}
      <button type="button" class="gp-btn" data-size="sm" onclick={() => void stop()} disabled={busy} data-testid="wave-stop">Stop</button>
    {:else}
      <button type="button" class="gp-btn" data-variant="primary" data-size="sm" onclick={() => void start()} disabled={busy || !repositoryId || waiting} title={waiting ? "A wave was left running. Answer for it first." : repositoryId ? "Run the top suggested tasks, verify, merge the passing ones, then the next." : "Choose a repository board: a wave runs in one repository."} data-testid="wave-start">{busy ? "Starting…" : "Start"}</button>
    {/if}
  </div>
  <p class="note" data-testid="wave-priority">Asks for {maxPriority === "all" ? "tasks of any priority" : `tasks at priority ${priorityLabel(maxPriority)} or higher`}, as Suggest next does.</p>
  {#if stopping && record?.members.some((m) => m.phase === "merging" || m.phase === "verifying_merge")}<p class="note" role="status" data-testid="wave-stopping">Stopping after the current merge: it finishes or rolls back first, and nothing else is launched or merged.</p>{/if}
  {#if error}<p class="note" role="alert" data-testid="wave-error">{error}</p>{/if}
  <!-- Answering starts nothing: a wave begins only on its own button. -->
  {#if asks}<AutoVerifyQuestion onanswered={() => { asks = false; }} />{/if}
  {#if partial}<p class="note" role="status" data-testid="wave-partial">Not every task was read while looking for a wave left running, so none being shown is not proof there is none.</p>{/if}
  {#if left}
    <div class="left" data-testid="wave-left" role="group" aria-label="A wave was left running">
      <p class="note strong" role="status">A wave was left running in {nameOf(left.record.repositoryId)}</p>
      <p class="note">Waylode starts and merges nothing until you choose. <strong>Resume</strong> goes on where it stopped: tasks that had not started are started, each finished task is verified again at the commit it is at now, and the ones that pass are merged{left.record.batchesLeft > 0 ? `, and ${plural(left.record.batchesLeft, "more batch", "more batches")} of up to ${plural(left.record.n, "task")} follow` : ""}. <strong>Stop</strong> ends the wave and keeps the branches and worktrees. Nothing is pushed.</p>
      {#if left.record.acceptUnchecked}<p class="note" data-testid="wave-left-unchecked">Allow unchecked ranking was on for this wave and stays on.</p>{/if}
      <ul class="members">
        {#each left.members as member (member.taskId)}
          <li data-testid="wave-left-member" data-phase={member.phase}>
            <span class="title">{member.title}</span>
            <span class="phase">Was: {LABELS[member.phase]}</span>
            {#if member.head}<span class="detail"><code>{member.branch ?? "no branch"}</code> at <code title={member.head}>{member.head.slice(0, 12)}</code></span>{:else}<span class="detail">{member.note}</span>{/if}
          </li>
        {/each}
      </ul>
      <div class="actions">
        <button type="button" class="gp-btn" data-variant="primary" data-size="sm" onclick={() => void resume()} disabled={busy} data-testid="wave-left-resume">Resume</button>
        <button type="button" class="gp-btn" data-size="sm" onclick={() => void stopLeft()} disabled={busy} data-testid="wave-left-stop">Stop</button>
      </div>
    </div>
  {/if}
  {#if unreadable.length > 0}
    <div class="left" data-testid="wave-unreadable" role="group" aria-label="A wave was left running and can't be resumed">
      <p class="note strong" role="status">A wave was left running and can't be resumed</p>
      <p class="note">Waylode can't read what it kept about the wave on {unreadable.length === 1 ? "this task" : "these tasks"}, so nothing starts or merges for it. <strong>Stop</strong> takes the wave's mark off and keeps the branches and worktrees.</p>
      <ul class="members">
        {#each unreadable as card (card.taskId)}<li data-testid="wave-unreadable-card"><span class="title">{card.title}</span></li>{/each}
      </ul>
      <div class="actions"><button type="button" class="gp-btn" data-size="sm" onclick={() => void clear()} disabled={busy} data-testid="wave-unreadable-stop">Stop</button></div>
    </div>
  {/if}
  {#if record && foreign}
    <p class="note" role="status" data-testid="wave-foreign">A wave {running ? "is running" : "ran"} in {nameOf(record.repositoryId)}, not in {nameOf(repositoryId)}. Open that repository's board to follow it{running ? " or stop it here" : ""}.</p>
  {:else if record}
    <p class="note" role="status" data-testid="wave-state">{STATES[record.state]}: batch {record.batch}{record.batchesLeft > 0 && running ? `, ${record.batchesLeft} more after it` : ""}. Nothing is pushed.{record.note ? ` ${record.note}` : ""}</p>
    <ul class="members">
      {#each record.members as member (member.taskId)}
        <li data-testid="wave-member" data-phase={member.phase}>
          <span class="title">{member.title}</span>
          <span class="phase">{LABELS[member.phase]}</span>
          {#if member.detail}<span class="detail">{member.detail}</span>{/if}
        </li>
      {/each}
    </ul>
  {/if}
</section>

<style>
  .wave{margin:8px 14px 0;padding:10px 12px;display:flex;flex-direction:column;gap:8px}
  .head{display:flex;align-items:center;gap:8px;flex-wrap:wrap}
  h2{font-size:var(--text-xs);font-weight:600;margin:0;flex:1}
  label{font-size:var(--text-meta);display:flex;align-items:center;gap:6px}
  input{width:52px}
  .repo{font-weight:400;color:rgb(var(--c-text-muted))}
  .note{font-size:var(--text-meta);margin:0;color:rgb(var(--c-text-muted))}
  .left{display:flex;flex-direction:column;gap:8px}
  .strong{font-weight:600;color:rgb(var(--c-text))}
  .actions{display:flex;gap:8px}
  .members{list-style:none;margin:0;padding:0;display:flex;flex-direction:column;gap:4px}
  .members li{display:flex;flex-wrap:wrap;gap:4px 8px;align-items:baseline;font-size:var(--text-xs)}
  .title{font-weight:500;overflow-wrap:anywhere}
  .phase{font-size:var(--text-micro);padding:1px 5px;border-radius:var(--gp-r-xs);background:color-mix(in srgb,rgb(var(--c-accent)) 9%,transparent)}
  li[data-phase="held"] .phase{background:rgb(var(--c-danger) / .16);color:rgb(var(--c-danger))}
  .detail{font-size:var(--text-meta);color:rgb(var(--c-text-muted));overflow-wrap:anywhere}
</style>
