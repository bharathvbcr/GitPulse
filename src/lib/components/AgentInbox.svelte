<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * AgentInbox - Vespin-modeled Agent Coordination & Structured Ask Inbox.
   *
   * Displays persistent inter-agent conversation threads and structured asks:
   * - decide: Option cards with recommendations and single-choice submission.
   * - do: Interactive checklist steps with confirmation.
   * - answer: Direct question prompts with input / response submission.
   * - review: Code review / diff requests with approval / changes submission.
   *
   * Also provides thread-level messaging, ask withdrawal, and status rollups.
   */
  import { onMount, untrack } from "svelte";
  import Bot from "@lucide/svelte/icons/bot";
  import Briefcase from "@lucide/svelte/icons/briefcase";
  import Check from "@lucide/svelte/icons/check";
  import CheckCircle2 from "@lucide/svelte/icons/check-circle-2";
  import GitBranch from "@lucide/svelte/icons/git-branch";
  import HelpCircle from "@lucide/svelte/icons/help-circle";
  import Inbox from "@lucide/svelte/icons/inbox";
  import Layers from "@lucide/svelte/icons/layers";
  import ListTodo from "@lucide/svelte/icons/list-todo";
  import MessageSquare from "@lucide/svelte/icons/message-square";
  import Plus from "@lucide/svelte/icons/plus";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import Search from "@lucide/svelte/icons/search";
  import Send from "@lucide/svelte/icons/send";
  import User from "@lucide/svelte/icons/user";
  import Vote from "@lucide/svelte/icons/vote";
  import FileCode from "@lucide/svelte/icons/file-code";
  import X from "@lucide/svelte/icons/x";
  import XCircle from "@lucide/svelte/icons/x-circle";
  import AlertCircle from "@lucide/svelte/icons/alert-circle";
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import Users from "@lucide/svelte/icons/users";
  import type {
    AgentInboxThread,
    AgentLaneClaim,
    AgentWorkHandoff,
    BusMessage,
    HiddenPeerCounts,
    InboxDecomposeReceipt,
    InboxMessageReceipt,
    InboxSnapshot,
    ReconciledPeer,
    StructuredAsk,
  } from "../agents/inboxTypes";
  import {
    KICKOFF_PROVIDERS,
    batchResolveThreadsWithNote,
    isPersonName,
    batchWithdrawOpenThreads,
    extractTaskIdFromThreadKey,
    fetchAgentPeers,
    handoffWork,
    isMobileOriginated,
    kickOffAgentFromInboxThread,
    parseMobileKickoffDirective,
    parseMobileTaskBreakdown,
    hiddenPeerTotal,
    partitionPeersByLiveness,
    respondToThread,
    selectVisibleThreads,
    toggleThreadSelection,
    transferPeerClaims,
    undeliveredNote,
    withdrawalNote,
    visibleSelectionState,
    type KickoffMode,
    type KickoffProvider,
    type MobileKickoffDirective,
    type MobileTaskBreakdown,
  } from "../agents/collaboration";
  import {
    agentIdentity,
    jobsInView,
    messageIdentity,
    peerIdentity,
    threadHasJob,
    threadIdentity,
    threadJobs,
  } from "../agents/identity";
  import { handoffLimitText } from "../agents/handoffLimits";
  import { formatRelativeTime } from "../format";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { shortcutTextLabel } from "../ui/platformCopy";
  import { hostPlatform } from "../stores/platformStore";
  import EmptyState from "./EmptyState.svelte";
  import Checkbox from "./Checkbox.svelte";
  import PullRequestText from "./github/PullRequestText.svelte";
  import { isMacOS } from "../platform";
  import { invoke } from "../ipc/invoke";
  import {
    calculateSubtaskRollup,
    decomposeTask,
    formatSubtaskProgress,
  } from "../workbench/intake";

  /** Only macOS draws the glass selection pill on a tablist. */
  const macos = isMacOS();

  /** The status filter tabs, in order. */
  const STATUS_FILTERS = [
    { id: "all", label: "All" },
    { id: "open", label: "Open asks" },
    { id: "answered", label: "Answered" },
    { id: "withdrawn", label: "Withdrawn" },
  ] as const;

  /** The `gp-chip` tone of a thread status. */
  const STATUS_TONE: Record<string, string> = {
    open: "warn",
    answered: "ok",
    withdrawn: "neutral",
  };

  interface Props {
    repoPath?: string;
    initialThreads?: AgentInboxThread[];
    initialLanes?: AgentLaneClaim[];
    initialPeers?: ReconciledPeer[];
    initialPeersHidden?: HiddenPeerCounts;
    initialThreadTotal?: number;
    initialSelectedKeys?: string[];
    initialJobFilter?: string;
    focusThreadKey?: string | null;
    focusSeq?: number;
    onopenTask?: (taskId: string) => Promise<void>;
    onkickoff?: (directive: MobileKickoffDirective, thread: AgentInboxThread) => Promise<void> | void;
    embedded?: boolean;
  }

  let {
    repoPath,
    initialThreads,
    initialLanes,
    initialPeers,
    initialPeersHidden,
    initialThreadTotal,
    initialSelectedKeys,
    initialJobFilter,
    focusThreadKey = null,
    focusSeq = 0,
    onopenTask,
    onkickoff,
    embedded = false,
  }: Props = $props();

  let threads = $state<AgentInboxThread[]>(
    untrack(() => (initialThreads ? [...initialThreads] : []))
  );
  let lanes = $state<AgentLaneClaim[]>(
    untrack(() => (initialLanes ? [...initialLanes] : []))
  );

  $effect(() => {
    if (initialThreads) {
      threads = initialThreads;
    }
  });

  $effect(() => {
    if (initialLanes) {
      lanes = initialLanes;
    }
  });

  let lastLoadedRepoPath: string | undefined = undefined;
  let refreshEpoch = 0;
  let inFlightRefreshRepo: string | null = null;

  function notifyInboxChanged() {
    if (typeof window !== "undefined") {
      window.dispatchEvent(new CustomEvent("gitpulse:inbox-changed"));
    }
  }

  $effect(() => {
    const activeRepo = repoPath;
    if (!initialThreads && activeRepo !== lastLoadedRepoPath) {
      lastLoadedRepoPath = activeRepo;
      refreshEpoch += 1;
      inFlightRefreshRepo = null;
      threads = [];
      lanes = [];
      peers = [];
      peersHidden = undefined;
      threadTotal = 0;
      showHiddenPeers = false;
      handoffs = [];
      jobFilter = "";
      selectedKeys = new Set();
      error = "";
      notice = "";
      selectedThreadKey = untrack(() => focusThreadKey) || null;
      selectedDecision = null;
      completedSteps = {};
      textAnswer = "";
      reviewNotes = "";
      isWithdrawing = false;
      withdrawReason = "";
      replyText = "";
      busy = false;
      if (activeRepo) {
        void refreshInbox();
      }
    }
  });

  let selectedThreadKey = $state<string | null>(
    untrack(() => focusThreadKey || null)
  );
  let lastAppliedFocusSeq = -1;
  $effect(() => {
    const target = focusThreadKey;
    const seq = focusSeq;
    if (!target || seq === lastAppliedFocusSeq) return;
    lastAppliedFocusSeq = seq;
    statusFilter = "all";
    searchQuery = "";
    jobFilter = "";
    selectThread(target);
    if (!initialThreads && repoPath && repoPath === lastLoadedRepoPath && inFlightRefreshRepo !== repoPath) {
      void refreshInbox();
    }
  });
  let selectedKeys = $state<Set<string>>(
    untrack(() => new Set(initialSelectedKeys ?? []))
  );
  let batchNote = $state<string>("");
  let kickoffProvider = $state<KickoffProvider>("claude");
  let kickoffMode = $state<KickoffMode>("managed");
  let statusFilter = $state<"all" | "open" | "answered" | "withdrawn">("all");
  let searchQuery = $state<string>("");
  /** The one job shown, across threads, peers and handoffs; empty shows every job. */
  let jobFilter = $state<string>(untrack(() => initialJobFilter ?? ""));
  let replyText = $state<string>("");
  let busy = $state<boolean>(false);
  let error = $state<string>("");
  let notice = $state<string>("");
  /** The notice that says a post reached nobody. While it is the one shown, it is a warning. */
  let undelivered = $state<string>("");

  // Ask-specific interactive states
  let selectedDecision = $state<string | null>(null);
  let completedSteps = $state<Record<number, boolean>>({});
  let textAnswer = $state<string>("");
  let reviewNotes = $state<string>("");
  let isWithdrawing = $state<boolean>(false);
  let withdrawReason = $state<string>("");

  // Composer drawer modes: New Ask (`cmd_inbox_post`), Task Breakdown (`cmd_inbox_decompose_task`), and Peers/Handoffs
  let activeDrawer = $state<"none" | "ask" | "decompose" | "peers">("none");
  let peers = $state<ReconciledPeer[]>(
    untrack(() => (initialPeers ? [...initialPeers] : []))
  );
  /** What the backend's default listing left out (exited, dormant, resumable idle over a day). */
  let peersHidden = $state<HiddenPeerCounts | undefined>(untrack(() => initialPeersHidden));
  /** How many threads the repository has, when the backend's list is cut short of that; else 0. */
  let threadTotal = $state<number>(untrack(() => initialThreadTotal ?? 0));
  /** The person asked for every peer, hidden ones included (claim transfer from an exited peer). */
  let showHiddenPeers = $state(false);
  /** Live peers lead; resumable, dormant and exited sessions are counted, not chipped. */
  const peerGroups = $derived(partitionPeersByLiveness(peers));
  const hiddenPeers = $derived(hiddenPeerTotal(peersHidden));
  /** Every peer that cannot take a turn now: listed ones plus the ones the listing left out. */
  const notLiveTotal = $derived(peerGroups.notLive.length + hiddenPeers);
  /** The peers the job filter leaves: the lists show these, the toolbar still counts them all. */
  const shownPeers = $derived(
    jobFilter ? partitionPeersByLiveness(peers.filter((p) => peerIdentity(p).jobId === jobFilter)) : peerGroups
  );
  /** Under a job filter, only listed peers: the backend counts the hidden ones without their jobs. */
  const shownNotLive = $derived(jobFilter ? shownPeers.notLive.length : notLiveTotal);
  let handoffs = $state<AgentWorkHandoff[]>([]);
  const shownHandoffs = $derived(jobFilter ? handoffs.filter((h) => h.job_id === jobFilter) : handoffs);
  let handoffTitle = $state<string>("");
  let handoffToPeer = $state<string>("");
  let handoffSummary = $state<string>("");
  let handoffFilesText = $state<string>("");
  let handoffSymbolsText = $state<string>("");
  let handoffTransferClaims = $state<boolean>(false);
  let transferFromPeer = $state<string>("");
  let transferToPeer = $state<string>("");
  let transferFilesText = $state<string>("");
  let newAskType = $state<"decide" | "do" | "answer" | "review">("decide");
  let newAskTitle = $state<string>("");
  let newAskToAgent = $state<string>("");
  let newAskBranch = $state<string>("");
  let newAskOptionsText = $state<string>("");
  let newAskRecommendation = $state<string>("");
  let newAskStepsText = $state<string>("");
  let newAskSummary = $state<string>("");

  let breakdownTitle = $state<string>("");
  let breakdownDescription = $state<string>("");
  let breakdownSubtasksText = $state<string>("");
  let breakdownAssignee = $state<string>("");
  let breakdownBranch = $state<string>("");

  const parsedBreakdownLines = $derived(
    breakdownSubtasksText
      .split("\n")
      .map((line) => line.replace(/^[-*\d.)\s]+/, "").trim())
      .filter((line) => line.length > 0)
  );

  const previewPlan = $derived(
    decomposeTask(
      breakdownTitle.trim() ? `gp-${breakdownTitle.trim().toLowerCase().replace(/[^a-z0-9]+/g, "-").slice(0, 32)}` : "gp-task",
      breakdownTitle.trim() || "Untitled task",
      parsedBreakdownLines
    )
  );

  onMount(() => {
    if (!initialThreads && threads.length === 0 && repoPath && repoPath !== lastLoadedRepoPath) {
      lastLoadedRepoPath = repoPath;
      void refreshInbox();
    }
  });

  /** "Couldn't <verb> <object>. <Reason>." for an error line. */
  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  export async function refreshInbox(): Promise<void> {
    const requestedRepo = repoPath;
    if (!requestedRepo) return;
    const epoch = ++refreshEpoch;
    inFlightRefreshRepo = requestedRepo;
    busy = true;
    error = "";
    try {
      const res = await invoke<InboxSnapshot>("cmd_inbox_read", {
        repoPath: requestedRepo,
      });
      if (epoch !== refreshEpoch || requestedRepo !== repoPath) {
        return;
      }

      if (res?.threads) {
        threads = res.threads;
        threadTotal = res.truncated ? res.total : 0;
      }
      if (res?.lanes) {
        lanes = res.lanes;
      }
      if (showHiddenPeers) {
        // The inbox read carries the default listing; keep the full one the person asked for.
        void refreshPeersPanel();
      } else {
        peers = res?.peers ?? [];
        peersHidden = res?.peers_hidden;
      }
      handoffs = res?.handoffs ?? [];
    } catch (err: unknown) {
      if (epoch !== refreshEpoch || requestedRepo !== repoPath) {
        return;
      }
      error = failure("load", "inbox threads", err);
    } finally {
      if (epoch === refreshEpoch) {
        inFlightRefreshRepo = null;
        busy = false;
      }
    }
  }

  export function parseStructuredAsk(body: string): StructuredAsk | null {
    try {
      const parsed = JSON.parse(body);
      if (parsed && typeof parsed === "object" && typeof parsed.ask_type === "string") {
        return parsed as StructuredAsk;
      }
    } catch {
      // Not JSON structured ask
    }
    return null;
  }

  const openAsksCount = $derived(
    threads.filter((t) => t.status === "open" && t.ask_type !== null).length
  );

  const filteredThreads = $derived(
    threads.filter((t) => {
      if (statusFilter !== "all" && t.status !== statusFilter) return false;
      if (jobFilter && !threadHasJob(t, jobFilter)) return false;
      if (searchQuery.trim()) {
        const q = searchQuery.toLowerCase();
        const matchesTitle = t.title.toLowerCase().includes(q);
        const matchesKey = t.thread_key.toLowerCase().includes(q);
        const matchesAgent = t.from_agent.toLowerCase().includes(q) || (t.to_agent && t.to_agent.toLowerCase().includes(q));
        // What the row shows can be searched too: the callsign, the role and the job.
        const from = threadIdentity(t, peers);
        const matchesLabel = [from.name, from.role, ...threadJobs(t)].some((label) => label.toLowerCase().includes(q));
        if (!matchesTitle && !matchesKey && !matchesAgent && !matchesLabel) return false;
      }
      return true;
    })
  );

  const jobOptions = $derived(jobsInView({ threads, peers, handoffs }, jobFilter));

  /** A job chip is a filter toggle: the chip of the job already shown clears it. */
  function toggleJobFilter(jobId: string) {
    jobFilter = jobFilter === jobId ? "" : jobId;
  }

  /** Why the thread list is empty, in the words of the filters that are on. */
  const emptyThreadsHint = $derived.by(() => {
    if (jobFilter) return `No threads on job ${jobFilter}${statusFilter === "all" ? "" : ` matching "${statusFilter}"`}`;
    return statusFilter === "all" ? "No agent asks or messages recorded" : `No threads matching "${statusFilter}"`;
  });

  const selectedThread = $derived(
    threads.find((t) => t.thread_key === selectedThreadKey) ?? (filteredThreads.length > 0 ? filteredThreads[0] : null)
  );

  const selectedFrom = $derived(selectedThread ? threadIdentity(selectedThread, peers) : null);

  const currentAskRow = $derived.by(() => {
    if (!selectedThread) return null;
    for (let i = selectedThread.messages.length - 1; i >= 0; i -= 1) {
      const row = selectedThread.messages[i];
      if (row.kind === "ask" && parseStructuredAsk(row.body)) return row;
    }
    return selectedThread.latest_msg;
  });

  const currentAsk = $derived(currentAskRow?.body ? parseStructuredAsk(currentAskRow.body) : null);

  /** A person's own ask is for an agent to answer, so it has no answer form. */
  const showsAnswerForm = $derived(
    selectedThread?.status === "open" && currentAsk !== null && !isPersonName(currentAskRow?.from_agent)
  );

  const currentDoSteps = $derived.by(() => {
    if (!currentAsk || currentAsk.ask_type !== "do") return null;
    if (currentAsk.steps && currentAsk.steps.length > 0) return currentAsk.steps;
    if (currentAsk.action && currentAsk.action.trim()) return [currentAsk.action.trim()];
    return null;
  });

  const currentStepRollup = $derived.by(() => {
    if (!currentDoSteps || currentDoSteps.length === 0) return null;
    const statuses = currentDoSteps.map((_, idx) => (completedSteps[idx] ? "done" : "ready"));
    return calculateSubtaskRollup(statuses);
  });

  function selectThread(key: string) {
    selectedThreadKey = key;
    selectedDecision = null;
    completedSteps = {};
    textAnswer = "";
    reviewNotes = "";
    isWithdrawing = false;
    withdrawReason = "";
    replyText = "";
  }

  /** Sends a reply on the selected thread or, with `answersAsk`, what the answer form of its ask holds. */
  async function sendResponse(body: string, answersAsk: boolean) {
    const targetThread = selectedThread;
    if (!targetThread) return;
    const targetRepo = repoPath;
    const startEpoch = refreshEpoch;
    busy = true;
    error = "";
    notice = "";
    try {
      const targetKey = targetThread.thread_key;
      const targetAgent = targetThread.from_agent;
      let sentTo: string | null = targetAgent;
      let problem = "";

      if (targetRepo) {
        const receipt = await respondToThread({ repoPath: targetRepo, thread: targetThread, body, answersAsk });
        sentTo = receipt?.message?.to_agent ?? null;
        problem = undeliveredNote(receipt);
      }

      notifyInboxChanged();
      if (targetRepo !== repoPath || startEpoch !== refreshEpoch) {
        return;
      }

      let expectedEpoch = startEpoch;
      if (targetRepo) {
        // Only the backend knows which asks the reply ended.
        expectedEpoch = refreshEpoch + 1;
        await refreshInbox();
      } else {
        const newMsg: BusMessage = {
          seq: (targetThread.latest_msg?.seq ?? 0) + 1,
          from_agent: "developer",
          to_agent: targetAgent,
          kind: "reply",
          body,
          branch: null,
          created_at_ms: Date.now(),
          thread_key: targetKey,
        };
        targetThread.status = "answered";
        targetThread.updated_at_ms = newMsg.created_at_ms;
        targetThread.latest_msg = newMsg;
        targetThread.messages = [...targetThread.messages, newMsg];
        threads = [...threads];
      }
      if (targetRepo !== repoPath || refreshEpoch !== expectedEpoch) {
        return;
      }

      undelivered = problem;
      notice = problem || (sentTo ? "Response sent to agent" : "Response posted on the thread");
    } catch (err: unknown) {
      if (targetRepo === repoPath && startEpoch === refreshEpoch) {
        error = failure("send", "the response", err);
      }
    } finally {
      if (startEpoch === refreshEpoch) {
        busy = false;
      }
    }
  }

  function handleAnswerDecision(opt: string) {
    void sendResponse(`Decision selected: ${opt}`, true);
  }

  function handleCompleteSteps() {
    if (!currentDoSteps) return;
    const completedList = currentDoSteps
      .filter((_, idx) => completedSteps[idx])
      .map((s) => `[x] ${s}`)
      .join("\n");
    void sendResponse(`Completed checklist steps:\n${completedList || "All steps marked done"}`, true);
  }

  function handleSubmitAnswer() {
    if (!textAnswer.trim()) return;
    const answerBody = textAnswer.trim();
    textAnswer = "";
    void sendResponse(answerBody, true);
  }

  function handleSubmitReview(approved: boolean) {
    const verdict = approved ? "Approved" : "Changes Requested";
    const body = reviewNotes.trim() ? `${verdict}:\n${reviewNotes.trim()}` : verdict;
    reviewNotes = "";
    void sendResponse(body, true);
  }

  async function handleWithdraw() {
    const targetThread = selectedThread;
    if (!targetThread) return;
    const targetRepo = repoPath;
    const startEpoch = refreshEpoch;
    busy = true;
    error = "";
    try {
      const targetKey = targetThread.thread_key;
      const reason = withdrawReason.trim() || "Withdrawn by developer";
      let persistedMsg: BusMessage | null = null;
      let problem = "";

      if (targetRepo) {
        const receipt = await invoke<InboxMessageReceipt>(
          "cmd_inbox_withdraw",
          {
            repoPath: targetRepo,
            fromAgent: "developer",
            threadKey: targetKey,
            reason,
          }
        );
        persistedMsg = receipt?.message ?? null;
        problem = withdrawalNote(receipt);
      }

      notifyInboxChanged();
      if (targetRepo !== repoPath || startEpoch !== refreshEpoch) {
        return;
      }

      const now = Date.now();
      const withdrawMsg: BusMessage = persistedMsg ?? {
        seq: (targetThread.latest_msg?.seq ?? 0) + 1,
        from_agent: "developer",
        to_agent: targetThread.from_agent,
        kind: "withdraw",
        body: `Ask withdrawn: ${reason}`,
        branch: null,
        created_at_ms: now,
        thread_key: targetKey,
      };

      targetThread.status = "withdrawn";
      targetThread.updated_at_ms = withdrawMsg.created_at_ms;
      targetThread.latest_msg = withdrawMsg;
      targetThread.messages = [...targetThread.messages, withdrawMsg];
      threads = [...threads];

      isWithdrawing = false;
      withdrawReason = "";
      undelivered = problem;
      notice = problem || "Ask withdrawn";
    } catch (err: unknown) {
      if (targetRepo === repoPath && startEpoch === refreshEpoch) {
        error = failure("withdraw", "the ask", err);
      }
    } finally {
      if (startEpoch === refreshEpoch) {
        busy = false;
      }
    }
  }

  async function handlePostStructuredAsk() {
    const title = newAskTitle.trim();
    if (!title) {
      error = "Ask title or question is required";
      return;
    }
    const targetRepo = repoPath;
    const startEpoch = refreshEpoch;
    busy = true;
    error = "";
    notice = "";
    try {
      const slug = title.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "").slice(0, 40) || "ask";
      const threadKey = `${newAskType}-${slug}-${Date.now() % 100000}`;
      const payload: StructuredAsk = {
        ask_type: newAskType,
        title,
        question: title,
        summary: newAskSummary.trim() || undefined,
        branch: newAskBranch.trim() || undefined,
      };
      if (newAskType === "decide") {
        const opts = newAskOptionsText
          .split("\n")
          .map((o) => o.trim())
          .filter(Boolean);
        if (opts.length < 2) {
          error = "Decision asks require at least two choices (one per line)";
          busy = false;
          return;
        }
        payload.options = opts;
        if (newAskRecommendation.trim()) {
          payload.recommendation = newAskRecommendation.trim();
        }
      } else if (newAskType === "do") {
        const steps = newAskStepsText
          .split("\n")
          .map((s) => s.trim())
          .filter(Boolean);
        if (steps.length === 0) {
          error = "Action checklist asks require at least one step";
          busy = false;
          return;
        }
        payload.steps = steps;
      } else if (newAskType === "review" && newAskBranch.trim()) {
        payload.target = newAskBranch.trim();
      }

      const body = JSON.stringify(payload);
      const toAgent = newAskToAgent.trim() || null;

      let expectedEpoch = startEpoch;
      let problem = "";
      if (targetRepo) {
        const receipt = await invoke<InboxMessageReceipt>("cmd_inbox_post", {
          repoPath: targetRepo,
          fromAgent: "developer",
          toAgent: toAgent ?? undefined,
          threadKey,
          kind: "ask",
          title,
          body,
          branch: newAskBranch.trim() || undefined,
        });
        problem = undeliveredNote(receipt);
        notifyInboxChanged();
        if (targetRepo !== repoPath || startEpoch !== refreshEpoch) {
          return;
        }
        expectedEpoch = refreshEpoch + 1;
        await refreshInbox();
      } else {
        const now = Date.now();
        const msg: BusMessage = {
          seq: (threads[0]?.latest_msg?.seq ?? 0) + 1,
          from_agent: "developer",
          to_agent: toAgent,
          kind: "ask",
          body,
          branch: newAskBranch.trim() || null,
          created_at_ms: now,
          thread_key: threadKey,
        };
        threads = [
          {
            thread_key: threadKey,
            title,
            status: "open",
            ask_type: newAskType,
            latest_msg: msg,
            messages: [msg],
            from_agent: "developer",
            to_agent: toAgent,
            updated_at_ms: now,
          },
          ...threads,
        ];
        notifyInboxChanged();
      }

      if (targetRepo !== repoPath || refreshEpoch !== expectedEpoch) {
        return;
      }
      selectedThreadKey = threadKey;
      activeDrawer = "none";
      newAskTitle = "";
      newAskOptionsText = "";
      newAskRecommendation = "";
      newAskStepsText = "";
      newAskSummary = "";
      undelivered = problem;
      notice = problem || "Structured ask posted to coordination bus";
    } catch (err: unknown) {
      if (targetRepo === repoPath && startEpoch === refreshEpoch) {
        error = failure("post", "the structured ask", err);
      }
    } finally {
      if (startEpoch === refreshEpoch) {
        busy = false;
      }
    }
  }

  async function handleDecomposeTask() {
    const title = breakdownTitle.trim();
    if (!title || parsedBreakdownLines.length === 0) {
      error = "Task title and at least one subtask line are required";
      return;
    }
    const targetRepo = repoPath;
    if (!targetRepo) {
      error = "Select a repository before filing decomposed tasks";
      return;
    }
    const startEpoch = refreshEpoch;
    busy = true;
    error = "";
    notice = "";
    try {
      const res = await invoke<InboxDecomposeReceipt>("cmd_inbox_decompose_task", {
        repoPath: targetRepo,
        title,
        description: breakdownDescription.trim() || undefined,
        subtasks: previewPlan.subtasks.map((s) => s.title),
        assignAgent: breakdownAssignee.trim() || undefined,
        branch: breakdownBranch.trim() || undefined,
      });
      notifyInboxChanged();
      if (targetRepo !== repoPath || startEpoch !== refreshEpoch) {
        return;
      }
      const expectedPostRefreshEpoch = refreshEpoch + 1;
      await refreshInbox();
      if (targetRepo !== repoPath || refreshEpoch !== expectedPostRefreshEpoch) {
        return;
      }
      if (res?.thread_key) {
        selectedThreadKey = res.thread_key;
      }
      activeDrawer = "none";
      breakdownTitle = "";
      breakdownDescription = "";
      breakdownSubtasksText = "";
      notice = `Filed parent task with ${previewPlan.subtasks.length} subtasks and posted agent handoff`;
    } catch (err: unknown) {
      if (targetRepo === repoPath && startEpoch === refreshEpoch) {
        error = failure("break down", "the task", err);
      }
    } finally {
      if (startEpoch === refreshEpoch) {
        busy = false;
      }
    }
  }

  function handleSendCustomReply() {
    if (!replyText.trim()) return;
    const body = replyText.trim();
    replyText = "";
    void sendResponse(body, false);
  }

  const linkedTaskId = $derived(
    currentAsk?.task_id ?? (selectedThread ? extractTaskIdFromThreadKey(selectedThread.thread_key) : null)
  );

  const selectedOpenCount = $derived(
    threads.filter((t) => selectedKeys.has(t.thread_key) && t.status === "open").length
  );

  /** "some" draws the select-all checkbox mixed. */
  const visibleSelection = $derived(visibleSelectionState(filteredThreads, selectedKeys));

  function handleToggleThreadSelect(key: string) {
    selectedKeys = toggleThreadSelection(selectedKeys, key);
  }

  /** The select-all checkbox: ticking selects every visible thread, unticking clears. */
  function handleSelectAllVisible(next: boolean) {
    if (next) handleSelectVisible();
    else handleClearSelection();
  }

  function handleSelectVisible() {
    selectedKeys = selectVisibleThreads(filteredThreads);
  }

  function handleClearSelection() {
    selectedKeys = new Set();
    batchNote = "";
  }

  async function handleBatchWithdraw() {
    if (selectedKeys.size === 0 || busy) return;
    const targetRepo = repoPath;
    const startEpoch = refreshEpoch;
    busy = true;
    error = "";
    notice = "";
    try {
      const res = await batchWithdrawOpenThreads({
        repoPath: targetRepo,
        threads,
        selectedKeys,
      });
      if (res.withdrawnKeys.length > 0) {
        notifyInboxChanged();
      }
      if (targetRepo !== repoPath || startEpoch !== refreshEpoch) {
        return;
      }
      threads = res.updatedThreads;
      selectedKeys = new Set();
      if (res.errors.length > 0) {
        error = `Withdrew ${res.withdrawnKeys.length}. Couldn't withdraw the rest: ${res.errors.join("; ")}`;
      } else {
        notice = `Withdrew ${res.withdrawnKeys.length} open ${res.withdrawnKeys.length === 1 ? "ask" : "asks"}${res.skippedCount > 0 ? ` (${res.skippedCount} already settled skipped)` : ""}`;
      }
      if (res.notes.length > 0) {
        notice = [notice, ...res.notes].filter(Boolean).join("; ");
        undelivered = notice;
      }
    } catch (err: unknown) {
      if (targetRepo === repoPath && startEpoch === refreshEpoch) {
        error = failure("withdraw", "the selected asks", err);
      }
    } finally {
      if (startEpoch === refreshEpoch) {
        busy = false;
      }
    }
  }

  async function handleBatchResolve() {
    if (selectedKeys.size === 0 || !batchNote.trim() || busy) return;
    const targetRepo = repoPath;
    const startEpoch = refreshEpoch;
    busy = true;
    error = "";
    notice = "";
    try {
      const res = await batchResolveThreadsWithNote({
        repoPath: targetRepo,
        threads,
        selectedKeys,
        note: batchNote,
      });
      if (res.resolvedKeys.length > 0) {
        notifyInboxChanged();
      }
      if (targetRepo !== repoPath || startEpoch !== refreshEpoch) {
        return;
      }
      selectedKeys = new Set();
      batchNote = "";
      let expectedEpoch = startEpoch;
      if (targetRepo) {
        // Only the backend knows which asks the notes ended.
        expectedEpoch = refreshEpoch + 1;
        await refreshInbox();
      } else {
        threads = res.updatedThreads;
      }
      if (targetRepo !== repoPath || refreshEpoch !== expectedEpoch) {
        return;
      }
      if (res.errors.length > 0) {
        error = `Resolved ${res.resolvedKeys.length}. Couldn't resolve the rest: ${res.errors.join("; ")}`;
      } else {
        notice = `Posted resolution note across ${res.resolvedKeys.length} ${res.resolvedKeys.length === 1 ? "thread" : "threads"}`;
      }
      if (res.notes.length > 0) {
        notice = [notice, ...res.notes].filter(Boolean).join("; ");
        undelivered = notice;
      }
    } catch (err: unknown) {
      if (targetRepo === repoPath && startEpoch === refreshEpoch) {
        error = failure("resolve", "the selected threads", err);
      }
    } finally {
      if (startEpoch === refreshEpoch) {
        busy = false;
      }
    }
  }

  async function handleKickOffAgent() {
    const targetThread = selectedThread;
    if (!targetThread || busy) return;
    const targetRepo = repoPath;
    const startEpoch = refreshEpoch;
    const provider = kickoffProvider;
    const mode = kickoffMode;
    busy = true;
    error = "";
    notice = "";
    try {
      const res = await kickOffAgentFromInboxThread({
        thread: targetThread,
        ask: currentAsk,
        provider,
        mode,
        repoPath: targetRepo,
      });
      notifyInboxChanged();
      if (targetRepo !== repoPath || startEpoch !== refreshEpoch) {
        return;
      }
      if (targetRepo) {
        const expectedPostRefreshEpoch = refreshEpoch + 1;
        await refreshInbox();
        if (targetRepo !== repoPath || refreshEpoch !== expectedPostRefreshEpoch) {
          return;
        }
      } else if (res.handoffMessage) {
        targetThread.latest_msg = res.handoffMessage;
        targetThread.messages = [...targetThread.messages, res.handoffMessage];
        targetThread.updated_at_ms = res.handoffMessage.created_at_ms;
        threads = [...threads];
      }
      notice =
        res.launchedVia === "task_run"
          ? `Kicked off ${provider} (${mode === "managed" ? "warm managed" : "worktree terminal"}) session`
          : `Opened interactive ${provider} terminal with thread handoff`;
    } catch (err: unknown) {
      if (targetRepo === repoPath && startEpoch === refreshEpoch) {
        error = failure("kick off", "the agent session", err);
      }
    } finally {
      if (startEpoch === refreshEpoch) {
        busy = false;
      }
    }
  }

  const currentMobileKickoff = $derived.by((): MobileKickoffDirective | null => {
    if (!selectedThread) return null;
    for (let i = selectedThread.messages.length - 1; i >= 0; i -= 1) {
      const parsed = parseMobileKickoffDirective(selectedThread.messages[i].body);
      if (parsed) return parsed;
    }
    return selectedThread.latest_msg?.body
      ? parseMobileKickoffDirective(selectedThread.latest_msg.body)
      : null;
  });

  const currentMobileBreakdown = $derived.by((): MobileTaskBreakdown | null => {
    if (!selectedThread) return null;
    for (let i = selectedThread.messages.length - 1; i >= 0; i -= 1) {
      const parsed = parseMobileTaskBreakdown(selectedThread.messages[i].body);
      if (parsed) return parsed;
    }
    return selectedThread.latest_msg?.body
      ? parseMobileTaskBreakdown(selectedThread.latest_msg.body)
      : null;
  });

  async function handleLaunchMobileKickoff(directive: MobileKickoffDirective) {
    const targetThread = selectedThread;
    if (!targetThread || busy) return;
    const targetRepo = repoPath;
    const startEpoch = refreshEpoch;
    kickoffProvider = directive.provider;
    kickoffMode = directive.mode;
    if (onkickoff) {
      busy = true;
      error = "";
      notice = "";
      try {
        await onkickoff(directive, targetThread);
      } catch (err: unknown) {
        if (targetRepo === repoPath && startEpoch === refreshEpoch) {
          error = failure("kick off", "the agent session", err);
        }
        return;
      } finally {
        if (startEpoch === refreshEpoch) {
          busy = false;
        }
      }
    }
    if (targetRepo !== repoPath || startEpoch !== refreshEpoch) {
      return;
    }
    if (targetRepo) {
      await handleKickOffAgent();
    } else {
      notice = `Prepared ${directive.provider} (${directive.mode}) session from mobile companion`;
    }
  }

  async function handleApplyMobileBreakdown(breakdown: MobileTaskBreakdown) {
    if (!selectedThread || busy) return;
    const targetRepo = repoPath;
    const startEpoch = refreshEpoch;
    busy = true;
    error = "";
    notice = "";
    try {
      if (breakdown.taskId && onopenTask) {
        await onopenTask(breakdown.taskId);
      }
      if (targetRepo !== repoPath || startEpoch !== refreshEpoch) {
        return;
      }
      if (!targetRepo) {
        breakdownTitle = breakdown.title;
        breakdownSubtasksText = breakdown.steps.join("\n");
        breakdownAssignee = breakdown.assignAgent ?? "";
        breakdownBranch = breakdown.branch ?? "";
        activeDrawer = "decompose";
        notice = `Loaded ${breakdown.steps.length} subtasks from mobile companion`;
        return;
      }
      await invoke<InboxDecomposeReceipt>("cmd_inbox_decompose_task", {
        repoPath: targetRepo,
        title: breakdown.title,
        subtasks: breakdown.steps,
        assignAgent: breakdown.assignAgent,
        branch: breakdown.branch,
      });
      notifyInboxChanged();
      if (targetRepo !== repoPath || startEpoch !== refreshEpoch) {
        return;
      }
      const expectedPostRefreshEpoch = refreshEpoch + 1;
      await refreshInbox();
      if (targetRepo !== repoPath || refreshEpoch !== expectedPostRefreshEpoch) {
        return;
      }
      notice = `Applied ${breakdown.steps.length} subtasks from mobile companion`;
    } catch (err: unknown) {
      if (targetRepo === repoPath && startEpoch === refreshEpoch) {
        error = failure("apply", "the subtasks from mobile companion", err);
      }
    } finally {
      if (startEpoch === refreshEpoch) {
        busy = false;
      }
    }
  }

  async function refreshPeersPanel() {
    if (!repoPath) return;
    const targetRepo = repoPath;
    try {
      const snap = await fetchAgentPeers(targetRepo, { includeHidden: showHiddenPeers });
      if (targetRepo !== repoPath) return;
      peers = snap.peers;
      peersHidden = snap.peers_hidden;
      handoffs = snap.handoffs;
    } catch (err: unknown) {
      error = failure("load", "live peers", err);
    }
  }

  /** Lists every peer, or goes back to the default listing, and re-reads. */
  function setShowHiddenPeers(next: boolean) {
    showHiddenPeers = next;
    void refreshPeersPanel();
  }

  async function handleOfferHandoff() {
    if (!repoPath || !handoffTitle.trim() || !handoffToPeer.trim()) {
      error = "Target peer and handoff title are required";
      return;
    }
    busy = true;
    error = "";
    notice = "";
    try {
      const files = handoffFilesText.split(/[,\n]+/).map((s) => s.trim()).filter(Boolean);
      const symbols = handoffSymbolsText.split(/[,\n]+/).map((s) => s.trim()).filter(Boolean);
      const res = await handoffWork({
        repoPath,
        action: "offer",
        actorPeer: "developer",
        toPeer: handoffToPeer.trim(),
        title: handoffTitle.trim(),
        summary: handoffSummary.trim() || handoffTitle.trim(),
        files,
        symbols,
        transferClaims: handoffTransferClaims,
      });
      handoffs = res.handoffs;
      handoffTitle = "";
      handoffSummary = "";
      handoffFilesText = "";
      handoffSymbolsText = "";
      notice = "Work handoff offered";
      await refreshInbox();
    } catch (err: unknown) {
      error = failure("offer", "work handoff", err);
    } finally {
      busy = false;
    }
  }

  async function handleTransitionHandoff(
    handoffId: string,
    action: "accept" | "decline" | "progress" | "complete" | "fail" | "cancel",
  ) {
    if (!repoPath) return;
    busy = true;
    error = "";
    notice = "";
    try {
      const res = await handoffWork({
        repoPath,
        action,
        actorPeer: "developer",
        handoffId,
      });
      handoffs = res.handoffs;
      notice = `Handoff ${action} updated`;
      await refreshInbox();
    } catch (err: unknown) {
      error = failure("update", "work handoff", err);
    } finally {
      busy = false;
    }
  }

  async function handleClaimTransfer() {
    if (!repoPath || !transferFromPeer.trim() || !transferToPeer.trim()) {
      error = "Source peer and destination peer are required to transfer claims";
      return;
    }
    busy = true;
    error = "";
    notice = "";
    try {
      const files = transferFilesText.split(/[,\n]+/).map((s) => s.trim()).filter(Boolean);
      const res = await transferPeerClaims({
        repoPath,
        fromPeer: transferFromPeer.trim(),
        toPeer: transferToPeer.trim(),
        files,
      });
      notice = `Transferred ${res.transferred_files.length} file(s) and ${res.transferred_symbols.length} symbol claim(s)`;
      transferFilesText = "";
      await refreshInbox();
    } catch (err: unknown) {
      error = failure("transfer", "peer claims", err);
    } finally {
      busy = false;
    }
  }
</script>

<!-- The title says who gave the role: one such as "maintainer" is what the agent
     calls itself, not something it was granted. -->
{#snippet roleChip(role: string)}
  {#if role}
    <span class="gp-chip claim-cap" data-tone="neutral" data-kind="label" title="Role this agent claims: {role}">
      <span class="claim-text">{role}</span>
    </span>
  {/if}
{/snippet}

<!-- An agent of another host is named by what its packet said, so a row of its own is never
     to pass for one of an agent here. -->
{#snippet hostChip(host: string | undefined)}
  {#if host}
    <span class="gp-chip" data-tone="warn" data-kind="label" data-testid="other-host-chip" title="Sent from another host ({host}). Its name, role and claims were not checked here">
      Other host, untrusted
    </span>
  {/if}
{/snippet}

<!-- `filter` makes the job a button; inside a thread card, itself a button, it is not one. -->
{#snippet jobChip(jobId: string, filter: boolean)}
  {#if jobId && filter}
    <button
      type="button"
      class="gp-chip claim-cap cursor-pointer"
      data-tone={jobFilter === jobId ? "accent" : "info"}
      data-kind="label"
      data-testid="job-chip"
      aria-pressed={jobFilter === jobId}
      aria-label="Filter by job {jobId}"
      title={jobFilter === jobId ? `Showing only job ${jobId}. Click to show every job` : `Show only job ${jobId}`}
      onclick={() => toggleJobFilter(jobId)}
    >
      <Briefcase class="w-3 h-3 shrink-0" />
      <span class="claim-text">{jobId}</span>
    </button>
  {:else if jobId}
    <span class="gp-chip claim-cap" data-tone="info" data-kind="label" title="Job: {jobId}">
      <Briefcase class="w-3 h-3 shrink-0" />
      <span class="claim-text">{jobId}</span>
    </span>
  {/if}
{/snippet}

<div class="agent-inbox" class:embedded data-testid="agent-inbox">
  <!-- Top Navigation & Summary Toolbar -->
  <header class="inbox-toolbar">
    <div class="toolbar-title">
      <!-- Embedded, the Agents header above already names this view (its
           Inbox switch), so a second title would only repeat it. -->
      {#if !embedded}
        <Inbox class="w-4 h-4 text-accent" />
        <span class="font-semibold text-sm">Agent inbox</span>
      {/if}
      {#if openAsksCount > 0}
        <span class="gp-chip" data-tone="warn" data-kind="label" data-testid="open-asks-badge">
          {openAsksCount} open {openAsksCount === 1 ? "ask" : "asks"}
        </span>
      {/if}
    </div>

    <div class="toolbar-actions">
      <!-- Search -->
      <div class="relative">
        <Search class="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-textMuted" />
        <input
          type="search"
          class="gp-field w-44 pl-8"
          placeholder="Search threads…"
          bind:value={searchQuery}
          aria-label="Search threads"
        />
      </div>

      <!-- Status Filter Tabs -->
      <div class="gp-segmented" class:gp-liquid-tabs={macos} role="tablist" aria-label="Status filters">
        {#each STATUS_FILTERS as filter (filter.id)}
          <button
            type="button"
            class="gp-seg-btn"
            data-active={statusFilter === filter.id}
            onclick={() => (statusFilter = filter.id)}
            role="tab"
            aria-selected={statusFilter === filter.id}
          >
            {filter.label}
          </button>
        {/each}
      </div>

      {#if jobOptions.length > 0}
        <select
          class="gp-select job-filter"
          aria-label="Filter by job"
          title="Show the threads, peers and handoffs of one job"
          data-testid="job-filter"
          bind:value={jobFilter}
        >
          <option value="">All jobs</option>
          {#each jobOptions as job (job)}
            <option value={job}>{job}</option>
          {/each}
        </select>
      {/if}

      <button
        type="button"
        class="gp-btn aria-pressed:bg-accent/12 aria-pressed:text-accent"
        data-size="sm"
        aria-pressed={activeDrawer === "ask"}
        onclick={() => (activeDrawer = activeDrawer === "ask" ? "none" : "ask")}
        data-testid="new-ask-btn"
        title="Post a structured Vespin ask or handoff to an agent"
      >
        <Plus class="w-3.5 h-3.5" /> New ask
      </button>

      <button
        type="button"
        class="gp-btn aria-pressed:bg-accent/12 aria-pressed:text-accent"
        data-size="sm"
        aria-pressed={activeDrawer === "decompose"}
        onclick={() => (activeDrawer = activeDrawer === "decompose" ? "none" : "decompose")}
        data-testid="decompose-task-btn"
        title="Break down work into Linear-style subtasks and hand off to an agent"
      >
        <Layers class="w-3.5 h-3.5" /> Break down task
      </button>

      <button
        type="button"
        class="gp-btn aria-pressed:bg-accent/12 aria-pressed:text-accent"
        data-size="sm"
        aria-pressed={activeDrawer === "peers"}
        onclick={() => {
          activeDrawer = activeDrawer === "peers" ? "none" : "peers";
          if (activeDrawer === "peers") void refreshPeersPanel();
        }}
        data-testid="peers-handoffs-btn"
        title="Live peers / structured handoffs: inspect peers, handoffs, and claim transfers"
      >
        <Users class="w-3.5 h-3.5" /> Peers{peerGroups.live.length + handoffs.length > 0 ? ` (${peerGroups.live.length}/${handoffs.length})` : ""}
      </button>

      <button
        type="button"
        class="gp-icon-btn"
        data-size="sm"
        onclick={() => refreshInbox()}
        disabled={busy}
        aria-label="Refresh inbox"
        title="Refresh inbox"
      >
        <RefreshCw class="w-3.5 h-3.5 {busy ? 'animate-spin' : ''}" />
      </button>
    </div>
  </header>

  {#if lanes.length > 0 || peers.length > 0 || hiddenPeers > 0}
    <div class="lanes-strip" data-testid="active-lanes-strip" aria-label="Active agent worktrees and peers">
      {#if lanes.length > 0}
        <span class="lanes-label">Active worktrees ({lanes.length}):</span>
        {#each lanes as lane (lane.agent_id)}
          <span class="gp-chip" data-tone="accent" data-kind="label" title={lane.worktree_path || lane.branch}>
            <Bot class="w-3 h-3" />
            <span class="font-medium">{lane.agent_id}</span>
            <GitBranch class="w-2.5 h-2.5 opacity-70" />
            <span class="font-mono">{lane.branch}</span>
          </span>
        {/each}
      {/if}
      {#if peers.length > 0 || hiddenPeers > 0}
        <span class="lanes-label">Live peers{jobFilter ? ` on ${jobFilter}` : ""} ({shownPeers.live.length}):</span>
        {#if shownNotLive > 0}
          <button
            type="button"
            class="gp-chip"
            data-kind="label"
            data-testid="peers-not-live-btn"
            title="Resumable, dormant and exited sessions: open the peers panel to see them"
            onclick={() => {
              activeDrawer = "peers";
              void refreshPeersPanel();
            }}
          >
            {shownNotLive} not live
          </button>
        {/if}
        {#each shownPeers.live as peer (peer.peer_id)}
          {@const who = peerIdentity(peer)}
          <span
            class="gp-chip"
            data-tone="ok"
            data-kind="label"
            title={`${peer.peer_id} · ${peer.provider} · ${peer.surface} · ${peer.turn_state}${peer.branch ? ` · ${peer.branch}` : ""}${who.role ? ` · claims role ${who.role}` : ""}${who.jobId ? ` · job ${who.jobId}` : ""}`}
          >
            <Users class="w-3 h-3" />
            <span class="font-medium" class:font-mono={!who.named}>{who.name}</span>
            {#if who.role}<span class="claim-text strip-claim opacity-80">{who.role}</span>{/if}
            {#if who.jobId}<span class="claim-text strip-claim opacity-80">{who.jobId}</span>{/if}
            <span class="opacity-80">{peer.turn_state}</span>
          </span>
        {/each}
      {/if}
    </div>
  {/if}

  {#if activeDrawer === "peers"}
    <section class="composer-drawer space-y-3" data-testid="peers-handoffs-drawer" aria-label="Live peers, structured handoffs, and claim transfers">
      <div class="drawer-header">
        <span class="font-semibold text-xs">Live peers, structured handoffs &amp; claim transfer</span>
        <div class="flex items-center gap-1.5">
          <button type="button" class="gp-btn" data-size="sm" disabled={busy || !repoPath} onclick={() => void refreshPeersPanel()}>
            Refresh peers
          </button>
          <button type="button" class="gp-icon-btn" data-size="sm" onclick={() => (activeDrawer = "none")} aria-label="Close peers panel">
            <X class="w-3.5 h-3.5" />
          </button>
        </div>
      </div>

      <div class="grid grid-cols-1 md:grid-cols-2 gap-3 text-xs">
        <div class="space-y-1.5">
          <div class="font-medium text-textPrimary">Live peers{jobFilter ? ` on ${jobFilter}` : ""} ({shownPeers.live.length})</div>
          {#snippet peerRow(peer: ReconciledPeer)}
            {@const who = peerIdentity(peer)}
            <li class="rounded border border-edgeSoft px-2 py-1 flex items-center justify-between gap-2" data-testid="peer-row">
              <div class="min-w-0 space-y-0.5">
                {#if who.named || who.role || who.jobId}
                  <div class="flex flex-wrap items-center gap-1 min-w-0">
                    <span class="font-medium select-text" class:font-mono={!who.named} data-testid="peer-name">{who.name}</span>
                    {@render roleChip(who.role)}
                    {@render jobChip(who.jobId, true)}
                  </div>
                {/if}
                <div class="peer-facts">
                  <!-- The id is what the fields below take, so it can be selected and copied. -->
                  {#if who.named || (!who.role && !who.jobId)}
                    <span class="font-mono select-text" class:font-medium={!who.named} class:text-textMuted={who.named} data-testid="peer-id">{peer.peer_id}</span>
                    <span class="text-textMuted"> · </span>
                  {/if}
                  <span class="text-textMuted">{peer.provider} ({peer.surface})</span>
                  {#if peer.branch}<span class="font-mono text-textMuted"> · {peer.branch}</span>{/if}
                  {#if peer.liveness !== "live" && peer.liveness_reason}
                    <span class="text-textMuted"> · {peer.liveness_reason}</span>
                  {/if}
                </div>
              </div>
              <div class="flex items-center gap-1 shrink-0">
                <span class="gp-chip" data-kind="label" data-tone={peer.liveness === "live" ? "ok" : "neutral"}>{peer.liveness}</span>
                <span class="gp-chip" data-kind="label">{peer.turn_state}</span>
                {#if peer.capabilities?.supports_idle_wake}
                  <span class="gp-chip" data-kind="label" data-tone={peer.auto_wake ? "accent" : "neutral"}>wake:{peer.auto_wake ? "on" : "off"}</span>
                {/if}
              </div>
            </li>
          {/snippet}
          {#if shownPeers.live.length === 0}
            <p class="text-micro text-textMuted">{jobFilter ? `No live peers on job ${jobFilter}.` : "No live local peers right now."}</p>
          {:else}
            <ul class="space-y-1 max-h-36 overflow-y-auto" data-testid="peers-live-list">
              {#each shownPeers.live as peer (peer.peer_id)}
                {@render peerRow(peer)}
              {/each}
            </ul>
          {/if}
          {#if shownPeers.notLive.length > 0}
            <details class="text-micro" data-testid="peers-not-live-group">
              <summary class="cursor-pointer text-textMuted">
                Not live ({shownPeers.notLive.length}): resumable or unconfirmed sessions
              </summary>
              <ul class="mt-1 space-y-1 max-h-36 overflow-y-auto">
                {#each shownPeers.notLive as peer (peer.peer_id)}
                  {@render peerRow(peer)}
                {/each}
              </ul>
            </details>
          {/if}
          {#if showHiddenPeers}
            <p class="text-micro text-textMuted flex items-center gap-1.5 flex-wrap" data-testid="peers-hidden-note">
              Listing every peer, including exited, dormant and day-old sessions.
              <button type="button" class="gp-btn" data-size="sm" data-testid="peers-hide-hidden-btn" onclick={() => setShowHiddenPeers(false)}>
                Hide them
              </button>
            </p>
          {:else if hiddenPeers > 0 && peersHidden}
            <p class="text-micro text-textMuted flex items-center gap-1.5 flex-wrap" data-testid="peers-hidden-note">
              {hiddenPeers} older session(s){jobFilter ? " of any job" : ""} not listed: {peersHidden.exited} exited, {peersHidden.dormant} dormant IDE,
              {peersHidden.stale_resumable} resumable but idle over a day.
              <button type="button" class="gp-btn" data-size="sm" data-testid="peers-show-hidden-btn" onclick={() => setShowHiddenPeers(true)}>
                Show them
              </button>
            </p>
          {/if}

          <div class="pt-1 font-medium text-textPrimary">Atomic claim transfer</div>
          <div class="grid grid-cols-2 gap-1.5">
            <input type="text" class="gp-field" aria-label="Transfer claims from peer" placeholder="From peer" bind:value={transferFromPeer} />
            <input type="text" class="gp-field" aria-label="Transfer claims to peer" placeholder="To peer" bind:value={transferToPeer} />
          </div>
          <div class="flex gap-1.5">
            <input type="text" class="gp-field flex-1" aria-label="Files to transfer, comma-separated" placeholder="Files (comma-separated, optional = all)" bind:value={transferFilesText} />
            <button type="button" class="gp-btn" data-size="sm" disabled={busy || !repoPath} onclick={() => void handleClaimTransfer()}>
              Transfer claims
            </button>
          </div>
        </div>

        <div class="space-y-1.5">
          <div class="font-medium text-textPrimary">Structured handoffs{jobFilter ? ` on ${jobFilter}` : ""} ({shownHandoffs.length})</div>
          {#if shownHandoffs.length > 0}
            <ul class="space-y-1 max-h-36 overflow-y-auto">
              {#each shownHandoffs as h (h.handoff_id)}
                {@const giver = agentIdentity(h.from_peer, peers)}
                {@const taker = agentIdentity(h.to_peer, peers)}
                {@const limits = handoffLimitText(h, Date.now())}
                <li class="rounded border border-edgeSoft px-2 py-1 space-y-1" data-testid="handoff-row">
                  <div class="flex items-center justify-between gap-2">
                    <span class="font-medium truncate">{h.title}</span>
                    <span class="gp-chip" data-kind="label" data-tone={h.status === "completed" ? "ok" : h.status === "failed" || h.status === "declined" || h.lapsed ? "warn" : "accent"}>
                      {h.lapsed ? "lapsed" : h.status}
                    </span>
                  </div>
                  <div class="flex items-center gap-1 min-w-0">
                    <span class="text-micro text-textMuted font-mono truncate" title="{h.from_peer} → {h.to_peer}">
                      {giver.name} → {taker.name} · {h.files.length} file(s) · {h.symbols.length} symbol(s)
                    </span>
                    {@render jobChip(h.job_id ?? "", true)}
                  </div>
                  {#if limits}
                    <p
                      class="text-micro text-textMuted break-words"
                      data-testid="handoff-limits"
                      title="Checked on file edits in Claude Code, Codex and Cursor. Shell commands are not checked."
                    >
                      {limits}
                    </p>
                  {/if}
                  <div class="flex flex-wrap gap-1">
                    <!-- A lapsed offer can no longer be taken: the bus closes it on its next write. -->
                    {#if h.status === "offered" && !h.lapsed}
                      <!-- Limits hold for a session, so the bus refuses a person's accept. -->
                      {#if !h.authority}
                        <button type="button" class="gp-btn" data-size="sm" disabled={busy} onclick={() => void handleTransitionHandoff(h.handoff_id, "accept")}>Accept</button>
                      {:else}
                        <span class="text-micro text-textMuted self-center">Its agent has to accept it</span>
                      {/if}
                      <button type="button" class="gp-btn" data-size="sm" disabled={busy} onclick={() => void handleTransitionHandoff(h.handoff_id, "decline")}>Decline</button>
                    {:else if h.status === "accepted"}
                      <button type="button" class="gp-btn" data-size="sm" disabled={busy} onclick={() => void handleTransitionHandoff(h.handoff_id, "progress")}>Start</button>
                    {:else if h.status === "in_progress"}
                      <button type="button" class="gp-btn" data-size="sm" disabled={busy} onclick={() => void handleTransitionHandoff(h.handoff_id, "complete")}>Complete</button>
                      <button type="button" class="gp-btn" data-size="sm" disabled={busy} onclick={() => void handleTransitionHandoff(h.handoff_id, "fail")}>Fail</button>
                    {/if}
                    {#if (h.status === "offered" && !h.lapsed) || h.status === "accepted" || h.status === "in_progress"}
                      <button type="button" class="gp-btn" data-size="sm" disabled={busy} onclick={() => void handleTransitionHandoff(h.handoff_id, "cancel")}>Cancel</button>
                    {/if}
                  </div>
                </li>
              {/each}
            </ul>
          {/if}
          <div class="grid grid-cols-2 gap-1.5">
            <input type="text" class="gp-field" aria-label="Hand off to peer" placeholder="To peer (e.g. codex-1)" bind:value={handoffToPeer} />
            <input type="text" class="gp-field" aria-label="Handoff title" placeholder="Handoff title" bind:value={handoffTitle} />
          </div>
          <input type="text" class="gp-field w-full" aria-label="Handoff summary" placeholder="Summary / context" bind:value={handoffSummary} />
          <div class="grid grid-cols-2 gap-1.5">
            <input type="text" class="gp-field" aria-label="Handoff files, comma-separated" placeholder="Files (comma-separated)" bind:value={handoffFilesText} />
            <input type="text" class="gp-field" aria-label="Handoff symbols, comma-separated" placeholder="Symbols (comma-separated)" bind:value={handoffSymbolsText} />
          </div>
          <div class="flex items-center justify-between gap-2">
            <Checkbox
              label="Transfer claims with handoff"
              checked={handoffTransferClaims}
              onchange={(next) => (handoffTransferClaims = next)}
            />
            <button type="button" class="gp-btn" data-size="sm" data-variant="primary" disabled={busy || !repoPath} onclick={() => void handleOfferHandoff()}>
              Offer handoff
            </button>
          </div>
        </div>
      </div>
    </section>
  {/if}

  {#if activeDrawer === "ask"}
    <section class="composer-drawer" data-testid="new-ask-drawer" aria-label="New structured ask">
      <div class="drawer-header">
        <span class="font-semibold text-xs">Post a structured ask or agent handoff</span>
        <button type="button" class="gp-icon-btn" data-size="sm" onclick={() => (activeDrawer = "none")} aria-label="Close new ask form">
          <X class="w-3.5 h-3.5" />
        </button>
      </div>
      <div class="drawer-grid">
        <select bind:value={newAskType} class="gp-select" aria-label="Ask type">
          <option value="decide">Decide (choices + recommendation)</option>
          <option value="do">Do (action checklist)</option>
          <option value="answer">Answer (direct question)</option>
          <option value="review">Review (branch or target)</option>
        </select>
        <input
          type="text"
          aria-label="Target agent"
          placeholder="Target agent (optional, e.g. claude-worker-1)"
          bind:value={newAskToAgent}
          class="gp-field"
        />
        <input
          type="text"
          aria-label="Branch or review target"
          placeholder="Branch or review target (optional)"
          bind:value={newAskBranch}
          class="gp-field"
        />
      </div>
      <input
        type="text"
        aria-label="Question or ask title"
        placeholder="Question or ask title…"
        bind:value={newAskTitle}
        class="gp-field w-full mt-2"
      />
      {#if newAskType === "decide"}
        <textarea
          rows="2"
          aria-label="Choices, one per line"
          placeholder="Choices, one per line (at least 2)…"
          bind:value={newAskOptionsText}
          class="gp-field gp-field-multi w-full mt-2"
        ></textarea>
        <input
          type="text"
          aria-label="Recommended choice"
          placeholder="Recommended choice (optional)…"
          bind:value={newAskRecommendation}
          class="gp-field w-full mt-2"
        />
      {:else if newAskType === "do"}
        <textarea
          rows="3"
          aria-label="Checklist steps, one per line"
          placeholder="Checklist steps, one per line…"
          bind:value={newAskStepsText}
          class="gp-field gp-field-multi w-full mt-2"
        ></textarea>
      {/if}
      <input
        type="text"
        aria-label="Summary or context notes"
        placeholder="Summary or context notes (optional)…"
        bind:value={newAskSummary}
        class="gp-field w-full mt-2"
      />
      <div class="drawer-actions">
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={busy}
          onclick={handlePostStructuredAsk}
          data-testid="submit-new-ask-btn"
        >
          <Send class="w-3.5 h-3.5" /> Post ask
        </button>
      </div>
    </section>
  {:else if activeDrawer === "decompose"}
    <section class="composer-drawer" data-testid="decompose-task-drawer" aria-label="Break down task">
      <div class="drawer-header">
        <span class="font-semibold text-xs">Break down a task and start an agent</span>
        <button type="button" class="gp-icon-btn" data-size="sm" onclick={() => (activeDrawer = "none")} aria-label="Close task breakdown form">
          <X class="w-3.5 h-3.5" />
        </button>
      </div>
      <div class="drawer-grid">
        <input
          type="text"
          aria-label="Parent task title"
          placeholder="Parent task title…"
          bind:value={breakdownTitle}
          class="gp-field"
        />
        <input
          type="text"
          aria-label="Assign agent"
          placeholder="Assign agent (optional, e.g. agy-worker)"
          bind:value={breakdownAssignee}
          class="gp-field"
        />
        <input
          type="text"
          aria-label="Branch"
          placeholder="Branch (optional)"
          bind:value={breakdownBranch}
          class="gp-field"
        />
      </div>
      <input
        type="text"
        aria-label="Parent description or acceptance context"
        placeholder="Parent description or acceptance context (optional)…"
        bind:value={breakdownDescription}
        class="gp-field w-full mt-2"
      />
      <textarea
        rows="3"
        aria-label="Subtasks, one per line"
        placeholder="Subtasks, one per line…"
        bind:value={breakdownSubtasksText}
        class="gp-field gp-field-multi w-full mt-2"
      ></textarea>
      {#if previewPlan.subtasks.length > 0}
        <div class="plan-preview">
          <span class="text-xs text-textMuted">
            Will file parent + {previewPlan.subtasks.length} linked {previewPlan.subtasks.length === 1 ? "subtask" : "subtasks"} ({previewPlan.subtasks.map((s) => s.key).join(", ")})
          </span>
        </div>
      {/if}
      <div class="drawer-actions">
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={busy || !breakdownTitle.trim() || previewPlan.subtasks.length === 0}
          onclick={handleDecomposeTask}
          data-testid="submit-decompose-btn"
        >
          <Layers class="w-3.5 h-3.5" /> File subtasks and post handoff
        </button>
      </div>
    </section>
  {/if}

  {#if error}
    <div class="inbox-alert">
      <div class="gp-notice" data-tone="danger" role="alert">
        <AlertCircle class="w-4 h-4 shrink-0" style="color: var(--gp-notice-ink)" />
        <span class="min-w-0 flex-1">{error}</span>
        <button type="button" class="gp-icon-btn" data-size="sm" onclick={() => (error = "")} aria-label="Dismiss error">
          <X class="w-3.5 h-3.5" />
        </button>
      </div>
    </div>
  {/if}

  {#if notice}
    <div class="inbox-alert">
      <div class="gp-notice" data-tone={notice === undelivered ? "warn" : "ok"} role="status">
        {#if notice === undelivered}
          <AlertCircle class="w-4 h-4 shrink-0" style="color: var(--gp-notice-ink)" />
        {:else}
          <CheckCircle2 class="w-4 h-4 shrink-0" style="color: var(--gp-notice-ink)" />
        {/if}
        <span class="min-w-0 flex-1">{notice}</span>
        <button type="button" class="gp-icon-btn" data-size="sm" onclick={() => (notice = "")} aria-label="Dismiss notice">
          <X class="w-3.5 h-3.5" />
        </button>
      </div>
    </div>
  {/if}

  {#if selectedKeys.size > 0}
    <div class="batch-toolbar" data-testid="inbox-batch-toolbar" role="region" aria-label="Batch thread actions">
      <div class="batch-meta">
        <span class="font-medium">{selectedKeys.size} selected</span>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          onclick={handleClearSelection}
          disabled={busy}
          data-testid="batch-clear-btn"
        >
          Clear
        </button>
      </div>
      <div class="batch-actions">
        <button
          type="button"
          class="gp-btn text-danger"
          data-size="sm"
          onclick={() => void handleBatchWithdraw()}
          disabled={busy || selectedOpenCount === 0}
          data-testid="batch-withdraw-btn"
          title="Withdraw all open asks among selected threads"
        >
          <XCircle class="w-3.5 h-3.5" /> Batch withdraw open asks ({selectedOpenCount})
        </button>
        <input
          type="text"
          class="gp-field"
          placeholder="Concise resolution note…"
          aria-label="Batch resolution note"
          bind:value={batchNote}
          disabled={busy}
          onkeydown={(e) => {
            if (e.key === "Enter" && batchNote.trim()) {
              e.preventDefault();
              void handleBatchResolve();
            }
          }}
        />
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          onclick={() => void handleBatchResolve()}
          disabled={busy || !batchNote.trim()}
          data-testid="batch-resolve-btn"
        >
          <CheckCircle2 class="w-3.5 h-3.5" /> Batch resolve note
        </button>
      </div>
    </div>
  {/if}

  <!-- Split Pane: Threads & Detail -->
  <div class="inbox-body">
    <!-- Thread List Pane -->
    <aside class="threads-pane gp-float-card" aria-label="Conversation threads">
      {#if filteredThreads.length > 0}
        <div class="threads-pane-tools">
          <Checkbox
            label="Select visible ({filteredThreads.length})"
            checked={visibleSelection === "all"}
            indeterminate={visibleSelection === "some"}
            disabled={busy}
            testId="thread-select-all"
            onchange={handleSelectAllVisible}
          />
        </div>
      {/if}
      {#if filteredThreads.length === 0}
        <div data-testid="empty-threads">
          <EmptyState
            compact
            icon={MessageSquare}
            title="No threads found"
            hint={emptyThreadsHint}
          />
        </div>
      {:else}
        <ul class="threads-list" role="list">
          {#each filteredThreads as thread (thread.thread_key)}
            {@const isSelected = selectedThread?.thread_key === thread.thread_key}
            {@const ask = thread.ask_type}
            {@const from = threadIdentity(thread, peers)}
            <!-- A thread can span jobs: under a filter the card shows the job it was kept for. -->
            {@const job = jobFilter || (threadJobs(thread)[0] ?? "")}
            <li class="thread-row">
              <span class="thread-checkbox" data-testid="thread-select-{thread.thread_key}">
                <Checkbox
                  checked={selectedKeys.has(thread.thread_key)}
                  onchange={() => handleToggleThreadSelect(thread.thread_key)}
                  ariaLabel="Select thread {thread.title}"
                />
              </span>
              <button
                type="button"
                class="thread-card"
                class:selected={isSelected}
                data-status={thread.status}
                onclick={() => selectThread(thread.thread_key)}
                data-testid="thread-card-{thread.thread_key}"
              >
                <div class="thread-card-header">
                  <div class="thread-meta">
                    {#if ask === "decide"}
                      <span class="gp-chip" data-tone="accent" data-kind="label" title="Decision ask">
                        <Vote class="w-3 h-3" /> Decide
                      </span>
                    {:else if ask === "do"}
                      <span class="gp-chip" data-tone="info" data-kind="label" title="Checklist ask">
                        <ListTodo class="w-3 h-3" /> Do
                      </span>
                    {:else if ask === "answer"}
                      <span class="gp-chip" data-tone="warn" data-kind="label" title="Question ask">
                        <HelpCircle class="w-3 h-3" /> Answer
                      </span>
                    {:else if ask === "review"}
                      <span class="gp-chip" data-tone="neutral" data-kind="label" title="Review ask">
                        <FileCode class="w-3 h-3" /> Review
                      </span>
                    {/if}
                    <span class="agent-name" title="Sender agent: {thread.from_agent}">
                      <Bot class="w-2.5 h-2.5 shrink-0" />
                      <span class="agent-name-text">{from.name}</span>
                    </span>
                    {@render hostChip(from.host)}
                    {#if isMobileOriginated(thread.from_agent)}
                      <span class="gp-chip" data-tone="accent" data-kind="label" data-testid="mobile-origin-badge" title="Sent from Graft Mobile on phone">
                        Phone · Graft Mobile
                      </span>
                    {/if}
                  </div>

                  <span class="gp-chip" data-tone={STATUS_TONE[thread.status] ?? "neutral"} data-kind="label">
                    {thread.status}
                  </span>
                </div>

                {#if from.role || job}
                  <div class="thread-claims">
                    {@render roleChip(from.role)}
                    {@render jobChip(job, false)}
                  </div>
                {/if}

                <h4 class="thread-title" title={thread.title}>{thread.title}</h4>

                <div class="thread-footer">
                  <span class="thread-slug font-mono" title={thread.thread_key}>{thread.thread_key}</span>
                  <span class="thread-time" title={new Date(thread.updated_at_ms).toLocaleString()}>
                    {formatRelativeTime(thread.updated_at_ms)}
                  </span>
                </div>
              </button>
            </li>
          {/each}
        </ul>
      {/if}
      {#if threadTotal > threads.length}
        <p class="threads-cut text-micro text-textMuted" data-testid="threads-cut-note">
          Only the newest {threads.length} of {threadTotal} threads are loaded. Older ones are not listed or searched here.
        </p>
      {/if}
    </aside>

    <!-- Thread Detail Pane -->
    <main class="thread-detail-pane" aria-label="Thread detail">
      {#if !selectedThread}
        <EmptyState compact icon={MessageSquare} title="Select a thread" hint="Pick a thread to view details and respond." />
      {:else}
        <!-- Selected Thread Header -->
        <header class="detail-header">
          <div class="detail-header-main">
            <h3 class="detail-title">{selectedThread.title}</h3>
            <div class="detail-tags">
              <span class="detail-key font-mono">{selectedThread.thread_key}</span>
              <span class="gp-chip" data-tone={STATUS_TONE[selectedThread.status] ?? "neutral"} data-kind="label">{selectedThread.status}</span>
              {#if isMobileOriginated(selectedThread.from_agent)}
                <span class="gp-chip" data-tone="accent" data-kind="label" data-testid="detail-mobile-origin-badge">
                  Phone · Graft Mobile
                </span>
              {/if}
              <span class="agent-route">
                <Bot class="w-3 h-3" />
                <span title={selectedThread.from_agent}>{selectedFrom?.name ?? selectedThread.from_agent}</span>
                {#if selectedThread.to_agent}
                  <ChevronRight class="w-2.5 h-2.5" />
                  <span title={selectedThread.to_agent}>{agentIdentity(selectedThread.to_agent, peers).name}</span>
                {/if}
              </span>
              {@render hostChip(selectedFrom?.host)}
              {#each threadJobs(selectedThread) as job (job)}
                {@render jobChip(job, true)}
              {/each}
            </div>
          </div>

          <div class="detail-header-actions">
            {#if currentMobileKickoff}
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                onclick={() => currentMobileKickoff && void handleLaunchMobileKickoff(currentMobileKickoff)}
                disabled={busy}
                data-testid="mobile-launch-session-btn"
                title="Run the mobile-requested {currentMobileKickoff.provider} ({currentMobileKickoff.mode}) session"
              >
                <Bot class="w-3.5 h-3.5" /> Run session
              </button>
            {/if}
            {#if currentMobileBreakdown}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                onclick={() => currentMobileBreakdown && void handleApplyMobileBreakdown(currentMobileBreakdown)}
                disabled={busy}
                data-testid="mobile-apply-subtasks-btn"
                title="Apply {currentMobileBreakdown.steps.length} subtasks from mobile companion"
              >
                <Layers class="w-3.5 h-3.5" /> Apply subtasks
              </button>
            {/if}
            {#if linkedTaskId && onopenTask}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                onclick={() => linkedTaskId && onopenTask(linkedTaskId)}
                data-testid="open-task-btn"
                title="Open linked board task"
              >
                <Layers class="w-3.5 h-3.5" /> Open task
              </button>
            {/if}
            {#if selectedThread.status === "open" && !isWithdrawing}
              <button
                type="button"
                class="gp-btn text-danger"
                data-size="sm"
                onclick={() => (isWithdrawing = true)}
                title="Withdraw this ask"
              >
                <XCircle class="w-3.5 h-3.5" /> Withdraw ask
              </button>
            {/if}
          </div>
        </header>

        <!-- Direct Agent Kickoff Bar -->
        <div class="kickoff-bar" data-testid="kickoff-agent-bar" role="region" aria-label="Kick off agent">
          <span class="kickoff-label">
            <Bot class="w-3.5 h-3.5 text-accent" /> Delegate thread:
          </span>
          <select
            class="gp-select"
            aria-label="Kickoff agent provider"
            bind:value={kickoffProvider}
            disabled={busy}
          >
            {#each KICKOFF_PROVIDERS as provider (provider.id)}
              <option value={provider.id}>{provider.label}</option>
            {/each}
          </select>
          <select
            class="gp-select"
            aria-label="Kickoff session mode"
            bind:value={kickoffMode}
            disabled={busy}
          >
            <option value="managed">Managed (warm)</option>
            <option value="terminal">Terminal</option>
          </select>
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            onclick={() => void handleKickOffAgent()}
            disabled={busy}
            data-testid="kickoff-agent-btn"
          >
            <Bot class="w-3.5 h-3.5" /> Kick off agent
          </button>
        </div>

        <!-- Withdraw Modal/Banner -->
        {#if isWithdrawing}
          <div class="withdraw-banner" role="region" aria-label="Withdraw ask">
            <div class="withdraw-header">
              <span class="font-medium">Withdraw ask</span>
              <button
                type="button"
                class="gp-icon-btn"
                data-size="sm"
                onclick={() => (isWithdrawing = false)}
                aria-label="Cancel withdraw"
              >
                <X class="w-3.5 h-3.5" />
              </button>
            </div>
            <p class="text-xs text-textMuted mb-2">
              Explain why this ask is being withdrawn (e.g. resolved independently or obsolete).
            </p>
            <div class="withdraw-inputs">
              <input
                type="text"
                aria-label="Reason for withdrawal"
                placeholder="Reason for withdrawal…"
                bind:value={withdrawReason}
                class="gp-field flex-1"
              />
              <button
                type="button"
                class="gp-btn"
                data-variant="danger"
                data-size="sm"
                onclick={handleWithdraw}
                disabled={busy}
              >
                Confirm withdrawal
              </button>
            </div>
          </div>
        {/if}

        <!-- Interactive Structured Ask Widget (when ask is Open) -->
        {#if showsAnswerForm && currentAsk}
          <section class="structured-ask-box gp-card" data-testid="structured-ask-box" data-waylode-protected="true">
            <div class="ask-header">
              <div class="ask-type-label {currentAsk.ask_type}">
                {#if currentAsk.ask_type === "decide"}
                  <Vote class="w-4 h-4" /> Structured decision request
                {:else if currentAsk.ask_type === "do"}
                  <ListTodo class="w-4 h-4" /> Structured action checklist
                {:else if currentAsk.ask_type === "answer"}
                  <HelpCircle class="w-4 h-4" /> Information request
                {:else if currentAsk.ask_type === "review"}
                  <FileCode class="w-4 h-4" /> Code review request
                {/if}
              </div>
              <span class="text-xs text-textMuted">Requires developer response</span>
            </div>

            <!-- Question/Prompt -->
            <p class="ask-prompt">
              <!-- The inbox holds one repository's asks, so `#12` in one is that repository's. -->
              <PullRequestText
                text={currentAsk.question || currentAsk.prompt || currentAsk.title || selectedThread.title}
                {repoPath}
              />
            </p>

            {#if currentAsk.summary && currentAsk.ask_type !== "review"}
              <p class="text-xs text-textMuted mb-3"><PullRequestText text={currentAsk.summary} {repoPath} /></p>
            {/if}

            <!-- Case 1: DECIDE -->
            {#if currentAsk.ask_type === "decide" && currentAsk.options}
              <div class="decide-options">
                {#each currentAsk.options as option, idx}
                  {@const isRec =
                    currentAsk.recommendation === option ||
                    (typeof currentAsk.default_option === "number" && currentAsk.default_option === idx)}
                  <button
                    type="button"
                    class="gp-row w-full text-left"
                    data-selected={selectedDecision === option}
                    onclick={() => (selectedDecision = option)}
                    data-testid="decide-option-{option}"
                  >
                    <span class="option-check">
                      {#if selectedDecision === option}
                        <Check class="w-3.5 h-3.5" />
                      {/if}
                    </span>
                    <span class="option-text">{option}</span>
                    {#if isRec}
                      <span class="gp-chip ml-auto" data-tone="ok" data-kind="label" title="Agent recommended">Recommended</span>
                    {/if}
                  </button>
                {/each}
              </div>

              <div class="ask-actions">
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="primary"
                  data-size="sm"
                  disabled={!selectedDecision || busy}
                  onclick={() => selectedDecision && handleAnswerDecision(selectedDecision)}
                  data-testid="confirm-decision-btn"
                >
                  <CheckCircle2 class="w-3.5 h-3.5" /> Confirm decision
                </button>
              </div>

            <!-- Case 2: DO -->
            {:else if currentAsk.ask_type === "do" && currentDoSteps}
              {#if currentStepRollup}
                <div class="rollup-summary" data-testid="subtask-rollup">
                  <span class="text-xs text-textMuted">
                    {formatSubtaskProgress(currentStepRollup)}
                  </span>
                </div>
              {/if}
              <div class="do-checklist">
                {#each currentDoSteps as step, idx}
                  <div class="checklist-item">
                    <span data-testid="do-step-{idx}">
                      <Checkbox
                        checked={completedSteps[idx] === true}
                        onchange={(next) => (completedSteps[idx] = next)}
                        ariaLabel="Mark done: {step}"
                      />
                    </span>
                    <span class="step-text" class:checked={completedSteps[idx]}>{step}</span>
                  </div>
                {/each}
              </div>

              {#if currentAsk.notes}
                <p class="text-xs text-textMuted italic mt-2">{currentAsk.notes}</p>
              {/if}

              <div class="ask-actions">
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="primary"
                  data-size="sm"
                  disabled={busy}
                  onclick={handleCompleteSteps}
                  data-testid="complete-steps-btn"
                >
                  <CheckCircle2 class="w-3.5 h-3.5" /> Mark steps done
                </button>
              </div>

            <!-- Case 3: ANSWER -->
            {:else if currentAsk.ask_type === "answer"}
              <div class="answer-box">
                <textarea
                  rows="3"
                  aria-label="Your answer for the agent"
                  placeholder="Type your answer for the agent…"
                  bind:value={textAnswer}
                  class="gp-field gp-field-multi w-full mb-2"
                  data-testid="answer-input"
                ></textarea>
                <div class="ask-actions">
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    disabled={!textAnswer.trim() || busy}
                    onclick={handleSubmitAnswer}
                    data-testid="submit-answer-btn"
                  >
                    <Send class="w-3.5 h-3.5" /> Submit answer
                  </button>
                </div>
              </div>

            <!-- Case 4: REVIEW -->
            {:else if currentAsk.ask_type === "review"}
              <div class="review-box">
                {#if currentAsk.target || currentAsk.branch}
                  <div class="review-field">
                    <span class="field-label">Target:</span>
                    <span class="font-mono text-xs">{currentAsk.target || currentAsk.branch}</span>
                  </div>
                {/if}
                {#if currentAsk.summary}
                  <div class="review-summary">
                    <span class="field-label">Summary:</span>
                    <p class="text-xs">{currentAsk.summary}</p>
                  </div>
                {/if}
                {#if currentAsk.diff}
                  <pre class="review-diff"><code>{currentAsk.diff}</code></pre>
                {/if}

                <div class="review-feedback">
                  <input
                    type="text"
                    aria-label="Review notes or requested changes"
                    placeholder="Optional review notes or requested changes…"
                    bind:value={reviewNotes}
                    class="gp-field w-full mb-2"
                  />
                  <div class="ask-actions split">
                    <button
                      type="button"
                      class="gp-btn"
                      data-variant="primary"
                      data-size="sm"
                      disabled={busy}
                      onclick={() => handleSubmitReview(true)}
                      data-testid="approve-review-btn"
                    >
                      <Check class="w-3.5 h-3.5" /> Approve
                    </button>
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={busy}
                      onclick={() => handleSubmitReview(false)}
                      data-testid="reject-review-btn"
                    >
                      <X class="w-3.5 h-3.5" /> Request changes
                    </button>
                  </div>
                </div>
              </div>
            {/if}
          </section>
        {/if}

        <!-- Status Callout when Answered or Withdrawn -->
        {#if selectedThread.status === "answered"}
          <div class="thread-status-banner">
            <div class="gp-notice" data-tone="ok">
              <CheckCircle2 class="w-4 h-4 shrink-0" style="color: var(--gp-notice-ink)" />
              <span>This ask has been answered and resolved.</span>
            </div>
          </div>
        {:else if selectedThread.status === "withdrawn"}
          <div class="thread-status-banner">
            <div class="gp-notice" data-tone="info">
              <XCircle class="w-4 h-4 shrink-0" style="color: var(--gp-notice-ink)" />
              <span>This ask was withdrawn.</span>
            </div>
          </div>
        {/if}

        <!-- Message History Timeline -->
        <section class="messages-timeline" aria-label="Message history">
          <h4 class="timeline-heading">
            <MessageSquare class="w-3.5 h-3.5" /> Timeline ({selectedThread.messages.length})
          </h4>

          <div class="timeline-list">
            {#each selectedThread.messages as msg, idx (msg.seq ?? idx)}
              {@const isDev = msg.from_agent === "developer" || msg.from_agent === "human-dev"}
              {@const from = messageIdentity(msg)}
              <div class="timeline-message" class:developer={isDev}>
                <div class="message-header">
                  <div class="author-badge">
                    {#if isDev}
                      <User class="w-3 h-3 text-accent" />
                      <span class="font-medium">Developer</span>
                    {:else}
                      <Bot class="w-3 h-3 text-info shrink-0" />
                      <span class="font-medium">{from.name}</span>
                      <!-- A callsign is self-claimed, so the id it answers to stays readable beside it. -->
                      {#if from.named}
                        <span class="sender-id font-mono" title={msg.from_agent} data-testid="sender-id">{msg.from_agent}</span>
                      {/if}
                      {@render hostChip(from.host)}
                      {@render roleChip(from.role)}
                      {@render jobChip(from.jobId, true)}
                    {/if}
                    {#if isMobileOriginated(msg.from_agent)}
                      <span class="gp-chip" data-tone="accent" data-kind="label" data-testid="timeline-mobile-origin-badge" title="Sent from Graft Mobile on phone">
                        Phone · Graft Mobile
                      </span>
                    {/if}
                  </div>

                  <span class="gp-chip" data-tone="neutral" data-kind="label">{msg.kind}</span>
                  <span class="msg-time">{formatRelativeTime(msg.created_at_ms)}</span>
                </div>

                <div class="message-content">
                  {#if msg.kind === "ask" && parseStructuredAsk(msg.body)}
                    {@const a = parseStructuredAsk(msg.body)}
                    <div class="parsed-ask-snippet">
                      <span class="font-semibold text-xs">
                        {a?.ask_type ? a.ask_type.charAt(0).toUpperCase() + a.ask_type.slice(1) : ""}: <PullRequestText text={a?.question || a?.prompt || a?.title || ""} {repoPath} />
                      </span>
                      {#if a?.options}
                        <span class="text-xs text-textMuted">Choices: {a.options.join(", ")}</span>
                      {/if}
                    </div>
                  {:else}
                    <p class="message-text"><PullRequestText text={msg.body} {repoPath} /></p>
                  {/if}
                </div>
              </div>
            {/each}
          </div>
        </section>

        <!-- Quick Reply Composer -->
        <footer class="reply-composer">
          <div class="composer-inner">
            <textarea
              rows="2"
              aria-label="Message to thread"
              placeholder="Send message to thread…"
              bind:value={replyText}
              class="gp-field gp-field-multi flex-1"
              onkeydown={(e) => {
                if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
                  e.preventDefault();
                  handleSendCustomReply();
                }
              }}
            ></textarea>
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              data-size="md"
              disabled={!replyText.trim() || busy}
              onclick={handleSendCustomReply}
              aria-label="Send reply"
              title="Send reply ({shortcutTextLabel('⌘↵', $hostPlatform.os)})"
            >
              <Send class="w-3.5 h-3.5" />
            </button>
          </div>
        </footer>
      {/if}
    </main>
  </div>
</div>

<style>
  /* Tone separates, lines do not (design language section 3): the toolbar, the
     strips and the panes are told apart by a tonal step and by spacing, never
     by a hairline. Buttons, chips, fields and notices are the app's own
     (gp-btn, gp-chip, gp-field, gp-select, gp-notice); what is left here is
     layout and the tonal steps. */
  .agent-inbox {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 480px;
    background: var(--mac-fill-surface, rgb(var(--c-surface)));
    color: rgb(var(--c-text));
    font-size:var(--text-xs);
    border-radius: var(--gp-r-md);
    overflow: hidden;
  }

  /* Embedded in the Agents pane it is part of that pane, not a panel laid on
     it: the pane's own background shows through and the outer box goes. */
  .agent-inbox.embedded {
    background: transparent;
    border-radius: 0;
    min-height: 0;
  }

  .agent-inbox.embedded .inbox-toolbar {
    background: transparent;
    padding: 8px 14px;
  }

  .agent-inbox.embedded .threads-pane,
  .agent-inbox.embedded .thread-detail-pane {
    background: transparent;
  }

  /* Toolbar */
  .inbox-toolbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 10px 16px;
    background: var(--mac-fill-surface-hover, rgb(var(--c-surface-hover)));
    flex-wrap: wrap;
  }

  .toolbar-title {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .toolbar-actions {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }

  .lanes-strip {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 6px 16px;
    background: rgb(var(--c-bg) / 0.5);
    overflow-x: auto;
    font-size:var(--text-meta);
  }

  .lanes-label {
    color: rgb(var(--c-text-muted));
    font-weight: 600;
    white-space: nowrap;
  }

  /* The strip scrolls sideways; a chip that shrank to fit drew as an empty pill. */
  .lanes-strip > :global(*) {
    flex-shrink: 0;
  }

  .composer-drawer {
    padding: 12px 16px;
    background: var(--mac-fill-bg, rgb(var(--c-bg)));
  }

  .drawer-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    margin-bottom: 8px;
  }

  .drawer-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));
    gap: 8px;
  }

  .mt-2 {
    margin-top: 8px;
  }

  .plan-preview {
    margin-top: 6px;
  }

  .drawer-actions {
    display: flex;
    justify-content: flex-end;
    margin-top: 8px;
  }

  .detail-header-actions {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .rollup-summary {
    margin-bottom: 8px;
  }

  /* Alerts: the notice carries the tone; this only insets it. */
  .inbox-alert {
    padding: 8px 14px 0;
  }

  /* Body Split */
  .inbox-body {
    display: flex;
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }

  /* Threads Pane: one tonal step below the detail pane. */
  .threads-pane {
    width: 320px;
    flex-shrink: 0;
    overflow-y: auto;
  }

  .threads-list {
    list-style: none;
    margin: 0;
    padding: 6px;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  /* A thread is a multi-line row: tone on rest, accent on hover and selection.
     It shares its row with the selection checkbox, so it takes the space that is
     left (flex: 1) and may shrink below its one-line title (min-width: 0);
     `width: 100%` plus the checkbox pushed it past the column's clip. */
  .thread-card {
    flex: 1 1 0;
    min-width: 0;
    text-align: left;
    background: var(--mac-fill-bg, rgb(var(--c-bg)));
    border-radius: var(--gp-r-md);
    padding: 10px 12px;
    cursor: pointer;
    display: flex;
    flex-direction: column;
    gap: 6px;
    color: inherit;
    transition-property: color, background-color;
    transition-duration: var(--gp-dur-instant);
    transition-timing-function: var(--gp-ease-effect);
  }

  .thread-card:hover {
    background: var(--mac-fill-surface-hover, rgb(var(--c-surface-hover)));
  }

  .thread-card.selected {
    background: rgb(var(--c-accent) / 0.12);
  }

  .thread-card-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
  }

  /* The status chip keeps its size; the meta side gives way. */
  .thread-card-header > .gp-chip {
    flex-shrink: 0;
  }

  .thread-meta {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
    min-width: 0;
  }

  /* A sender is often a bare session uuid: one line, cut with an ellipsis. */
  .agent-name {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    min-width: 0;
    max-width: 100%;
    font-size:var(--text-meta);
    color: rgb(var(--c-text-muted));
  }

  .agent-name-text {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .thread-title {
    margin: 0;
    font-size:var(--text-xs);
    font-weight: 600;
    line-height: 1.3;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .thread-footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    font-size:var(--text-micro);
    color: rgb(var(--c-text-muted));
  }

  .thread-slug {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .thread-time {
    flex-shrink: 0;
    white-space: nowrap;
  }

  /* Detail Pane */
  .thread-detail-pane {
    flex: 1;
    display: flex;
    flex-direction: column;
    min-width: 0;
    overflow-y: auto;
    background: var(--mac-fill-surface, rgb(var(--c-surface)));
  }

  .detail-header {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 12px;
    padding: 14px 18px;
    background: rgb(var(--c-bg) / 0.35);
  }

  .detail-header-main {
    flex: 1 1 auto;
    min-width: 0;
  }

  .detail-title {
    margin: 0 0 6px 0;
    font-size:var(--text-base);
    font-weight: 600;
    overflow-wrap: anywhere;
  }

  .detail-tags {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
    font-size:var(--text-meta);
  }

  .agent-route {
    display: inline-flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 4px;
    min-width: 0;
    overflow-wrap: anywhere;
    color: rgb(var(--c-text-muted));
  }

  .withdraw-banner {
    margin: 12px 18px;
    padding: 12px;
    background: rgb(var(--c-danger) / 0.1);
    border-radius: var(--gp-r-md);
  }

  .withdraw-header {
    display: flex;
    justify-content: space-between;
    align-items: center;
    margin-bottom: 4px;
  }

  .withdraw-inputs {
    display: flex;
    gap: 8px;
  }

  /* Structured Ask Box (a gp-card) */
  .structured-ask-box {
    margin: 14px 18px;
    padding: 14px;
    --gp-pad: 14px;
  }

  .ask-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    margin-bottom: 10px;
  }

  .ask-type-label {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-weight: 600;
    font-size:var(--text-xs);
    color: rgb(var(--c-accent));
  }

  .ask-prompt {
    font-size:var(--text-sm);
    font-weight: 500;
    margin: 0 0 12px 0;
  }

  .decide-options {
    display: flex;
    flex-direction: column;
    gap: 6px;
    margin-bottom: 12px;
  }

  .option-check {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 16px;
    height: 16px;
    flex-shrink: 0;
  }

  .do-checklist {
    display: flex;
    flex-direction: column;
    gap: 6px;
    margin-bottom: 12px;
  }

  .checklist-item {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size:var(--text-xs);
  }

  .step-text.checked {
    text-decoration: line-through;
    color: rgb(var(--c-text-muted));
  }

  .ask-actions {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
  }

  .ask-actions.split {
    justify-content: flex-start;
  }

  .review-diff {
    background: var(--mac-fill-bg, rgb(var(--c-bg)));
    padding: 8px;
    border-radius: var(--gp-r-xs);
    max-height: 140px;
    overflow: auto;
    font-size:var(--text-meta);
    margin: 8px 0;
  }

  /* Status Banner: the notice carries the tone; this only insets it. */
  .thread-status-banner {
    margin: 12px 18px;
  }

  /* Timeline */
  .messages-timeline {
    flex: 1;
    padding: 14px 18px;
    overflow-y: auto;
  }

  .timeline-heading {
    display: flex;
    align-items: center;
    gap: 6px;
    margin: 0 0 12px 0;
    font-size:var(--text-xs);
    font-weight: 600;
    color: rgb(var(--c-text-muted));
  }

  .timeline-list {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .timeline-message {
    padding: 8px 12px;
    background: rgb(var(--c-bg) / 0.5);
    border-radius: var(--gp-r-sm);
  }

  .timeline-message.developer {
    background: rgb(var(--c-accent) / 0.1);
  }

  .message-header {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 8px;
    font-size:var(--text-meta);
    margin-bottom: 4px;
  }

  .author-badge {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 4px;
    min-width: 0;
  }

  .sender-id {
    min-width: 0;
    max-width: 24ch;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: rgb(var(--c-text-muted));
  }

  /* A role is free text and a job id can be 64 characters: neither may push the
     name or the status chip out of its row, so each is cut with an ellipsis. */
  .claim-cap {
    min-width: 0;
    max-width: 160px;
  }

  /* `gp-chip` sets line-height 1, and hiding overflow at that height cuts descenders. */
  .claim-text {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    line-height: 1.4;
  }

  /* The strip's chips do not shrink, so each label is capped by itself. */
  .strip-claim {
    max-width: 18ch;
  }

  .thread-claims {
    display: flex;
    gap: 6px;
    min-width: 0;
  }

  .job-filter {
    max-width: 180px;
  }

  .peer-facts {
    overflow-wrap: anywhere;
  }

  .msg-time {
    margin-left: auto;
    color: rgb(var(--c-text-muted));
  }

  /* Agent notes carry long paths and ids with no spaces: they break anywhere
     rather than widen the pane, and a line stops at a readable measure instead
     of running the full width of a wide window. */
  .message-text {
    margin: 0;
    max-width: 110ch;
    font-size:var(--text-xs);
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    line-height: 1.4;
  }

  /* Reply Composer */
  .reply-composer {
    padding: 10px 18px;
    background: rgb(var(--c-bg) / 0.35);
  }

  .composer-inner {
    display: flex;
    align-items: flex-end;
    gap: 8px;
  }

  .batch-toolbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 8px 16px;
    background: var(--mac-fill-surface-hover, rgb(var(--c-surface-hover)));
    flex-wrap: wrap;
    font-size:var(--text-meta);
  }

  .batch-meta,
  .batch-actions {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }

  /* Lines the select-all box up over the row boxes (list padding + row inset). */
  .threads-cut {
    padding: 4px 12px 8px;
  }

  .threads-pane-tools {
    padding: 4px 12px 0;
    display: flex;
    justify-content: flex-start;
  }

  .thread-row {
    display: flex;
    align-items: flex-start;
    gap: 6px;
  }

  .thread-checkbox {
    margin-top: 12px;
    margin-left: 6px;
    flex-shrink: 0;
  }

  .kickoff-bar {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 8px 18px;
    background: rgb(var(--c-bg) / 0.5);
    flex-wrap: wrap;
    font-size:var(--text-meta);
  }

  .kickoff-label {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    font-weight: 500;
    color: rgb(var(--c-text-muted));
  }
</style>
