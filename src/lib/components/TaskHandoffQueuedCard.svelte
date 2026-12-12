<script lang="ts">
  /**
   * Live status card shown inside `TaskHandoffForm` when a task handoff is
   * waiting in the Host-Load Governor launch admission queue.
   */
  import type { QueuedLaunch } from "../stores/hostLoadStore";
  import { formatOrdinal, formatQueueWait, queuedBindingDescription } from "../health/hostLoad";

  let {
    ticket,
    elapsedSeconds,
    busy = false,
    onCancel,
    onAdmitAnyway,
  }: {
    ticket: QueuedLaunch;
    elapsedSeconds: number;
    busy?: boolean;
    onCancel: () => void;
    onAdmitAnyway: () => void;
  } = $props();
</script>

<div class="queued-card" role="status" data-testid="handoff-queued-card">
  <div class="queued-header">
    <div class="queued-title-row">
      <span class="queued-dot" aria-hidden="true"></span>
      <span class="queued-title">Queued for host load</span>
    </div>
    <span class="queued-badge" data-testid="handoff-queued-position">
      {formatOrdinal(ticket.position)} in queue · {formatQueueWait(elapsedSeconds)}
    </span>
  </div>
  <p class="queued-body" data-testid="handoff-queued-reason">
    {queuedBindingDescription(ticket)} This launch starts automatically when load clears. Closing this sheet keeps it queued.
  </p>
  <div class="queued-actions">
    <button
      type="button"
      class="gp-btn"
      disabled={busy}
      onclick={onCancel}
      data-testid="handoff-cancel-queue"
    >Cancel queue</button>
    <button
      type="button"
      class="gp-btn"
      disabled={busy}
      onclick={onAdmitAnyway}
      data-testid="handoff-admit-queued"
    >Admit anyway</button>
  </div>
</div>

<style>
  .queued-card{background:rgb(var(--c-warn) / 0.1);border:1px solid rgb(var(--c-warn) / 0.35);border-radius:var(--gp-r-lg, 10px);padding:12px;display:flex;flex-direction:column;gap:8px}
  .queued-header{display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap}
  .queued-title-row{display:flex;align-items:center;gap:6px}
  .queued-dot{width:8px;height:8px;border-radius:var(--gp-r-full);background:rgb(var(--c-warn));flex-shrink:0;animation:gp-queue-pulse calc(var(--gp-dur-emphasis) * 3) ease-in-out infinite}
  .queued-title{font-size:var(--text-xs);font-weight:600;color:rgb(var(--c-text))}
  .queued-badge{padding:2px 8px;border-radius:var(--gp-r-xs);background:rgb(var(--c-warn) / 0.15);border:1px solid rgb(var(--c-warn) / 0.35);color:rgb(var(--c-warn));font-size:var(--text-meta);font-weight:500;font-variant-numeric:tabular-nums}
  .queued-body{margin:0;font-size:var(--text-meta);color:rgb(var(--c-text-muted));line-height:1.5}
  .queued-actions{display:flex;align-items:center;gap:8px;padding-top:2px}
  @keyframes gp-queue-pulse{0%,100%{opacity:1}50%{opacity:0.4}}
</style>
