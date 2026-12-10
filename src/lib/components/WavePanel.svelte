<script lang="ts">
  import { onDestroy, onMount } from "svelte";
  import Checkbox from "./Checkbox.svelte";
  import { createAdaptiveTimer } from "../runtime/adaptiveTimer";
  import { getRepository } from "../workbench/client";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { priorityLabel } from "../workbench/taskOrganize";
  import { beginWave, currentWave, resumeActiveWave } from "../workbench/waveHost";
  import {
    DEFAULT_WAVES,
    DEFAULT_WAVE_SIZE,
    MAX_WAVES,
    MAX_WAVE_SIZE,
    clampWaveSize,
    clampWaves,
    type MemberPhase,
    type WaveRecord,
    type WaveRunner,
  } from "../workbench/waveLaunch";

  /**
   * Run the board in waves: launch the top N suggested tasks, wait for each to
   * be verified, merge the passing ones one at a time, then launch the next N.
   * It only drives `waveHost`; the wave itself outlives this panel (closing
   * it does not stop it) and survives a restart on the cards it is working on.
   */
  interface Props {
    repositoryId: string | null;
    /** The Suggest next panel's priority filter (a level 0-3, or "all"); a wave asks Manvi for suggestions with the same one. */
    maxPriority?: number | "all";
  }
  let { repositoryId, maxPriority = "all" }: Props = $props();

  let size = $state(DEFAULT_WAVE_SIZE);
  let waves = $state(DEFAULT_WAVES);
  let runner = $state<WaveRunner | null>(currentWave());
  let record = $state<WaveRecord | null>(currentWave()?.record() ?? null);
  let error = $state("");
  let partial = $state(false);
  let busy = $state(false);
  /** A stop was pressed and the wave has not settled: a merge in flight is let finish first. */
  let stopping = $state(false);
  let acceptUnchecked = $state(false);
  let names = $state<Record<string, string>>({});
  let stopPoll: (() => void) | null = null;
  let disposed = false;

  /** "Couldn't <verb> <object>. <Reason>." for an error line. */
  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  const running = $derived(record?.state === "running");
  /** The wave on screen belongs to another repository than the board being looked at. */
  const foreign = $derived(record !== null && record.repositoryId !== repositoryId);
  const nameOf = (id: string | null) => (id ? (names[id] ?? id) : "no repository");
  const LABELS: Record<MemberPhase, string> = {
    launching: "Starting",
    running: "Agent working",
    verifying: "Verifying",
    ready: "Verified, waiting to merge",
    merging: "Merging",
    verifying_merge: "Verifying the merge",
    merged: "Merged",
    held: "Held for review",
    stopped: "Stopped",
  };
  const STATES: Record<WaveRecord["state"], string> = {
    running: "Running",
    done: "Finished",
    cancelled: "Stopped",
    halted: "Halted after a failed re-verify",
    failed: "Stopped: its state couldn't be kept",
    refused: "Refused to start from a partial ranking",
  };

  function watch(next: WaveRunner) {
    runner = next;
    record = next.record();
    stopPoll?.();
    // Stops while the window is hidden and catches up when it returns.
    stopPoll = createAdaptiveTimer(() => {
      if (!runner || disposed) return;
      record = runner.record();
      if (record.state !== "running") {
        stopPoll?.();
        stopPoll = null;
      }
    }, 1000);
    void next.finished.then((done) => {
      if (!disposed && runner === next) record = done;
    });
  }

  /** Names the repositories a wave and this board belong to; an unread name falls back to its id, never to another repository's. */
  // eslint-disable-next-line svelte/prefer-svelte-reactivity -- local or immutable-clone collection
  const asked = new Set<string>();
  function learnName(id: string) {
    if (asked.has(id)) return;
    asked.add(id);
    void getRepository(id).then(
      (found) => {
        if (!disposed) names[id] = found.name;
      },
      () => {
        asked.delete(id);
      },
    );
  }
  $effect(() => {
    if (repositoryId) learnName(repositoryId);
    if (record) learnName(record.repositoryId);
  });

  onMount(async () => {
    if (runner) {
      watch(runner);
      return;
    }
    try {
      const found = await resumeActiveWave();
      if (disposed) return;
      partial = !found.complete;
      if (found.runner) watch(found.runner);
    } catch (cause) {
      if (!disposed) error = failure("resume", "a wave left running", cause);
    }
  });
  onDestroy(() => {
    disposed = true;
    stopPoll?.();
  });

  async function start() {
    if (!repositoryId || busy || running) return;
    busy = true;
    error = "";
    try {
      watch(
        await beginWave({
          repositoryId,
          n: clampWaveSize(size),
          waves: clampWaves(waves),
          acceptUnchecked,
          ...(maxPriority === "all" ? {} : { maxPriority }),
        }),
      );
    } catch (cause) {
      if (!disposed) error = failure("start", "the wave", cause);
    } finally {
      if (!disposed) busy = false;
    }
  }
  async function stop() {
    if (!runner || busy) return;
    busy = true;
    stopping = true;
    // Every wait but a merge ends at once; a merge in flight finishes or rolls back first, and the panel says so meanwhile.
    const settling = runner.cancel();
    const watching = runner;
    const stopFollow = createAdaptiveTimer(() => {
      if (!disposed && runner === watching) record = watching.record();
    }, 250);
    try {
      await settling;
      if (!disposed && runner) record = runner.record();
    } catch (cause) {
      if (!disposed) error = failure("stop", "the wave", cause);
    } finally {
      stopFollow();
      if (!disposed) {
        busy = false;
        stopping = false;
      }
    }
  }
</script>

<section class="wave gp-card" data-testid="wave-panel" aria-label="Run the board in waves">
  <div class="head">
    <h2>
      Run in waves <span class="repo" data-testid="wave-repo">
        {repositoryId ? `in ${nameOf(repositoryId)}` : "(choose a repository)"}
      </span>
    </h2>
    <label>
      Tasks per wave
      <input
        class="gp-field"
        type="number"
        min="1"
        max={MAX_WAVE_SIZE}
        bind:value={size}
        disabled={running || busy}
        data-testid="wave-size"
      />
    </label>
    <label>
      Waves
      <input
        class="gp-field"
        type="number"
        min="1"
        max={MAX_WAVES}
        bind:value={waves}
        disabled={running || busy}
        data-testid="wave-count"
      />
    </label>
    <div
      title="Allow a wave to start from a ranking in which some tasks were not checked for a failed verification. A board whose links were not read is never launched from."
    >
      <Checkbox
        label="Allow unchecked ranking"
        checked={acceptUnchecked}
        disabled={running || busy}
        testId="wave-accept-unchecked"
        onchange={(next) => {
          acceptUnchecked = next;
        }}
      />
    </div>
    {#if running}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        onclick={() => void stop()}
        disabled={busy}
        data-testid="wave-stop"
      >
        Stop
      </button>
    {:else}
      <button
        type="button"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        onclick={() => void start()}
        disabled={busy || !repositoryId}
        title={repositoryId
          ? "Run the top suggested tasks, verify, merge the passing ones, then the next."
          : "Choose a repository board: a wave runs in one repository."}
        data-testid="wave-start"
      >
        {busy ? "Starting…" : "Start"}
      </button>
    {/if}
  </div>
  <p class="note" data-testid="wave-priority">
    Asks for {maxPriority === "all"
      ? "tasks of any priority"
      : `tasks at priority ${priorityLabel(maxPriority)} or higher`}, as Suggest next does.
  </p>
  {#if stopping && record?.members.some((m) => m.phase === "merging" || m.phase === "verifying_merge")}<p
      class="note"
      role="status"
      data-testid="wave-stopping"
    >
      Stopping after the current merge: it finishes or rolls back first, and nothing else is
      launched or merged.
    </p>{/if}
  {#if error}<p class="note" role="alert" data-testid="wave-error">{error}</p>{/if}
  {#if partial}<p class="note" role="status" data-testid="wave-partial">
      Not every task was read while looking for a wave left running, so none being shown is not
      proof there is none.
    </p>{/if}
  {#if record && foreign}
    <p class="note" role="status" data-testid="wave-foreign">
      A wave {running ? "is running" : "ran"} in {nameOf(record.repositoryId)}, not in {nameOf(
        repositoryId,
      )}. Open that repository's board to follow it{running ? " or stop it here" : ""}.
    </p>
  {:else if record}
    <p class="note" role="status" data-testid="wave-state">
      {STATES[record.state]}: batch {record.batch}{record.batchesLeft > 0 && running
        ? `, ${record.batchesLeft} more after it`
        : ""}. Nothing is pushed.{record.note ? ` ${record.note}` : ""}
    </p>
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
  .wave {
    margin: 8px 14px 0;
    padding: 10px 12px;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .head {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }
  h2 {
    font-size: var(--text-xs);
    font-weight: 600;
    margin: 0;
    flex: 1;
  }
  label {
    font-size: var(--text-meta);
    display: flex;
    align-items: center;
    gap: 6px;
  }
  input {
    width: 52px;
  }
  .repo {
    font-weight: 400;
    color: rgb(var(--c-text-muted));
  }
  .note {
    font-size: var(--text-meta);
    margin: 0;
    color: rgb(var(--c-text-muted));
  }
  .members {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .members li {
    display: flex;
    flex-wrap: wrap;
    gap: 4px 8px;
    align-items: baseline;
    font-size: var(--text-xs);
  }
  .title {
    font-weight: 500;
    overflow-wrap: anywhere;
  }
  .phase {
    font-size: var(--text-micro);
    padding: 1px 5px;
    border-radius: var(--gp-r-xs);
    background: color-mix(in srgb, rgb(var(--c-accent)) 9%, transparent);
  }
  li[data-phase="held"] .phase {
    background: rgb(var(--c-danger) / 0.16);
    color: rgb(var(--c-danger));
  }
  .detail {
    font-size: var(--text-meta);
    color: rgb(var(--c-text-muted));
    overflow-wrap: anywhere;
  }
</style>
