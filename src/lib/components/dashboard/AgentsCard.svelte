<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { get } from "svelte/store";
  import Bot from "@lucide/svelte/icons/bot";
  import DashboardCard from "./DashboardCard.svelte";
  import DashboardRow from "./DashboardRow.svelte";
  import SegmentBar from "./SegmentBar.svelte";
  import LauncherIcon from "../LauncherIcon.svelte";
  import { headerAgentPlane } from "../../agents/headerPlane";
  import { scopeToRepository, type AgentRow } from "../../agents/plane";
  import { probeFor, repoAgentPill } from "../../agents/repoAttention";
  import { setAgentsRepositoryScope } from "../../agents/scope";
  import { agentPlaneStore } from "../../agents/store";
  import { maviAgentRows } from "../../mavi/agentsRows";
  import { showMaviThread } from "../../mavi/navigate";
  import { maviStore } from "../../mavi/store.svelte";
  import { displayName, isCaseInsensitiveFs, sameRepo } from "../../repos/paths";
  import { formatAge } from "../../storage/format";
  import { interfaceStore } from "../../stores/interfaceStore";
  import { currentRepoPath } from "../../stores/repoStore";
  import { toastStore } from "../../stores/toastStore";
  import { sessionActivity } from "../../terminal/sessionActivity";
  import { focusTerminalSession } from "../../terminal/sessionFocus";
  import { terminalSessions } from "../../terminal/sessionRegistry";
  import type { TabKind } from "../../terminal/tabs";
  import { formatError } from "../../ui/formatError";
  import { agentKindLabel } from "../../work/agentWorktree";
  import { currentAgents, liveShortfall, threadState, type AgentState, type Segment } from "../../work/dashboard";

  /**
   * A snapshot of the agents at work in this repository: terminals and Mavi
   * threads in this window, and sessions the last read saw started elsewhere.
   * It reads what the header already keeps; the page's Refresh button is what
   * asks for a new sweep.
   */
  let { now }: { now: number } = $props();

  type Kind = AgentState | "outside";
  interface Entry { key: string; kind: TabKind; name: string; detail: string; state: Kind; word: string; at: number | null; open: () => void }

  const paths = { caseInsensitive: isCaseInsensitiveFs() };
  const repoPath = $derived($currentRepoPath ?? "");
  const pill = $derived(repoAgentPill({
    plane: $headerAgentPlane.plane, probes: $headerAgentPlane.probes, repoPath, paths, scanning: $agentPlaneStore.scanning,
  }));

  const KINDS: Readonly<Record<string, TabKind>> = {
    claude: "claude", "claude code": "claude", "claude-code": "claude", codex: "codex", grok: "grok", agy: "agy", antigravity: "agy", manvi: "manvi",
  };
  const markOf = (kind: string): TabKind => KINDS[kind.trim().toLowerCase()] ?? "shell";
  const WORD: Record<Kind, string> = { needs: "Needs you", running: "Running", idle: "Idle", outside: "Outside" };
  const TONE: Record<Kind, string> = { needs: "warn", running: "ok", idle: "neutral", outside: "info" };

  function openAgents(): void {
    setAgentsRepositoryScope(repoPath || null);
    interfaceStore.setAgentsOpen(true);
  }
  async function openRow(row: AgentRow): Promise<void> {
    const record = get(terminalSessions).find((session) => session.key === row.liveKey);
    if (!record) return openAgents();
    try {
      const outcome = await focusTerminalSession(record);
      if (!outcome.ok) openAgents();
    } catch (error) { toastStore.error(formatError(error)); }
  }

  const hosted = $derived.by((): Entry[] => {
    const titles = new Map($terminalSessions.map((session) => [session.key, session.title]));
    // Read on the minute clock, not subscribed: it ticks with every line of output.
    void now;
    const activity = get(sessionActivity);
    return currentAgents(scopeToRepository($headerAgentPlane.plane.roots, repoPath, paths)).map(({ row, state }) => {
      const name = agentKindLabel(row.launcher || row.kind) || "Agent";
      const title = row.liveKey ? titles.get(row.liveKey) : undefined;
      return {
        key: row.id, kind: markOf(row.launcher || row.kind), name: title || row.session || name,
        detail: [name, row.checkout].filter(Boolean).join(" · "), state,
        word: state === "needs" ? row.attentionLabel || WORD.needs : WORD[state],
        at: row.attentionAt ?? (row.sessionId ? activity.get(row.sessionId)?.lastOutputAt ?? null : null),
        open: () => void openRow(row),
      };
    });
  });

  const threads = $derived.by((): Entry[] =>
    maviAgentRows(maviStore.records, (record) => maviStore.summaryOf(record), (record) => maviStore.status(record), {
      filter: "live", scope: repoPath || null, sameRepo: (a, b) => sameRepo(a, b, paths),
    }).map((thread) => {
      const state = threadState(thread);
      return {
        key: `mavi:${thread.key}`, kind: "claude" as const, name: thread.title, detail: `Manvi · ${thread.presence}`, state,
        word: thread.attention || WORD[state], at: thread.lastActivityAt, open: () => void showMaviThread(thread.key),
      };
    }));

  const live = $derived(repoPath ? probeFor($headerAgentPlane.probes, repoPath, paths)?.snapshot?.agents.live ?? null : null);
  const outside = $derived.by((): Entry[] => {
    const ours = new Set(maviStore.records.map((record) => record.conversationId).filter(Boolean));
    return (live?.worktrees ?? []).flatMap((worktree) =>
      worktree.sessions
        // `tree` marks a process this app launched: it is already one of the rows above.
        .filter((session) => !session.tree && !(session.session_id && ours.has(session.session_id)))
        .map((session) => ({
          key: `outside:${session.kind}:${session.pid}`, kind: markOf(session.kind), name: agentKindLabel(session.kind) || "Agent",
          detail: [displayName(worktree.path), session.status].filter(Boolean).join(" · "),
          state: "outside" as const, word: WORD.outside, at: null, open: openAgents,
        })));
  });

  const ORDER: readonly Kind[] = ["needs", "running", "idle", "outside"];
  const entries = $derived([...hosted, ...threads, ...outside].sort(
    (a, b) => ORDER.indexOf(a.state) - ORDER.indexOf(b.state) || (b.at ?? 0) - (a.at ?? 0),
  ));
  const of = (state: Kind) => entries.filter((entry) => entry.state === state).length;
  const segments = $derived<Segment[]>([
    { key: "needs", label: "Needs you", count: of("needs"), fill: "warn" },
    { key: "running", label: "Running", count: of("running"), fill: "ok" },
    { key: "idle", label: "Idle", count: of("idle"), fill: "neutral" },
    { key: "outside", label: "Started outside Waylode", count: of("outside"), fill: "info" },
  ]);
  const unread = $derived(pill.state === "unknown");
  const shortfall = $derived(liveShortfall(live, agentKindLabel));
  const partial = $derived(unread || shortfall !== null);
  // Nothing seen by a read that did not finish is unknown, not none.
  const items = $derived(partial && entries.length === 0 ? null : entries);
  const scanning = $derived($agentPlaneStore.scanning);
  const caption = $derived(
    of("needs") > 0 ? `at work · ${of("needs")} waiting for you`
      : unread ? (pill.phrase === "Reading" ? "reading agents" : "not fully read")
        : "at work",
  );
</script>

<DashboardCard
  id="agents" title="Agents now" icon={Bot}
  {items} atLeast={partial && entries.length > 0} {caption}
  itemKey={(entry) => entry.key} noun="agents" empty="No agent is running here."
  loading={partial && scanning}
  notice={scanning ? null : unread ? pill.why : shortfall}
  action={{ label: "Agents", onClick: openAgents }}
>
  {#snippet visual()}
    {#if entries.length > 0}<SegmentBar label="Agents by state" {segments} />{/if}
    <!-- Terminals and Mavi threads are live; the rest is as old as the last read. -->
    {#if live && $agentPlaneStore.readAt !== null}
      <p class="text-micro text-textMuted">Started outside Waylode: read {formatAge($agentPlaneStore.readAt, Math.max(now, $agentPlaneStore.readAt))}</p>
    {/if}
  {/snippet}
  {#snippet row(entry)}
    <DashboardRow title="Open {entry.name}" primary={entry.name} secondary={entry.detail} onclick={entry.open}>
      {#snippet lead()}<LauncherIcon kind={entry.kind} size={14} />{/snippet}
      {#snippet trailing()}
        {#if entry.at}<span>{formatAge(entry.at, now)}</span>{/if}
        <span class="gp-chip" data-kind="label" data-tone={TONE[entry.state]}>{entry.word}</span>
      {/snippet}
    </DashboardRow>
  {/snippet}
</DashboardCard>
