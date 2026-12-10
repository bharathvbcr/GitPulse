<script lang="ts">
  import { onMount, untrack } from "svelte";
  import { Check, ShieldAlert, X } from "@lucide/svelte";
  import { formatError } from "../ui/formatError";
  import { isTauri } from "../platform";
  import {
    listApprovalTickets,
    resolveApprovalTicket,
    vendorDisplayName,
    type ApprovalDecision,
    type ApprovalTicketSummary,
    type ResolveOutcome,
  } from "../desktop/agentGuards";

  let {
    active = true,
    pollIntervalMs = 2000,
    initialTickets = undefined,
    onresolved = undefined,
  }: {
    active?: boolean;
    pollIntervalMs?: number;
    initialTickets?: ApprovalTicketSummary[];
    onresolved?: (outcome: ResolveOutcome) => void;
  } = $props();

  let tickets = $state<ApprovalTicketSummary[]>(
    untrack(() => (initialTickets ? [...initialTickets] : [])),
  );
  let busyTicketId = $state<string | null>(null);
  let error = $state<string | null>(null);
  let disposed = false;

  function vendorBadgeClass(vendor: string): string {
    switch (vendor.toLowerCase()) {
      case "claude":
        return "border-info/35 bg-info/15 text-info";
      case "codex":
        return "border-ok/35 bg-ok/15 text-ok";
      case "cursor":
        return "border-warn/35 bg-warn/15 text-warn";
      case "antigravity":
      case "agy":
        return "border-accent/35 bg-accent/15 text-accent";
      default:
        return "border-edge bg-surfaceHover text-textMuted";
    }
  }

  async function refreshTickets(): Promise<void> {
    if (initialTickets !== undefined) return;
    if (!isTauri()) return;
    try {
      const next = await listApprovalTickets();
      if (disposed) return;
      tickets = next;
      error = null;
    } catch (cause) {
      if (disposed) return;
      error = formatError(cause);
    }
  }

  async function decide(ticket: ApprovalTicketSummary, decision: ApprovalDecision): Promise<void> {
    if (busyTicketId) return;
    busyTicketId = ticket.ticket_id;
    error = null;
    try {
      const outcome = await resolveApprovalTicket(ticket.ticket_id, decision);
      if (disposed) return;
      tickets = tickets.filter((item) => item.ticket_id !== ticket.ticket_id);
      onresolved?.(outcome);
      if (initialTickets === undefined) {
        void refreshTickets();
      }
    } catch (cause) {
      if (disposed) return;
      error = formatError(cause);
    } finally {
      if (!disposed) busyTicketId = null;
    }
  }

  onMount(() => {
    if (initialTickets !== undefined) {
      tickets = [...initialTickets];
    }
    return () => {
      disposed = true;
    };
  });

  $effect(() => {
    if (initialTickets !== undefined) {
      const seeded = initialTickets;
      untrack(() => {
        tickets = [...seeded];
      });
      return;
    }
    if (!active || !isTauri()) return;
    untrack(() => {
      void refreshTickets();
    });
    const timer = window.setInterval(() => {
      void refreshTickets();
    }, pollIntervalMs);
    return () => window.clearInterval(timer);
  });
</script>

{#if error || tickets.length > 0}
  <section
    class="flex flex-col gap-2 my-2"
    aria-label="Pending agent approvals"
    data-testid="approval-cards"
  >
    <div class="flex items-center justify-between gap-2">
      <div class="flex items-center gap-1.5 text-xs font-medium text-text">
        <ShieldAlert size={14} class="text-warn shrink-0" />
        <span>Pending approvals</span>
        {#if tickets.length > 0}
          <span
            class="rounded-full border border-warn/35 bg-warn/15 px-1.5 py-0.5 text-[11px] font-medium text-warn"
            data-testid="approval-cards-count"
          >
            {tickets.length}
          </span>
        {/if}
      </div>
    </div>

    {#if error}
      <div
        role="alert"
        class="rounded border border-danger/35 bg-danger/10 px-2.5 py-1.5 text-micro text-danger"
      >
        {error}
      </div>
    {/if}

    {#each tickets as ticket (ticket.ticket_id)}
      <article
        class="gp-card p-3 flex flex-col gap-2 border-l-2 border-l-warn"
        data-testid={`approval-card-${ticket.ticket_id}`}
        data-vendor={ticket.vendor}
      >
        <div class="flex items-start justify-between gap-2 flex-wrap">
          <div class="flex items-center gap-1.5 min-w-0 flex-wrap">
            <span
              class={`rounded border px-1.5 py-0.5 text-[11px] font-medium ${vendorBadgeClass(ticket.vendor)}`}
              data-testid={`approval-vendor-${ticket.ticket_id}`}
            >
              {vendorDisplayName(ticket.vendor)}
            </span>
            <span class="rounded border border-edge bg-surfaceHover px-1.5 py-0.5 font-mono text-[11px] text-text">
              {ticket.tool_name}
            </span>
          </div>
          <div class="flex items-center gap-1.5 shrink-0">
            <button
              type="button"
              class="gp-btn inline-flex items-center gap-1 border-ok/40 bg-ok/15 text-ok hover:bg-ok/25"
              data-size="sm"
              disabled={busyTicketId === ticket.ticket_id}
              onclick={() => void decide(ticket, "allow_once")}
              data-testid={`approval-allow-${ticket.ticket_id}`}
            >
              <Check size={12} />
              Allow once
            </button>
            <button
              type="button"
              class="gp-btn inline-flex items-center gap-1 border-danger/40 bg-danger/15 text-danger hover:bg-danger/25"
              data-size="sm"
              disabled={busyTicketId === ticket.ticket_id}
              onclick={() => void decide(ticket, "deny")}
              data-testid={`approval-deny-${ticket.ticket_id}`}
            >
              <X size={12} />
              Deny
            </button>
          </div>
        </div>

        <code
          class="block rounded bg-surfaceHover/70 px-2 py-1.5 font-mono text-xs text-text break-all"
          data-testid={`approval-summary-${ticket.ticket_id}`}
        >
          {ticket.tool_summary}
        </code>

        <div class="flex items-center justify-between gap-2 text-micro text-textMuted flex-wrap">
          <span class="truncate" title={ticket.cwd}>Worktree: {ticket.cwd}</span>
          <span class="font-mono text-[10px]">Session {ticket.session_id.slice(0, 8)}</span>
        </div>
      </article>
    {/each}
  </section>
{/if}
