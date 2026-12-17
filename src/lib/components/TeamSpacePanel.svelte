<script lang="ts">
  import {
    AlertTriangle,
    Archive,
    Check,
    CheckCircle2,
    Download,
    GitBranch,
    GitMerge,
    History,
    Link2,
    PauseCircle,
    PlayCircle,
    Plus,
    RefreshCw,
    ShieldCheck,
    Trash2,
    Upload,
    UserPlus,
    Users,
  } from "@lucide/svelte";
  import Checkbox from "./Checkbox.svelte";
  import {
    teamAttachRepository,
    teamBacklogBindLocalBranch,
    teamBacklogFetch,
    teamBacklogList,
    teamBacklogMergeRef,
    teamBacklogPush,
    teamBacklogResolveMerge,
    teamBacklogTaskHistory,
    teamBacklogTombstoneTask,
    teamBacklogUnbindLocalBranch,
    teamBacklogUpsertTask,
    teamCreateInvite,
    teamCreateSpace,
    teamDetachRepository,
    teamInviteMember,
    teamJoinSpace,
    teamListMembers,
    teamListSpaceMembers,
    teamListSpaceRoster,
    teamListSpaces,
    teamPauseSpace,
    teamRefresh,
    teamRemoveMember,
    teamResumeSpace,
    teamSetEnabled,
    teamSetMemberRole,
    teamStatus,
  } from "../team/team";
  import type {
    SpaceBacklogFieldResolution,
    SpaceBacklogListResult,
    SpaceBacklogMergeResult,
    SpaceChecklistItem,
    SpacePrLink,
    SpaceTaskHistoryEntry,
    SpaceTaskRecord,
    SpaceTaskRelation,
    TeamSpace,
    TeamSpaceDeviceMember,
    TeamSpaceInvite,
    TeamSpaceInviteBundle,
    TeamSpaceMember,
    TeamSpaceRoster,
    TeamStatus,
  } from "../team/types";

  interface Props {
    repoPath: string;
  }

  let { repoPath }: Props = $props();

  let status = $state<TeamStatus | null>(null);
  let spaces = $state<TeamSpace[]>([]);
  let selectedSpaceId = $state<string>("");
  let innerTab = $state<"backlog" | "roster">("backlog");
  let loading = $state(false);
  let busyMessage = $state<string | null>(null);
  let errorMessage = $state<string | null>(null);
  let infoMessage = $state<string | null>(null);

  // Space creation / join / invite forms
  let newSpaceName = $state("");
  let joinCode = $state("");
  let joinAdminFp = $state("");
  let activeInvite = $state<TeamSpaceInviteBundle | null>(null);
  let pauseReason = $state("");

  // Roster state
  let roster = $state<TeamSpaceRoster | null>(null);
  let members = $state<TeamSpaceMember[]>([]);
  let deviceMembers = $state<TeamSpaceDeviceMember[]>([]);
  let inviteAccount = $state("");
  let inviteRole = $state("developer");
  let lastMemberInvite = $state<TeamSpaceInvite | null>(null);

  // Backlog state
  let backlog = $state<SpaceBacklogListResult | null>(null);
  let includeTombstoned = $state(false);
  let selectedTaskUid = $state<string | null>(null);
  let taskHistory = $state<SpaceTaskHistoryEntry[]>([]);
  let historyLoading = $state(false);
  let mergeRefInput = $state("");
  let pendingMerge = $state<SpaceBacklogMergeResult | null>(null);
  let conflictChoices = $state<Record<string, "ours" | "theirs" | "custom">>({});
  let conflictCustomJson = $state<Record<string, string>>({});

  // Local branch binding form
  let bindTaskUid = $state<string | null>(null);
  let bindBranchName = $state("");

  // Task editor form
  let editorOpen = $state(false);
  let editTaskUid = $state<string | null>(null);
  let editTitle = $state("");
  let editDescription = $state("");
  let editKind = $state("feature");
  let editStatus = $state("backlog");
  let editPriority = $state(2);
  let editAssignee = $state("");
  let editDueDate = $state("");
  let editLabels = $state("");
  let editAcceptanceCriteria = $state("");
  let editRepoHint = $state("");
  let editChecklist = $state<SpaceChecklistItem[]>([]);
  let newChecklistText = $state("");
  let editRelations = $state<SpaceTaskRelation[]>([]);
  let newRelationKind = $state("blocks");
  let newRelationTarget = $state("");
  let editPrLinks = $state<SpacePrLink[]>([]);
  let newPrUrl = $state("");
  let newPrTitle = $state("");

  const ROLES = ["owner", "admin", "approver", "developer", "auditor"] as const;
  const KINDS = [
    { value: "feature", label: "Feature" },
    { value: "bug", label: "Bug" },
    { value: "chore", label: "Chore" },
    { value: "research", label: "Research" },
  ] as const;
  const STATUSES = [
    { value: "backlog", label: "Backlog" },
    { value: "ready", label: "Ready" },
    { value: "in_progress", label: "In progress" },
    { value: "review", label: "In review" },
    { value: "done", label: "Done" },
  ] as const;
  const RELATION_KINDS = [
    { value: "blocks", label: "Blocks" },
    { value: "blocked_by", label: "Blocked by" },
    { value: "parent", label: "Parent" },
    { value: "child", label: "Child" },
    { value: "relates_to", label: "Relates to" },
    { value: "duplicate_of", label: "Duplicate of" },
  ] as const;

  const selectedSpace = $derived(spaces.find((s) => s.space_id === selectedSpaceId) ?? null);
  const selectedSpaceState = $derived(
    status?.spaces.find((s) => s.space_id === selectedSpaceId) ?? null,
  );
  const isPaused = $derived(selectedSpaceState?.state === "paused");
  const isRepoAttached = $derived(
    Boolean(
      repoPath &&
        selectedSpaceId &&
        status?.attachments.some((a) => a.space_id === selectedSpaceId && a.path === repoPath),
    ),
  );
  const selectedSummary = $derived(
    backlog?.tasks.find((t) => t.task.task_uid === selectedTaskUid) ?? null,
  );

  function formatError(err: unknown): string {
    if (err instanceof Error) return err.message;
    if (typeof err === "string") return err;
    try {
      return JSON.stringify(err);
    } catch {
      return "Unexpected error";
    }
  }

  function statusLabel(value: string): string {
    return STATUSES.find((s) => s.value === value)?.label ?? value;
  }

  function relationLabel(value: string): string {
    return RELATION_KINDS.find((r) => r.value === value)?.label ?? value;
  }

  async function refreshAll(useRefreshCmd = false) {
    loading = true;
    errorMessage = null;
    try {
      const nextStatus = useRefreshCmd ? await teamRefresh() : await teamStatus();
      status = nextStatus;
      if (!nextStatus.enabled) {
        spaces = [];
        backlog = null;
        roster = null;
        members = [];
        deviceMembers = [];
        return;
      }
      const nextSpaces = await teamListSpaces();
      spaces = nextSpaces;
      if (nextSpaces.length === 0) {
        selectedSpaceId = "";
        backlog = null;
        roster = null;
        members = [];
        deviceMembers = [];
        return;
      }
      if (!nextSpaces.some((s) => s.space_id === selectedSpaceId)) {
        const attached = nextStatus.attachments.find((a) => a.path === repoPath);
        selectedSpaceId = attached?.space_id ?? nextSpaces[0].space_id;
      }
      await refreshSpaceData();
    } catch (err) {
      errorMessage = formatError(err);
    } finally {
      loading = false;
    }
  }

  async function refreshSpaceData() {
    if (!status?.enabled || !selectedSpaceId) return;
    errorMessage = null;
    try {
      const [nextRoster, nextMembers, nextDeviceMembers] = await Promise.all([
        teamListSpaceRoster(selectedSpaceId),
        teamListMembers(selectedSpaceId),
        teamListSpaceMembers(selectedSpaceId),
      ]);
      roster = nextRoster;
      members = nextMembers;
      deviceMembers = nextDeviceMembers;

      if (repoPath) {
        backlog = await teamBacklogList(repoPath, selectedSpaceId, includeTombstoned);
      } else {
        backlog = null;
      }
    } catch (err) {
      errorMessage = formatError(err);
    }
  }

  $effect(() => {
    void repoPath;
    pendingMerge = null;
    void refreshAll();
  });

  $effect(() => {
    void selectedSpaceId;
    pendingMerge = null;
    lastMemberInvite = null;
  });

  async function handleToggleEnabled(next: boolean) {
    busyMessage = next ? "Enabling Team Space…" : "Disabling Team Space…";
    errorMessage = null;
    infoMessage = null;
    try {
      status = await teamSetEnabled(next);
      infoMessage = next
        ? "Team Space enabled. Single-user workflows remain local until you attach a repository."
        : "Team Space disabled. All local workflows continue offline.";
      await refreshAll();
    } catch (err) {
      errorMessage = formatError(err);
    } finally {
      busyMessage = null;
    }
  }

  async function handleCreateSpace() {
    const name = newSpaceName.trim();
    if (!name) return;
    busyMessage = "Creating Space…";
    errorMessage = null;
    try {
      const created = await teamCreateSpace(name, false);
      newSpaceName = "";
      selectedSpaceId = created.space_id;
      infoMessage = `Created Space "${created.name}".`;
      await refreshAll();
    } catch (err) {
      errorMessage = formatError(err);
    } finally {
      busyMessage = null;
    }
  }

  async function handleJoinSpace() {
    const code = joinCode.trim();
    if (!code) return;
    busyMessage = "Joining Space…";
    errorMessage = null;
    try {
      const res = await teamJoinSpace(code, joinAdminFp.trim() || null);
      joinCode = "";
      joinAdminFp = "";
      selectedSpaceId = res.space.space_id;
      infoMessage = `Joined Space "${res.space.name}".`;
      await refreshAll();
    } catch (err) {
      errorMessage = formatError(err);
    } finally {
      busyMessage = null;
    }
  }

  async function handleCreateInvite() {
    if (!selectedSpaceId) return;
    busyMessage = "Minting invite…";
    errorMessage = null;
    try {
      activeInvite = await teamCreateInvite(selectedSpaceId, 86400);
      infoMessage = "Invite created with trust-anchored fingerprint.";
    } catch (err) {
      errorMessage = formatError(err);
    } finally {
      busyMessage = null;
    }
  }

  async function handleAttachToggle() {
    if (!repoPath || !selectedSpaceId) return;
    busyMessage = isRepoAttached ? "Detaching repository…" : "Attaching repository…";
    errorMessage = null;
    try {
      if (isRepoAttached) {
        await teamDetachRepository(repoPath, null);
        infoMessage = "Repository detached from Space.";
      } else {
        await teamAttachRepository(repoPath, selectedSpaceId, null);
        infoMessage = "Repository attached to Space.";
      }
      await refreshAll(true);
    } catch (err) {
      errorMessage = formatError(err);
    } finally {
      busyMessage = null;
    }
  }

  async function handleKillSwitchToggle() {
    if (!selectedSpaceId) return;
    busyMessage = isPaused ? "Resuming Space…" : "Pausing Space…";
    errorMessage = null;
    try {
      if (isPaused) {
        await teamResumeSpace(selectedSpaceId);
        infoMessage = "Space resumed on this machine.";
      } else {
        await teamPauseSpace(selectedSpaceId, pauseReason.trim() || "Paused by admin");
        infoMessage =
          "Space paused on this machine. Local backlog pushes now fail closed; enforce remote Git permissions separately to block other installations.";
      }
      pauseReason = "";
      await refreshAll(true);
    } catch (err) {
      errorMessage = formatError(err);
    } finally {
      busyMessage = null;
    }
  }

  async function handleSyncFetch() {
    if (!repoPath || !selectedSpaceId) return;
    busyMessage = "Fetching orphan backlog ref…";
    errorMessage = null;
    try {
      const res = await teamBacklogFetch(repoPath, selectedSpaceId, "origin");
      if (res.merge && !res.merge.merged && res.merge.conflicts.length > 0) {
        pendingMerge = res.merge;
        initConflictChoices(res.merge);
        infoMessage = "Fetched remote backlog with field conflicts requiring review.";
      } else {
        pendingMerge = null;
        infoMessage = `Fetch complete (${res.status}).`;
      }
      await refreshSpaceData();
    } catch (err) {
      errorMessage = formatError(err);
    } finally {
      busyMessage = null;
    }
  }

  async function handleSyncPush() {
    if (!repoPath || !selectedSpaceId) return;
    busyMessage = "Pushing orphan backlog ref…";
    errorMessage = null;
    try {
      const res = await teamBacklogPush(repoPath, selectedSpaceId, "origin");
      infoMessage = `Pushed ${res.ref_name} to ${res.remote}.`;
    } catch (err) {
      errorMessage = formatError(err);
    } finally {
      busyMessage = null;
    }
  }

  function initConflictChoices(res: SpaceBacklogMergeResult) {
    const nextChoices: Record<string, "ours" | "theirs" | "custom"> = {};
    const nextCustom: Record<string, string> = {};
    for (const file of res.conflicts) {
      for (const fc of file.field_conflicts) {
        const key = `${file.task_uid}::${fc.field}`;
        nextChoices[key] = "ours";
        nextCustom[key] = fc.ours_json ?? fc.theirs_json ?? "null";
      }
    }
    conflictChoices = nextChoices;
    conflictCustomJson = nextCustom;
  }

  async function handleMergeRef() {
    if (!repoPath || !selectedSpaceId || !mergeRefInput.trim()) return;
    busyMessage = "Merging backlog ref…";
    errorMessage = null;
    try {
      const res = await teamBacklogMergeRef(repoPath, selectedSpaceId, mergeRefInput.trim());
      if (res.merged) {
        pendingMerge = null;
        infoMessage = res.fast_forward
          ? "Fast-forwarded backlog ref."
          : `Merged backlog cleanly (${res.auto_merged_tasks.length} tasks merged).`;
        await refreshSpaceData();
      } else {
        pendingMerge = res;
        initConflictChoices(res);
        infoMessage = `Merge paused: ${res.conflicts.length} task(s) have same-field conflicts.`;
      }
    } catch (err) {
      errorMessage = formatError(err);
    } finally {
      busyMessage = null;
    }
  }

  async function handleResolveConflicts() {
    if (!repoPath || !selectedSpaceId || !pendingMerge) return;
    busyMessage = "Committing resolved merge…";
    errorMessage = null;
    try {
      const resolutions: SpaceBacklogFieldResolution[] = [];
      for (const file of pendingMerge.conflicts) {
        for (const fc of file.field_conflicts) {
          const key = `${file.task_uid}::${fc.field}`;
          const choice = conflictChoices[key] ?? "ours";
          resolutions.push({
            task_uid: file.task_uid,
            field: fc.field,
            choice,
            custom_json: choice === "custom" ? (conflictCustomJson[key] ?? "null") : null,
          });
        }
      }
      const res = await teamBacklogResolveMerge(
        repoPath,
        selectedSpaceId,
        pendingMerge.theirs_oid,
        resolutions,
        pendingMerge.ours_oid,
      );
      if (res.merged) {
        pendingMerge = null;
        infoMessage = "Resolved conflicts and committed merge to orphan ref.";
        await refreshSpaceData();
      } else {
        pendingMerge = res;
        initConflictChoices(res);
        infoMessage =
          "Local backlog changed since preview; review the refreshed conflicts before committing.";
      }
    } catch (err) {
      errorMessage = formatError(err);
    } finally {
      busyMessage = null;
    }
  }

  function openNewTaskEditor() {
    editorOpen = true;
    editTaskUid = null;
    editTitle = "";
    editDescription = "";
    editKind = "feature";
    editStatus = "backlog";
    editPriority = 2;
    editAssignee = "";
    editDueDate = "";
    editLabels = "";
    editAcceptanceCriteria = "";
    editRepoHint = "";
    editChecklist = [];
    editRelations = [];
    editPrLinks = [];
  }

  function openEditTaskEditor(rec: SpaceTaskRecord) {
    editorOpen = true;
    editTaskUid = rec.task_uid;
    editTitle = rec.title;
    editDescription = rec.description;
    editKind = rec.kind;
    editStatus = rec.status;
    editPriority = rec.priority;
    editAssignee = rec.assignee ?? "";
    editDueDate = rec.due_date ?? "";
    editLabels = rec.labels.join(", ");
    editAcceptanceCriteria = rec.acceptance_criteria.join("\n");
    editRepoHint = rec.repo_hint ?? "";
    editChecklist = rec.checklist.map((c) => ({ ...c }));
    editRelations = rec.relations.map((r) => ({ ...r }));
    editPrLinks = rec.pr_links.map((p) => ({ ...p }));
  }

  function addChecklistItem() {
    const text = newChecklistText.trim();
    if (!text) return;
    editChecklist = [
      ...editChecklist,
      { id: `chk-${Date.now().toString(36)}-${editChecklist.length + 1}`, text, done: false },
    ];
    newChecklistText = "";
  }

  function addRelation() {
    const target = newRelationTarget.trim();
    if (!target) return;
    editRelations = [...editRelations, { kind: newRelationKind, target_task_uid: target }];
    newRelationTarget = "";
  }

  function addPrLink() {
    const url = newPrUrl.trim();
    if (!url) return;
    editPrLinks = [
      ...editPrLinks,
      { url, title: newPrTitle.trim() || undefined, state: "open" },
    ];
    newPrUrl = "";
    newPrTitle = "";
  }

  async function handleSaveTask() {
    if (!repoPath || !selectedSpaceId || !editTitle.trim()) return;
    busyMessage = editTaskUid ? "Updating Space task…" : "Creating Space task…";
    errorMessage = null;
    try {
      const saved = await teamBacklogUpsertTask(repoPath, selectedSpaceId, {
        task_uid: editTaskUid,
        title: editTitle.trim(),
        description: editDescription,
        kind: editKind,
        status: editStatus,
        priority: Number(editPriority),
        assignee: editAssignee.trim() || null,
        labels: editLabels
          .split(",")
          .map((s) => s.trim())
          .filter(Boolean),
        due_date: editDueDate.trim() || null,
        acceptance_criteria: editAcceptanceCriteria
          .split("\n")
          .map((s) => s.trim())
          .filter(Boolean),
        checklist: editChecklist,
        relations: editRelations,
        pr_links: editPrLinks,
        repo_hint: editRepoHint.trim() || null,
      });
      editorOpen = false;
      selectedTaskUid = saved.task_uid;
      infoMessage = `Committed task ${saved.task_uid} to orphan backlog ref.`;
      await refreshSpaceData();
      await loadTaskHistory(saved.task_uid);
    } catch (err) {
      errorMessage = formatError(err);
    } finally {
      busyMessage = null;
    }
  }

  async function handleTombstoneTask(taskUid: string, state: "archived" | "deleted") {
    if (!repoPath || !selectedSpaceId) return;
    busyMessage = state === "archived" ? "Archiving task…" : "Deleting task…";
    errorMessage = null;
    try {
      await teamBacklogTombstoneTask(repoPath, selectedSpaceId, taskUid, state, null);
      infoMessage =
        state === "archived"
          ? `Recorded archive tombstone for ${taskUid}.`
          : `Recorded delete tombstone for ${taskUid}.`;
      await refreshSpaceData();
    } catch (err) {
      errorMessage = formatError(err);
    } finally {
      busyMessage = null;
    }
  }

  async function loadTaskHistory(taskUid: string) {
    if (!repoPath || !selectedSpaceId) return;
    selectedTaskUid = taskUid;
    historyLoading = true;
    try {
      taskHistory = await teamBacklogTaskHistory(repoPath, selectedSpaceId, taskUid, 25);
    } catch (err) {
      errorMessage = formatError(err);
      taskHistory = [];
    } finally {
      historyLoading = false;
    }
  }

  async function handleBindBranch(taskUid: string) {
    if (!repoPath || !selectedSpaceId || !bindBranchName.trim()) return;
    busyMessage = "Binding local branch…";
    errorMessage = null;
    try {
      await teamBacklogBindLocalBranch(selectedSpaceId, taskUid, repoPath, bindBranchName.trim());
      bindTaskUid = null;
      bindBranchName = "";
      infoMessage = "Bound Space task to local branch (stored only in local cache).";
      await refreshSpaceData();
    } catch (err) {
      errorMessage = formatError(err);
    } finally {
      busyMessage = null;
    }
  }

  async function handleUnbindBranch(taskUid: string) {
    if (!selectedSpaceId) return;
    busyMessage = "Unbinding local branch…";
    errorMessage = null;
    try {
      await teamBacklogUnbindLocalBranch(selectedSpaceId, taskUid);
      infoMessage = "Unbound local branch from Space task.";
      await refreshSpaceData();
    } catch (err) {
      errorMessage = formatError(err);
    } finally {
      busyMessage = null;
    }
  }

  async function handleInviteMember() {
    if (!selectedSpaceId || !inviteAccount.trim()) return;
    busyMessage = "Inviting member…";
    errorMessage = null;
    try {
      const invited = await teamInviteMember(selectedSpaceId, inviteAccount.trim(), inviteRole);
      lastMemberInvite = invited;
      inviteAccount = "";
      infoMessage = `Member added to signed Space roster with a targeted ${invited.role} invite.`;
      await refreshSpaceData();
    } catch (err) {
      errorMessage = formatError(err);
    } finally {
      busyMessage = null;
    }
  }

  async function handleRoleChange(account: string, role: string) {
    if (!selectedSpaceId) return;
    busyMessage = "Updating role…";
    errorMessage = null;
    try {
      await teamSetMemberRole(selectedSpaceId, account, role);
      infoMessage = `Updated role for ${account} to ${role}.`;
      await refreshSpaceData();
    } catch (err) {
      errorMessage = formatError(err);
    } finally {
      busyMessage = null;
    }
  }

  async function handleRemoveMember(account: string) {
    if (!selectedSpaceId) return;
    busyMessage = "Removing member…";
    errorMessage = null;
    try {
      await teamRemoveMember(selectedSpaceId, account);
      infoMessage = `Removed ${account} from Space roster.`;
      await refreshSpaceData();
    } catch (err) {
      errorMessage = formatError(err);
    } finally {
      busyMessage = null;
    }
  }
</script>

<div class="team-space-panel flex-1 min-h-0 overflow-y-auto p-4 flex flex-col gap-4" data-testid="team-space-panel">
  <div class="gp-card p-3 flex flex-wrap items-center justify-between gap-3">
    <div class="flex items-center gap-2.5">
      <Users size={16} />
      <div>
        <div class="text-sm font-medium">Team Space</div>
        <div class="text-xs opacity-75">
          Opt-in shared backlog persisted on Git orphan refs, isolated from your local board.
        </div>
      </div>
    </div>
    <div class="flex items-center gap-2">
      {#if status?.enabled}
        <span class="gp-chip" data-size="inline" data-tone="ok">Enabled</span>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          onclick={() => handleToggleEnabled(false)}
          disabled={Boolean(busyMessage)}
          data-testid="team-space-disable-btn"
        >
          Disable Team Space
        </button>
      {:else}
        <span class="gp-chip" data-size="inline" data-tone="neutral">Off by default</span>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-tone="primary"
          onclick={() => handleToggleEnabled(true)}
          disabled={Boolean(busyMessage)}
          data-testid="team-space-enable-btn"
        >
          Enable Team Space
        </button>
      {/if}
    </div>
  </div>

  {#if errorMessage}
    <div class="gp-notice" data-tone="error" data-testid="team-space-error">
      <AlertTriangle size={14} />
      <span>{errorMessage}</span>
    </div>
  {/if}

  {#if infoMessage}
    <div class="gp-notice" data-tone="ok" data-testid="team-space-info">
      <CheckCircle2 size={14} />
      <span>{infoMessage}</span>
    </div>
  {/if}

  {#if !status?.enabled}
    <div class="gp-card p-6 flex flex-col gap-2" data-testid="team-space-disabled-state">
      <div class="text-sm font-medium">Single-user mode active</div>
      <p class="text-xs opacity-75 leading-relaxed">
        Team Space is opt-in and disabled by default. Your local Git operations, branches, and
        single-user task board continue to run completely offline without Space refs or relay
        access. Enable Team Space above whenever you want to collaborate on a Git-native Space
        backlog.
      </p>
    </div>
  {:else}
    <!-- Space Selector & Lifecycle Controls -->
    <div class="gp-card p-3 flex flex-col gap-3">
      <div class="flex flex-wrap items-center gap-2">
        <select
          class="gp-select text-xs"
          bind:value={selectedSpaceId}
          onchange={() => void refreshSpaceData()}
          aria-label="Select Team Space"
          data-testid="team-space-selector"
        >
          {#if spaces.length === 0}
            <option value="">No Spaces yet</option>
          {:else}
            {#each spaces as sp (sp.space_id)}
              <option value={sp.space_id}>{sp.name} ({sp.role})</option>
            {/each}
          {/if}
        </select>

        {#if selectedSpace}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            onclick={handleAttachToggle}
            disabled={!repoPath || Boolean(busyMessage)}
            data-testid="team-space-attach-btn"
          >
            {isRepoAttached ? "Detach repository" : "Attach repository"}
          </button>

          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            onclick={handleCreateInvite}
            disabled={Boolean(busyMessage)}
            data-testid="team-space-invite-btn"
          >
            Mint invite
          </button>

          <button
            type="button"
            class="gp-btn inline-flex items-center gap-1"
            data-size="sm"
            onclick={handleKillSwitchToggle}
            disabled={Boolean(busyMessage)}
            data-testid="team-space-killswitch-btn"
          >
            {#if isPaused}
              <PlayCircle size={13} />
              <span>Resume Space</span>
            {:else}
              <PauseCircle size={13} />
              <span>Pause Space</span>
            {/if}
          </button>

          <span class="gp-chip" data-size="inline" data-tone={isPaused ? "error" : "ok"}>
            {isPaused ? "Paused" : "Running"}
          </span>
        {/if}

        <button
          type="button"
          class="gp-btn ml-auto inline-flex items-center gap-1"
          data-size="sm"
          onclick={() => void refreshAll(true)}
          disabled={loading || Boolean(busyMessage)}
        >
          <RefreshCw size={12} />
          <span>Refresh</span>
        </button>
      </div>

      <div class="grid grid-cols-1 md:grid-cols-2 gap-2">
        <div class="flex items-center gap-1.5">
          <input
            type="text"
            class="gp-field text-xs flex-1"
            placeholder="New Space name"
            bind:value={newSpaceName}
            data-testid="team-space-create-input"
          />
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            onclick={handleCreateSpace}
            disabled={!newSpaceName.trim() || Boolean(busyMessage)}
            data-testid="team-space-create-btn"
          >
            Create Space
          </button>
        </div>

        <div class="flex items-center gap-1.5">
          <input
            type="text"
            class="gp-field text-xs flex-1"
            placeholder="Invite code"
            bind:value={joinCode}
            data-testid="team-space-join-code"
          />
          <input
            type="text"
            class="gp-field text-xs flex-1"
            placeholder="Admin fingerprint (optional)"
            bind:value={joinAdminFp}
            data-testid="team-space-join-fp"
          />
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            onclick={handleJoinSpace}
            disabled={!joinCode.trim() || Boolean(busyMessage)}
            data-testid="team-space-join-btn"
          >
            Join
          </button>
        </div>
      </div>

      {#if activeInvite}
        <div class="team-subcard p-2 text-xs flex flex-col gap-1" data-testid="team-space-invite-bundle">
          <div><strong>Invite code:</strong> <code>{activeInvite.code}</code></div>
          {#if activeInvite.admin_fingerprint}
            <div><strong>Admin fingerprint:</strong> <code>{activeInvite.admin_fingerprint}</code></div>
          {/if}
          {#if activeInvite.invite_uri}
            <div class="break-all"><strong>Invite link:</strong> <code>{activeInvite.invite_uri}</code></div>
          {/if}
        </div>
      {/if}
    </div>

    {#if selectedSpace}
      <!-- Inner Tabs: Backlog | Roster -->
      <div class="flex items-center justify-between gap-2">
        <div class="gp-segmented" role="group" aria-label="Space sections">
          <button
            type="button"
            class="gp-seg-btn"
            data-active={innerTab === "backlog"}
            aria-pressed={innerTab === "backlog"}
            onclick={() => (innerTab = "backlog")}
            data-testid="team-tab-backlog"
          >
            Backlog
          </button>
          <button
            type="button"
            class="gp-seg-btn"
            data-active={innerTab === "roster"}
            aria-pressed={innerTab === "roster"}
            onclick={() => (innerTab = "roster")}
            data-testid="team-tab-roster"
          >
            Roster ({members.length})
          </button>
        </div>

        {#if innerTab === "backlog"}
          <div class="flex flex-wrap items-center gap-1.5">
            <Checkbox
              label="Show archived & deleted"
              checked={includeTombstoned}
              onchange={(next) => {
                includeTombstoned = next;
                void refreshSpaceData();
              }}
            />
            <button
              type="button"
              class="gp-btn inline-flex items-center gap-1"
              data-size="sm"
              onclick={handleSyncFetch}
              disabled={!repoPath || Boolean(busyMessage)}
              data-testid="team-backlog-fetch-btn"
            >
              <Download size={12} />
              <span>Fetch</span>
            </button>
            <button
              type="button"
              class="gp-btn inline-flex items-center gap-1"
              data-size="sm"
              onclick={handleSyncPush}
              disabled={!repoPath || Boolean(busyMessage)}
              data-testid="team-backlog-push-btn"
            >
              <Upload size={12} />
              <span>Push</span>
            </button>
            <button
              type="button"
              class="gp-btn inline-flex items-center gap-1"
              data-size="sm"
              data-tone="primary"
              onclick={openNewTaskEditor}
              disabled={!repoPath || Boolean(busyMessage)}
              data-testid="team-backlog-new-task-btn"
            >
              <Plus size={12} />
              <span>New task</span>
            </button>
          </div>
        {/if}
      </div>

      {#if innerTab === "backlog"}
        {#if !repoPath}
          <div class="gp-card p-4 text-xs opacity-75">
            Open or select a Git repository to view and sync this Space's orphan backlog ref.
          </div>
        {:else}
          <!-- Backlog Metadata & Merge Bar -->
          <div class="gp-card p-3 flex flex-wrap items-center justify-between gap-2 text-xs">
            <div class="flex flex-wrap items-center gap-2">
              <span class="font-medium">Ref:</span>
              <code>{backlog?.ref_name ?? `refs/waylode/space/${selectedSpaceId}/backlog`}</code>
              {#if backlog?.head_oid}
                <span class="gp-chip" data-size="inline" data-tone="neutral">
                  {backlog.head_oid.slice(0, 8)}
                </span>
              {:else}
                <span class="gp-chip" data-size="inline" data-tone="neutral">Uninitialized</span>
              {/if}
              {#if backlog?.roster_verified}
                <span class="gp-chip inline-flex items-center gap-1" data-size="inline" data-tone="ok">
                  <ShieldCheck size={11} />
                  <span>Signed roster v{backlog.roster_version}</span>
                </span>
              {:else if backlog?.head_oid}
                <span class="gp-chip" data-size="inline" data-tone="error">Roster unverified</span>
              {/if}
            </div>

            <div class="flex items-center gap-1.5">
              <input
                type="text"
                class="gp-field text-xs"
                placeholder="Merge commit or ref…"
                bind:value={mergeRefInput}
                data-testid="team-backlog-merge-input"
              />
              <button
                type="button"
                class="gp-btn inline-flex items-center gap-1"
                data-size="sm"
                onclick={handleMergeRef}
                disabled={!mergeRefInput.trim() || Boolean(busyMessage)}
                data-testid="team-backlog-merge-btn"
              >
                <GitMerge size={12} />
                <span>Merge</span>
              </button>
            </div>
          </div>

          <!-- Conflict Resolution Panel -->
          {#if pendingMerge && pendingMerge.conflicts.length > 0}
            <div class="gp-card p-3 flex flex-col gap-3" data-testid="team-backlog-conflicts">
              <div class="flex items-center justify-between">
                <div class="text-xs font-medium flex items-center gap-1.5">
                  <AlertTriangle size={14} />
                  <span>Field-level merge conflicts require review</span>
                </div>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-tone="primary"
                  onclick={handleResolveConflicts}
                  disabled={Boolean(busyMessage)}
                  data-testid="team-backlog-resolve-btn"
                >
                  Commit resolved merge
                </button>
              </div>
              {#each pendingMerge.conflicts as file (file.task_uid)}
                <div class="team-subcard p-2.5 flex flex-col gap-2">
                  <div class="text-xs font-medium">{file.task_uid} ({file.path})</div>
                  {#each file.field_conflicts as fc (fc.field)}
                    {@const key = `${file.task_uid}::${fc.field}`}
                    <div class="flex flex-col gap-1 text-xs">
                      <div class="font-medium">Field: {fc.field}</div>
                      <div class="grid grid-cols-1 md:grid-cols-3 gap-2 opacity-85">
                        <div><strong>Base:</strong> <code>{fc.base_json ?? "none"}</code></div>
                        <div><strong>Ours:</strong> <code>{fc.ours_json ?? "none"}</code></div>
                        <div><strong>Theirs:</strong> <code>{fc.theirs_json ?? "none"}</code></div>
                      </div>
                      <div class="flex flex-wrap items-center gap-2 mt-1">
                        <label class="inline-flex items-center gap-1">
                          <input
                            type="radio"
                            name={key}
                            value="ours"
                            checked={conflictChoices[key] === "ours"}
                            onchange={() => (conflictChoices[key] = "ours")}
                          />
                          <span>Keep ours</span>
                        </label>
                        <label class="inline-flex items-center gap-1">
                          <input
                            type="radio"
                            name={key}
                            value="theirs"
                            checked={conflictChoices[key] === "theirs"}
                            onchange={() => (conflictChoices[key] = "theirs")}
                          />
                          <span>Take theirs</span>
                        </label>
                        <label class="inline-flex items-center gap-1">
                          <input
                            type="radio"
                            name={key}
                            value="custom"
                            checked={conflictChoices[key] === "custom"}
                            onchange={() => (conflictChoices[key] = "custom")}
                          />
                          <span>Custom JSON</span>
                        </label>
                        {#if conflictChoices[key] === "custom"}
                          <input
                            type="text"
                            class="gp-field text-xs flex-1"
                            bind:value={conflictCustomJson[key]}
                          />
                        {/if}
                      </div>
                    </div>
                  {/each}
                </div>
              {/each}
            </div>
          {/if}

          <!-- Task Editor -->
          {#if editorOpen}
            <div class="gp-card p-3 flex flex-col gap-2.5" data-testid="team-backlog-editor">
              <div class="text-xs font-medium">
                {editTaskUid ? `Edit Space task ${editTaskUid}` : "Create Space task"}
              </div>
              <div class="grid grid-cols-1 md:grid-cols-2 gap-2">
                <input
                  type="text"
                  class="gp-field text-xs"
                  placeholder="Task title"
                  bind:value={editTitle}
                  data-testid="team-task-title-input"
                />
                <input
                  type="text"
                  class="gp-field text-xs"
                  placeholder="Repository slug (e.g. owner/repository)"
                  bind:value={editRepoHint}
                />
              </div>
              <textarea
                class="gp-field-multi text-xs"
                rows="3"
                placeholder="Description (secrets and local filesystem paths are redacted or rejected)"
                bind:value={editDescription}
                data-testid="team-task-desc-input"
              ></textarea>
              <div class="grid grid-cols-2 md:grid-cols-5 gap-2">
                <select class="gp-select text-xs" bind:value={editKind} aria-label="Kind">
                  {#each KINDS as k (k.value)}
                    <option value={k.value}>{k.label}</option>
                  {/each}
                </select>
                <select class="gp-select text-xs" bind:value={editStatus} aria-label="Status">
                  {#each STATUSES as st (st.value)}
                    <option value={st.value}>{st.label}</option>
                  {/each}
                </select>
                <select class="gp-select text-xs" bind:value={editPriority} aria-label="Priority">
                  <option value={0}>P0 Critical</option>
                  <option value={1}>P1 High</option>
                  <option value={2}>P2 Medium</option>
                  <option value={3}>P3 Low</option>
                  <option value={4}>P4 Backlog</option>
                </select>
                <select
                  class="gp-select text-xs"
                  bind:value={editAssignee}
                  aria-label="Verified assignee"
                  data-testid="team-task-assignee-select"
                >
                  <option value="">Unassigned</option>
                  {#each members as m (m.account)}
                    <option value={m.account}>{m.login} ({m.role})</option>
                  {/each}
                </select>
                <input
                  type="date"
                  class="gp-field text-xs"
                  bind:value={editDueDate}
                  aria-label="Due date"
                />
              </div>

              <div class="grid grid-cols-1 md:grid-cols-2 gap-2">
                <input
                  type="text"
                  class="gp-field text-xs"
                  placeholder="Labels (comma-separated)"
                  bind:value={editLabels}
                />
                <textarea
                  class="gp-field-multi text-xs"
                  rows="2"
                  placeholder="Acceptance criteria (one per line)"
                  bind:value={editAcceptanceCriteria}
                ></textarea>
              </div>

              <!-- Checklist builder -->
              <div class="team-subcard p-2 flex flex-col gap-1.5">
                <div class="text-xs font-medium">Checklist</div>
                {#each editChecklist as item, idx (item.id)}
                  <div class="flex items-center justify-between gap-2 text-xs">
                    <Checkbox
                      label={item.text}
                      checked={item.done}
                      onchange={(next) => {
                        editChecklist = editChecklist.map((c, i) =>
                          i === idx ? { ...c, done: next } : c,
                        );
                      }}
                    />
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      onclick={() => (editChecklist = editChecklist.filter((_, i) => i !== idx))}
                    >
                      Remove
                    </button>
                  </div>
                {/each}
                <div class="flex items-center gap-1.5">
                  <input
                    type="text"
                    class="gp-field text-xs flex-1"
                    placeholder="Add checklist item"
                    bind:value={newChecklistText}
                  />
                  <button type="button" class="gp-btn" data-size="sm" onclick={addChecklistItem}>
                    Add
                  </button>
                </div>
              </div>

              <!-- Relations & PR links -->
              <div class="grid grid-cols-1 md:grid-cols-2 gap-2">
                <div class="team-subcard p-2 flex flex-col gap-1.5">
                  <div class="text-xs font-medium">Relations</div>
                  {#each editRelations as rel, idx (`${rel.kind}-${rel.target_task_uid}-${idx}`)}
                    <div class="flex items-center justify-between text-xs">
                      <span>{relationLabel(rel.kind)} {rel.target_task_uid}</span>
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        onclick={() => (editRelations = editRelations.filter((_, i) => i !== idx))}
                      >
                        Remove
                      </button>
                    </div>
                  {/each}
                  <div class="flex items-center gap-1">
                    <select class="gp-select text-xs" bind:value={newRelationKind} aria-label="Relation kind">
                      {#each RELATION_KINDS as rk (rk.value)}
                        <option value={rk.value}>{rk.label}</option>
                      {/each}
                    </select>
                    <input
                      type="text"
                      class="gp-field text-xs flex-1"
                      placeholder="Target task ID"
                      bind:value={newRelationTarget}
                    />
                    <button type="button" class="gp-btn" data-size="sm" onclick={addRelation}>
                      Add
                    </button>
                  </div>
                </div>

                <div class="team-subcard p-2 flex flex-col gap-1.5">
                  <div class="text-xs font-medium">Pull request links</div>
                  {#each editPrLinks as pr, idx (`${pr.url}-${idx}`)}
                    <div class="flex items-center justify-between text-xs gap-2">
                      <span class="truncate">{pr.title ?? pr.url}</span>
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        onclick={() => (editPrLinks = editPrLinks.filter((_, i) => i !== idx))}
                      >
                        Remove
                      </button>
                    </div>
                  {/each}
                  <div class="flex items-center gap-1">
                    <input
                      type="url"
                      class="gp-field text-xs flex-1"
                      placeholder="https://github.com/org/repository/pull/1"
                      bind:value={newPrUrl}
                    />
                    <input
                      type="text"
                      class="gp-field text-xs w-28"
                      placeholder="Title"
                      bind:value={newPrTitle}
                    />
                    <button type="button" class="gp-btn" data-size="sm" onclick={addPrLink}>
                      Add
                    </button>
                  </div>
                </div>
              </div>

              <div class="flex items-center justify-end gap-2">
                <button type="button" class="gp-btn" data-size="sm" onclick={() => (editorOpen = false)}>
                  Cancel
                </button>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-tone="primary"
                  onclick={handleSaveTask}
                  disabled={!editTitle.trim() || Boolean(busyMessage)}
                  data-testid="team-task-save-btn"
                >
                  Save to orphan ref
                </button>
              </div>
            </div>
          {/if}

          <!-- Task List & History Split -->
          <div class="grid grid-cols-1 lg:grid-cols-3 gap-3">
            <div class="lg:col-span-2 flex flex-col gap-2" data-testid="team-backlog-list">
              {#if !backlog || backlog.tasks.length === 0}
                <div class="gp-card p-4 text-xs opacity-75">
                  No Space backlog tasks yet. Create a task or fetch from remote.
                </div>
              {:else}
                {#each backlog.tasks as item (item.task.task_uid)}
                  {@const task = item.task}
                  <div class="gp-card p-3 flex flex-col gap-2" data-testid={`team-task-${task.task_uid}`}>
                    <div class="flex flex-wrap items-start justify-between gap-2">
                      <div class="flex flex-col gap-1">
                        <div class="flex flex-wrap items-center gap-1.5">
                          <span class="text-sm font-medium">{task.title}</span>
                          <span class="gp-chip" data-size="inline" data-tone="neutral">
                            {statusLabel(task.status)}
                          </span>
                          <span class="gp-chip" data-size="inline" data-tone="neutral">
                            P{task.priority}
                          </span>
                          {#if task.tombstone}
                            <span class="gp-chip" data-size="inline" data-tone="error">
                              {task.tombstone.state === "archived" ? "Archived" : "Deleted"}
                            </span>
                          {/if}
                        </div>
                        {#if task.description}
                          <p class="text-xs opacity-80">{task.description}</p>
                        {/if}
                      </div>

                      <div class="flex flex-wrap items-center gap-1">
                        <button
                          type="button"
                          class="gp-btn"
                          data-size="sm"
                          onclick={() => openEditTaskEditor(task)}
                        >
                          Edit
                        </button>
                        <button
                          type="button"
                          class="gp-btn inline-flex items-center gap-1"
                          data-size="sm"
                          onclick={() => void loadTaskHistory(task.task_uid)}
                        >
                          <History size={12} />
                          <span>History</span>
                        </button>
                        {#if !task.tombstone}
                          <button
                            type="button"
                            class="gp-btn inline-flex items-center gap-1"
                            data-size="sm"
                            onclick={() => void handleTombstoneTask(task.task_uid, "archived")}
                          >
                            <Archive size={12} />
                            <span>Archive</span>
                          </button>
                          <button
                            type="button"
                            class="gp-btn inline-flex items-center gap-1"
                            data-size="sm"
                            onclick={() => void handleTombstoneTask(task.task_uid, "deleted")}
                          >
                            <Trash2 size={12} />
                            <span>Delete</span>
                          </button>
                        {/if}
                      </div>
                    </div>

                    <div class="flex flex-wrap items-center gap-2 text-xs opacity-80">
                      {#if task.assignee}
                        <span
                          class="gp-chip"
                          data-size="inline"
                          data-tone={item.assignee_verified ? "ok" : "error"}
                        >
                          {item.assignee_verified
                            ? `Assignee: ${task.assignee}`
                            : `Unverified assignee: ${task.assignee}`}
                        </span>
                      {/if}
                      {#if task.due_date}
                        <span>Due {task.due_date}</span>
                      {/if}
                      {#if task.checklist.length > 0}
                        <span>
                          Checklist {task.checklist.filter((c) => c.done).length}/{task.checklist.length}
                        </span>
                      {/if}
                      {#if task.relations.length > 0}
                        <span>{task.relations.length} relation(s)</span>
                      {/if}
                      {#if task.pr_links.length > 0}
                        <span class="inline-flex items-center gap-1">
                          <Link2 size={11} />
                          <span>{task.pr_links.length} PR link(s)</span>
                        </span>
                      {/if}
                      {#each task.labels as lbl (lbl)}
                        <span class="gp-chip" data-size="inline" data-tone="neutral">{lbl}</span>
                      {/each}
                    </div>

                    <!-- Explicit local branch binding (unbound by default) -->
                    <div class="flex flex-wrap items-center gap-2 text-xs pt-1">
                      <GitBranch size={12} />
                      {#if item.local_binding}
                        <span>Local branch: <code>{item.local_binding.branch_name}</code></span>
                        <button
                          type="button"
                          class="gp-btn"
                          data-size="sm"
                          onclick={() => void handleUnbindBranch(task.task_uid)}
                        >
                          Unbind
                        </button>
                      {:else if bindTaskUid === task.task_uid}
                        <input
                          type="text"
                          class="gp-field text-xs"
                          placeholder="Local branch name"
                          bind:value={bindBranchName}
                        />
                        <button
                          type="button"
                          class="gp-btn"
                          data-size="sm"
                          onclick={() => void handleBindBranch(task.task_uid)}
                        >
                          Confirm bind
                        </button>
                        <button
                          type="button"
                          class="gp-btn"
                          data-size="sm"
                          onclick={() => (bindTaskUid = null)}
                        >
                          Cancel
                        </button>
                      {:else}
                        <span class="opacity-70">Unbound from local branches</span>
                        <button
                          type="button"
                          class="gp-btn"
                          data-size="sm"
                          onclick={() => {
                            bindTaskUid = task.task_uid;
                            bindBranchName = `feat/${task.task_uid}`;
                          }}
                        >
                          Start local work
                        </button>
                      {/if}
                    </div>
                  </div>
                {/each}
              {/if}
            </div>

            <!-- Auditable Git History Panel -->
            <div class="gp-card p-3 flex flex-col gap-2" data-testid="team-backlog-history">
              <div class="text-xs font-medium flex items-center gap-1.5">
                <History size={13} />
                <span>Task Git history</span>
              </div>
              {#if !selectedSummary}
                <div class="text-xs opacity-70">
                  Select "History" on a task to inspect its auditable commits on the orphan ref.
                </div>
              {:else if historyLoading}
                <div class="text-xs opacity-70">Loading commit history…</div>
              {:else if taskHistory.length === 0}
                <div class="text-xs opacity-70">No commits recorded yet.</div>
              {:else}
                {#each taskHistory as entry (entry.commit_oid)}
                  <div class="team-subcard p-2 flex flex-col gap-1 text-xs">
                    <div class="flex items-center justify-between gap-1">
                      <span class="font-medium truncate">{entry.subject}</span>
                      <code class="opacity-70">{entry.commit_oid.slice(0, 7)}</code>
                    </div>
                    <div class="opacity-75">
                      {entry.author_name}
                      {#if entry.roster_account}
                        ({entry.roster_account})
                      {/if}
                    </div>
                    {#if entry.diffs.length > 0}
                      <div class="flex flex-col gap-0.5 mt-1">
                        {#each entry.diffs as diff (diff.field)}
                          <div class="opacity-85">
                            <strong>{diff.field}:</strong>
                            <span>{diff.before ?? "none"}</span> → <span>{diff.after ?? "none"}</span>
                          </div>
                        {/each}
                      </div>
                    {/if}
                  </div>
                {/each}
              {/if}
            </div>
          </div>
        {/if}
      {:else}
        <!-- Roster Tab -->
        <div class="gp-card p-3 flex flex-col gap-3" data-testid="team-roster-panel">
          <div class="flex flex-wrap items-center justify-between gap-2 text-xs">
            <div class="flex items-center gap-2">
              <ShieldCheck size={14} />
              <span class="font-medium">Signed Space Roster Manifest</span>
              {#if roster}
                <span class="gp-chip" data-size="inline" data-tone={roster.manifest_verified ? "ok" : "error"}>
                  {roster.manifest_verified ? `Verified v${roster.manifest_version}` : "Unverified"}
                </span>
                {#if roster.signer_account}
                  <span class="opacity-75">Signed by {roster.signer_account}</span>
                {/if}
              {/if}
            </div>
            <span class="opacity-75">{deviceMembers.length} active roster account(s)</span>
          </div>

          <div class="flex flex-wrap items-center gap-1.5">
            <input
              type="text"
              class="gp-field text-xs flex-1"
              placeholder="Member account or handle"
              bind:value={inviteAccount}
              data-testid="team-roster-invite-account"
            />
            <select class="gp-select text-xs" bind:value={inviteRole} aria-label="Member role">
              {#each ROLES as r (r)}
                <option value={r}>{r}</option>
              {/each}
            </select>
            <button
              type="button"
              class="gp-btn inline-flex items-center gap-1"
              data-size="sm"
              onclick={handleInviteMember}
              disabled={!inviteAccount.trim() || Boolean(busyMessage)}
              data-testid="team-roster-invite-btn"
            >
              <UserPlus size={12} />
              <span>Add member</span>
            </button>
          </div>

          {#if lastMemberInvite && lastMemberInvite.space_id === selectedSpaceId}
            <div
              class="team-subcard p-2.5 flex flex-col gap-1 text-xs"
              data-testid="team-roster-targeted-invite"
            >
              <div class="flex flex-wrap items-center justify-between gap-2">
                <span class="font-medium">
                  Targeted invite for {lastMemberInvite.account ?? "member"} ({lastMemberInvite.role})
                </span>
                <span class="opacity-70">Space: <code>{lastMemberInvite.space_id}</code></span>
              </div>
              {#if lastMemberInvite.code}
                <div class="break-all">
                  <span class="opacity-75">Invite token: </span>
                  <code>{lastMemberInvite.code}</code>
                </div>
              {/if}
              {#if lastMemberInvite.expires_at}
                <div class="opacity-70">Expires: {lastMemberInvite.expires_at}</div>
              {/if}
            </div>
          {/if}

          <div class="flex flex-col gap-1.5">
            {#each members as member (member.account)}
              <div class="team-subcard p-2 flex flex-wrap items-center justify-between gap-2 text-xs">
                <div class="flex items-center gap-2">
                  <Check size={12} />
                  <span class="font-medium">{member.login}</span>
                  <span class="opacity-70">{member.account}</span>
                  <span class="gp-chip" data-size="inline" data-tone="neutral">
                    {member.device_count} device(s)
                  </span>
                </div>
                <div class="flex items-center gap-1.5">
                  <select
                    class="gp-select text-xs"
                    value={member.role}
                    onchange={(e) =>
                      void handleRoleChange(member.account, (e.currentTarget as HTMLSelectElement).value)}
                    aria-label={`Role for ${member.login}`}
                  >
                    {#each ROLES as r (r)}
                      <option value={r}>{r}</option>
                    {/each}
                  </select>
                  {#if member.role !== "owner"}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      onclick={() => void handleRemoveMember(member.account)}
                    >
                      Remove
                    </button>
                  {/if}
                </div>
              </div>
            {/each}
          </div>
        </div>
      {/if}
    {/if}
  {/if}
</div>

<style>
  .team-subcard {
    background: var(--c-surface-raised, var(--c-surface));
    border-radius: var(--gp-r-sm);
  }
</style>
