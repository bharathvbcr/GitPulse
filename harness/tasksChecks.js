import "../src/app.css";
import { mount, tick } from "svelte";
import { emit } from "@tauri-apps/api/event";
import { get } from "svelte/store";
import { promptState } from "../src/lib/stores/modalStore";
import { mockIPC } from "@tauri-apps/api/mocks";
import { applyPlatformClass } from "../src/lib/platform";
import { shortcutTextLabel } from "../src/lib/ui/platformCopy";
import { hostPlatform } from "../src/lib/stores/platformStore";
import { reportProgress } from "./progress";
import TasksHost from "./TasksHost.svelte";
import { requestTaskOpen, taskOpenRequest } from "../src/lib/workbench/taskOpen";
import { themeStore } from "../src/lib/stores/themeStore";
import { harnessStore } from "../src/lib/stores/harnessStore";
import { repoStore } from "../src/lib/stores/repoStore";
import { interfaceStore } from "../src/lib/stores/interfaceStore";
import { describeForeground, holdForeground } from "./foreground";
import { LIVE_RETRY_MAX_MS } from "../src/lib/workbench/liveLoader";

const params = new URLSearchParams(location.search);
const results = [],
  crashes = [],
  writes = [],
  unknown = [];
// Every workbench method the host was asked for, in order: what the board costs while nothing changes.
const ipcMethods = [];
// Attempts holding a checkout and their requests, for the board's agent
// marks. Empty until the checks for those marks fill them.
let boardRuns = [],
  boardDecisions = [],
  boardRunsFail = false;
const copies = [];
window.__gpStubs.set("clipboard", {
  writeText: async (text) => {
    copies.push(text);
  },
});
const preparedRuns = [],
  appleDrafts = [];
// Off, the store refuses every preparation. On, it accepts one and starts a
// managed attempt, which is the only way a handoff's success path — the host
// closing the sheet from inside the form's own launch — is exercised.
let acceptPreparation = false;
// The code a refused preparation carries. `store_error` leaves the form's
// request pending for an exact retry; a definite refusal clears it.
let prepareRefusal = "store_error";
const fixtureRuns = new Map();
const issueCalls = [];
// `issueFailOnCall` aims a failure at one call of a run (1-based over every
// call so far); 0 fails them all. `holdIssue` parks a creation mid-run.
let issueFailure = "",
  issueFailOnCall = 0,
  holdIssue = false,
  releaseIssue,
  failIssueLinkOnce = false;
let appleStatus = {
  compiled: true,
  state: "available",
  reason: null,
  detail: "The on-device model is ready. Nothing leaves this Mac.",
};
let appleFailure = "";
const repos = ["GitPulse", "Manvi"].map((name, i) => ({
  id: `repo-${i}`,
  name,
  revision: 1,
  updated_at: 1,
  identity_key: `local:/fixture/${name}/.git`,
  remote_url: null,
}));
const workspace = {
  id: "workspace",
  name: "Developer tools",
  revision: 1,
  updated_at: 1,
  icon: "",
  color: "",
  pinned: false,
  archived: false,
  position: 1,
  description: "",
  repository_ids: ["repo-1"],
  repository_count: 1,
};
// A workspace with no member repositories. The board used to refuse New task
// here with nothing on screen saying why, and the empty state offered a New
// task that opened a sheet which could never be saved.
const emptyWorkspace = {
  id: "workspace-empty",
  name: "Fresh space",
  revision: 1,
  updated_at: 1,
  icon: "",
  color: "",
  pinned: false,
  archived: false,
  position: 2,
  description: "",
  repository_ids: [],
  repository_count: 0,
};
const workspaces = [workspace, emptyWorkspace];
const workspaceWrites = [];
/** Every `query` the board sent `items.list`, to prove filters never reach the store. */
const listQueries = [];
/** Every `tasks.suggest` the board sent, in order, and the replies parked while `suggestMode` is "hold". */
const suggestCalls = [],
  heldSuggest = [];
let suggestMode = "ok";
/** Every `tasks.organize` the board sent. `fail` is a store error the panel must show. */
const organizeCalls = [];
let organizeMode = "ok";
const suggestable = (input) =>
  tasks.filter(
    (task) =>
      task.status !== "done" &&
      !deleted.has(task.id) &&
      (!input.repository_id || task.repository_ids.includes(input.repository_id)) &&
      (input.max_priority === undefined || task.priority <= input.max_priority),
  );
const suggestRanking = (input) =>
  [...suggestable(input)]
    .sort((a, b) => a.priority - b.priority || (a.id < b.id ? -1 : 1))
    .slice(0, input.limit ?? 5);
const makeTask = (id, title, repository, status = "ready") => ({
  id,
  title,
  kind: "feature",
  status,
  priority: 2,
  severity: null,
  owner: null,
  due_at: null,
  labels: [],
  repository_ids: [repository],
  primary_repository_id: repository,
  home_workspace_id: null,
  position: Number(id.replace(/\D/g, "")) || 1,
  revision: 1,
  updated_at: 1,
  description: "Keep changes focused and verify the result.",
  acceptance_criteria: [],
  locked_fields: [],
  checklist: [],
  links: [],
  // As dc-store schema 11's upgrade leaves a profile: work that was Done is
  // archived, with the time it was completed.
  archived: status === "done",
  completed_at: status === "done" ? 1_000 + (Number(id.replace(/\D/g, "")) || 0) : null,
});
/** Store-maintained, as dc-store keeps it: set entering Done, kept while there, cleared leaving it. */
const completedAt = (previous, status) =>
  status !== "done"
    ? null
    : previous?.status === "done"
      ? (previous.completed_at ?? null)
      : Math.floor(Date.now() / 1000);
let tasks = [
  makeTask("task-1", "Keep repository tasks in sync", "repo-0", "in_progress"),
  {
    ...makeTask("task-2", "Make task sheets easier to scan", "repo-0", "review"),
    priority: 1,
    kind: "improvement",
    owner: "Bharath",
    labels: ["usability", "tasks", "desktop"],
    repository_ids: ["repo-0", "repo-1"],
  },
  makeTask("task-3", "Review the agent handoff", "repo-1", "backlog"),
  ...Array.from({ length: 32 }, (_, i) =>
    makeTask(`task-${i + 10}`, `Ready task ${String(i + 1).padStart(2, "0")}`, "repo-0"),
  ),
  // More completed tasks than one page holds, so the archive's "showing N of
  // M" line and its Load more are exercised against a real second page rather
  // than a list that happens to fit.
  ...Array.from({ length: 34 }, (_, i) =>
    makeTask(
      `task-${i + 100}`,
      `Completed task ${String(i + 1).padStart(2, "0")}`,
      "repo-0",
      "done",
    ),
  ),
];
let corruptDelete = false,
  loseDelete = false;
const deleted = new Set(),
  deleteWrites = [],
  restoreWrites = [],
  mergeWrites = [];
let mergeFailSource = "";
// Reads of one workspace's membership, and a switch that makes them fail.
let workspaceGets = 0,
  failWorkspaceGet = false;
/** What `attention.list` answers: the inbox's rows, as the store writes them. Empty unless a check sets it. */
let attentionRows = [];
let failList = false,
  corruptSave = false,
  loseSave = false,
  holdSave = false,
  releaseSave,
  holdSearch = false,
  heldSearch = [],
  holdGet = false,
  releaseGet;
/** Hold the catalog read a background refresh starts with, and any next-page task read, to open the gap between them. */
// The board's automatic read of the rest of its tasks asks 200 at a time from
// a cursor; a reload asks 30 at a time. These hold or fail only the former.
// failFill counts pages to fail, once each. A reload reads 200 at a time too,
// but only past its first page, so a column that fits one page is never hit.
let holdFill = false,
  heldFill = [],
  failFill = 0;
// The host's admission refusal ("Task storage is busy", workbench.rs): the code
// the board must treat as transient. `methods` names what is refused, `failing`
// turns it on and off, and every call of a named method is logged with its time
// so a check can read how often the board asks again. `listHold` parks the next
// `left` task-list answers as they were read, to release them after a write.
const busyFault = { methods: new Set(), failing: false, budget: 0, calls: [] };
const listHold = { left: 0, parked: [] };
// Every 200-row page read from a cursor: the fill's and Load more's.
let cursorReads = 0;
// Holds the catalog read a background refresh begins with, and any page read
// from a cursor, to stage a Load more clicked as a refresh starts.
let holdCatalog = false,
  heldCatalog = [],
  holdPages = false,
  heldPages = [];
const receipts = new Map(),
  proposals = new Map(),
  enhancementWrites = [],
  enhancementReads = [];
// Manvi's refinements, and the host write that accepts one (`proposals.apply`).
// `proposalCalls` holds what the host was sent, so the checks can read the protocol.
const refinements = new Map(),
  proposalCalls = [];
let refineCriteria = ["Exports CSV with a header row"],
  refineSplits = [{ title: "Index the export", description: "part" }];
// How many open tasks look related to whatever is filed or split. The host
// names the first 25 that the caller has not reviewed, as intake.rs does.
let relatedCount = 0,
  failGetTaskId = "";
const MAX_RELATED = 25;
const relatedTasks = () =>
  Array.from({ length: relatedCount }, (_, i) => ({
    item_id: `ft-rel-${String(i).padStart(3, "0")}`,
    title: `Related task ${i}`,
    status: "todo",
  }));
const unreviewedRelated = (input) =>
  relatedTasks()
    .filter((related) => !(input.reviewed_related ?? []).includes(related.item_id))
    .slice(0, MAX_RELATED);
const verdicts = new Map(),
  verdictReads = [];
// Parent links as the store holds them (child id -> parent id). `items.lineage`
// derives each card's parent and subtask progress from these and from the
// tasks' status, as the host's one read over `work_item_links` does.
const parentOf = new Map(),
  lineageReads = [];
let failLineage = false;
let verifyOptIn = false;
const verifyPosts = [];
const verifySaveCalls = [];
let failConfiguration = false,
  blankConfiguration = false,
  loseEnhancement = false,
  holdDelete = false,
  releaseDelete;
// Relinking a moved checkout and importing tab groups (see the end of the run).
let pickFolderResult = null,
  registerUnknown = false,
  loseRelink = false;
const relinkCalls = [],
  repoCommandCalls = [];
const missingCheckouts = new Set(),
  uncheckableCheckouts = new Set();
let uncheckableProbes = 0;
// What `repoStore.openRepo` asks the host for, answered the way an empty,
// healthy repository would. Only the tab-group checks open tabs.
const fixtureRepoCommands = {
  cmd_note_tab_activated: () => null,
  cmd_verify_status_enabled: () => verifyOptIn,
  cmd_verify_status_save: (a) => {
    verifySaveCalls.push(a);
    verifyOptIn = Boolean(a.enabled);
    return null;
  },
  cmd_verify_status_post: (a) => {
    verifyPosts.push(a);
    return {
      sha: "0123456789abcdef0123456789abcdef01234567",
      state: "success",
      description: "",
      dry_run: false,
      status_posted: true,
      commented: [],
      comment_note: null,
      would_run: [],
    };
  },
  cmd_resolve_repo: (a) => ({
    path: a.repoPath,
    name: a.repoPath.split("/").pop(),
    is_bare: false,
  }),
  // A task terminal opens the checkout holding the attempt's directory; the
  // fixture's directories are checkout roots.
  // Board checkout checks go through here too: a folder in `missingCheckouts`
  // is refused the way the host refuses a folder with no repository, and one in
  // `uncheckableCheckouts` fails for a reason that says nothing about it.
  cmd_resolve_git_root: (a) => {
    if (missingCheckouts.has(a.path)) throw `Not a Git repository: ${a.path}`;
    if (uncheckableCheckouts.has(a.path)) {
      uncheckableProbes += 1;
      throw `Operation not permitted (os error 1): ${a.path}`;
    }
    return a.path;
  },
  cmd_watch_repo: () => null,
  cmd_unwatch_repo: () => null,
  cmd_set_recent_menu: () => null,
  cmd_list_branches: () => [],
  cmd_get_status: () => [],
  cmd_list_tags: () => ({ tags: [], truncated: false }),
  cmd_stash_list: () => ({ entries: [], truncated: false }),
  cmd_branch_stats: () => ({
    updates: [],
    capped: false,
    compute_failures: 0,
    compared_to: "main",
  }),
  cmd_workspace_sync: () => ({ repos: [] }),
  cmd_repo_operation: () => null,
  cmd_last_fetch_at: () => null,
  cmd_devcouncil_init: (a) => ({
    repo: a.repoPath,
    state_dir: `${a.repoPath}/.devmap`,
    exclude: { status: "already_ignored", source: "harness" },
    workspace_registry: null,
    workspace_reason: null,
    skipped_untrusted: [],
    skipped_unavailable: [],
    devmap_available: false,
  }),
  cmd_devmap_maybe_refresh: () => ({
    decision: "skip_unavailable",
    facts: { available: false, is_fresh: false, schema_ok: false, already_building: false },
    reason: null,
  }),
};
const page = (items, start = 0, limit = 200) => ({
  ok: true,
  items: items.slice(start, start + limit),
  total: items.length,
  shown: items.slice(start, start + limit).length,
  has_more: start + limit < items.length,
  next_cursor: start + limit < items.length ? String(start + limit) : null,
});
mockIPC(
  async (cmd, args) => {
    if (cmd === "cmd_workbench_register_repository") {
      const known = repos.find((repo) => repo.identity_key === `local:${args.repoPath}/.git`);
      if (known) return JSON.stringify({ repository: known });
      // A folder the store has not seen registers as a record of its own, as
      // the host does — which is how a moved checkout ends up as a second one.
      if (!registerUnknown) return JSON.stringify({ repository: undefined });
      const name = args.repoPath.split("/").pop();
      const created = {
        id: args.id,
        name,
        revision: 1,
        updated_at: 1,
        identity_key: `local:${args.repoPath}/.git`,
        remote_url: null,
      };
      repos.push(created);
      return JSON.stringify({ repository: created });
    }
    if (cmd === "cmd_pick_folder") return pickFolderResult;
    // The host resolves the folder, then the store swaps the identity under the
    // same id: tasks keep pointing at it. Receipts make a retried request
    // return the first answer instead of relinking twice.
    if (cmd === "cmd_workbench_relink_repository") {
      relinkCalls.push(structuredClone(args));
      if (receipts.has(args.requestId)) return receipts.get(args.requestId);
      const index = repos.findIndex((repo) => repo.id === args.repositoryId);
      if (index < 0) throw { code: "not_found", message: "Fixture has no such repository" };
      if (repos[index].revision !== args.expectedRevision)
        throw { code: "revision_conflict", message: "Repository changed" };
      const identity = `local:${args.repoPath}/.git`;
      const holder = repos.find(
        (repo) => repo.identity_key === identity && repo.id !== args.repositoryId,
      );
      if (holder && tasks.some((task) => task.repository_ids.includes(holder.id)))
        throw {
          code: "repository_not_empty",
          message: `the repository registered at that checkout holds task links; distinct records are never merged`,
        };
      if (holder) repos.splice(repos.indexOf(holder), 1);
      const at = repos.findIndex((repo) => repo.id === args.repositoryId);
      repos[at] = {
        ...repos[at],
        identity_key: identity,
        name: args.repoPath.split("/").pop(),
        revision: repos[at].revision + 1,
      };
      const result = JSON.stringify({ repository: repos[at], path: args.repoPath, is_bare: false });
      receipts.set(args.requestId, result);
      if (loseRelink) {
        loseRelink = false;
        throw { code: "transport_error", message: "Lost relink reply" };
      }
      return result;
    }
    if (fixtureRepoCommands[cmd]) {
      repoCommandCalls.push(cmd);
      return fixtureRepoCommands[cmd](args);
    }
    // The Agent Inbox's snapshot (commands/worktrees.rs `InboxSnapshot`): no threads, no claimed lanes.
    if (cmd === "cmd_inbox_read")
      return { ok: true, repo_path: args.repoPath, threads: [], lanes: [], total: 0 };
    if (cmd === "cmd_ai_status") {
      return {
        harness: {
          available: false,
          binary: "",
          protocol: 0,
          posture: "",
          ops: [],
          error: "",
          error_code: "",
        },
        endpoints: [
          {
            base_url: "http://127.0.0.1:11434/v1",
            reachable: true,
            detail: "",
            models: ["quick-fixture"],
          },
        ],
        selected: { base_url: "http://127.0.0.1:11434/v1", model: "quick-fixture" },
        model_info: null,
        model_detail: "",
        ready: true,
        detail: "Fixture model ready.",
      };
    }
    // Never reaches `gh`: filing an issue is published the moment it runs, so
    // the fixture records what the board sent and answers the way the guarded
    // command does — a policy verdict plus gh's printed URL.
    if (cmd === "cmd_github_create_issue") {
      issueCalls.push(structuredClone(args));
      if (holdIssue)
        await new Promise((resolve) => {
          releaseIssue = resolve;
        });
      if (issueFailure && (!issueFailOnCall || issueCalls.length === issueFailOnCall))
        throw issueFailure;
      return {
        policy: {
          status: "allow",
          checked: true,
          target: "gh issue create",
          rule: "",
          severity: "",
          reason: "",
          demoted: "",
          grant_id: "",
          grant_issuer: "",
        },
        output: `Creating issue in fixture/GitPulse\n\nhttps://github.com/fixture/GitPulse/issues/${77 + issueCalls.length - 1}\n`,
      };
    }
    if (cmd === "cmd_apple_intelligence_status") return appleStatus;
    if (cmd === "cmd_apple_intelligence_draft") {
      appleDrafts.push(structuredClone(args.request));
      if (appleFailure) throw { code: appleFailure, message: "Apple Intelligence declined." };
      const fields = args.request.fields;
      return {
        title: fields.includes("title") ? "Route notifications to the right task" : null,
        description: fields.includes("description")
          ? "Keep the saved evidence and explain recovery."
          : null,
        rationale: "Written on this Mac by Apple Intelligence. No text left the device.",
      };
    }
    if (cmd !== "cmd_workbench_request") {
      unknown.push(cmd);
      throw Error(`Unconfigured command: ${cmd}`);
    }
    const input = JSON.parse(args.input);
    ipcMethods.push(args.method);
    if (busyFault.methods.has(args.method)) {
      // `budget` refuses that many calls and then lets the rest through: one refusal, then a quiet store.
      const refuse = busyFault.failing || busyFault.budget > 0;
      if (!busyFault.failing && refuse) busyFault.budget--;
      busyFault.calls.push({
        method: args.method,
        at: Date.now(),
        archive: input.archived === true && input.limit === 1,
        refused: refuse,
      });
      if (refuse) throw { code: "busy", message: "Task storage is busy" };
    }
    switch (args.method) {
      case "repositories.list": {
        const result = JSON.stringify(page(repos));
        return holdCatalog
          ? new Promise((resolve) => heldCatalog.push(() => resolve(result)))
          : result;
      }
      case "repositories.get":
        return JSON.stringify({ ok: true, item: repos.find((repo) => repo.id === input.id) });
      case "runs.list": {
        if (boardRunsFail) throw { code: "store_error", message: "Fixture runs are unavailable" };
        const items = boardRuns.filter(
          (run) =>
            (!input.state || run.state === input.state) &&
            (!input.task_id || run.task_id === input.task_id) &&
            (!input.repository_id || run.repository_id === input.repository_id),
        );
        return JSON.stringify({
          ok: true,
          items,
          shown: items.length,
          total: items.length,
          has_more: false,
          next_cursor: null,
        });
      }
      // A fixture checkout is its own repository: its Git directory sits inside
      // it, and nothing shares its common directory.
      case "runs.checkout_identity":
        return JSON.stringify({
          ok: true,
          cwd: input.repo_path,
          git_dir: `${input.repo_path}/.git`,
          git_common_dir: `${input.repo_path}/.git`,
        });
      case "decisions.list": {
        const items = boardDecisions.filter(
          (item) => item.run_id === input.run_id && (!input.state || item.state === input.state),
        );
        return JSON.stringify({
          ok: true,
          items,
          shown: items.length,
          total: items.length,
          has_more: false,
          next_cursor: null,
        });
      }
      case "runs.prepare_terminal":
      case "runs.prepare_managed": {
        preparedRuns.push(structuredClone(input));
        if (!acceptPreparation)
          throw { code: prepareRefusal, message: "The tasks fixture does not start agents." };
        const now = Math.floor(Date.now() / 1000);
        const run = {
          kind: args.method === "runs.prepare_managed" ? "managed" : "external_terminal",
          id: input.id,
          revision: 1,
          updated_at: 1,
          task_id: input.task_id,
          source_revision: input.source_revision,
          task_title: tasks.find((task) => task.id === input.task_id)?.title ?? "",
          repository_id: input.repository_id,
          provider: input.provider,
          permission_mode: input.permission_mode,
          state: "prepared",
          cwd: input.repo_path,
          created_at: now,
          expires_at: now + 300,
          session_id: null,
          exit_code: null,
          reason: "",
          outcome_uncertain: false,
        };
        fixtureRuns.set(run.id, run);
        return JSON.stringify({ ok: true, item: run });
      }
      case "runs.launch_managed": {
        const run = fixtureRuns.get(input.id);
        if (!run) throw { code: "not_found", message: "Fixture has no such attempt" };
        Object.assign(run, {
          state: "running",
          revision: run.revision + 1,
          session_id: "managed-session",
          provider_state: "running",
          provider_thread_id: "managed-thread",
          provider_turn_id: "managed-turn",
          effective_configuration: JSON.stringify({
            sandbox: { type: "readOnly" },
            approvalPolicy: "on-request",
          }),
          output: "",
          output_truncated: false,
        });
        return JSON.stringify({ ok: true, item: run });
      }
      // `ORDER BY position,id`, as the store lists them. Array order would make
      // a reorder look persisted whether or not its position was written.
      case "workspaces.list":
        return JSON.stringify(
          page([...workspaces].sort((a, b) => a.position - b.position || (a.id < b.id ? -1 : 1))),
        );
      case "workspaces.get":
        workspaceGets++;
        if (failWorkspaceGet)
          throw { code: "store_error", message: "Fixture workspace membership offline" };
        return JSON.stringify({
          ok: true,
          item: workspaces.find((space) => space.id === input.id) ?? workspace,
        });
      case "workspaces.put": {
        workspaceWrites.push(structuredClone(input));
        const index = workspaces.findIndex((space) => space.id === input.id);
        if (index < 0 && input.expected_revision === 0) {
          const created = {
            description: "",
            icon: "",
            color: "",
            pinned: false,
            archived: false,
            ...input,
            revision: 1,
            updated_at: 1,
            repository_count: (input.repository_ids ?? []).length,
          };
          delete created.expected_revision;
          delete created.request_id;
          workspaces.push(created);
          return JSON.stringify({ ok: true, item: created });
        }
        if (index < 0) throw { code: "not_found", message: "Fixture has no such workspace" };
        if (workspaces[index].revision !== input.expected_revision)
          throw { code: "conflict", message: "Fixture workspace changed elsewhere" };
        const saved = {
          ...workspaces[index],
          ...input,
          revision: workspaces[index].revision + 1,
          repository_count: (input.repository_ids ?? workspaces[index].repository_ids).length,
        };
        workspaces[index] = saved;
        return JSON.stringify({ ok: true, item: saved });
      }
      case "enhancements.wake":
      case "enhancements.worker":
        return JSON.stringify({
          ok: true,
          state: "disabled",
          reason: "",
          task_id: "",
          proposal_id: "",
          next_check_at: 0,
        });
      case "attention.list":
        return JSON.stringify(page(attentionRows));
      // What Manvi's verification says about a card, as the host reads it from the
      // store. `verdicts` holds the cards that have one; every other card is "none".
      case "verifications.board": {
        verdictReads.push([...input.ids]);
        return JSON.stringify({
          ok: true,
          items: Object.fromEntries(
            input.ids.filter((id) => verdicts.has(id)).map((id) => [id, verdicts.get(id)]),
          ),
        });
      }
      case "verifications.status":
        return JSON.stringify(
          verdicts.get(input.id) ?? { ok: true, state: "none", stale: false, record: null },
        );
      // Each named live card's parent and how many of its live subtasks are Done.
      // A card the store does not hold is left out, so the board shows it as unknown.
      case "items.lineage": {
        lineageReads.push([...input.ids]);
        if (failLineage) throw { code: "store_error", message: "Fixture lineage is unavailable" };
        const live = (id) => tasks.some((task) => task.id === id) && !deleted.has(id);
        const statusOf = (id) => tasks.find((task) => task.id === id)?.status;
        const items = {};
        for (const id of input.ids.filter(live)) {
          const kids = [...parentOf]
            .filter(([child, parent]) => parent === id && live(child))
            .map(([child]) => child);
          const parent = parentOf.get(id);
          items[id] = {
            parent_item_id: parent && live(parent) ? parent : null,
            children: {
              total: kids.length,
              done: kids.filter((child) => statusOf(child) === "done").length,
            },
          };
        }
        return JSON.stringify({ ok: true, items });
      }
      // As dc-store answers it (src-tauri/vendored/dc-store/src/workbench/items.rs):
      // blocked_by is every live, unfinished task whose "blocks" link names this one,
      // blocking is this task's own "blocks" targets that are live and unfinished, and
      // open_subtasks are its live, unfinished children. The task sheet's Relations
      // section reads one (TaskRelations, e531cd2d6); a wave reads a batch.
      case "items.readiness": {
        const live = (id) => tasks.some((task) => task.id === id) && !deleted.has(id);
        const ref = (id) => {
          const task = tasks.find((item) => item.id === id);
          return { id, title: task.title, status: task.status };
        };
        const open = (id) => live(id) && ref(id).status !== "done";
        const blocks = (task) => (task?.links ?? []).filter((link) => link.kind === "blocks");
        const readiness = (id) => {
          const blocked_by = tasks
            .filter((task) => open(task.id) && blocks(task).some((link) => link.item_id === id))
            .map((task) => ref(task.id));
          const blocking = blocks(tasks.find((task) => task.id === id))
            .filter((link) => open(link.item_id))
            .map((link) => ref(link.item_id));
          const children = [...parentOf]
            .filter(([child, parent]) => parent === id && live(child))
            .map(([child]) => child);
          const open_subtasks = children.filter(open).map(ref);
          const ready = blocked_by.length === 0;
          return {
            id,
            ready,
            ready_with_subtasks: ready && open_subtasks.length === 0,
            readiness_reason: !ready
              ? "blocked_by_tasks"
              : open_subtasks.length
                ? "open_subtasks"
                : "ready",
            blocked_by,
            blocking,
            open_subtasks,
            open_subtask_count: open_subtasks.length,
            total_subtask_count: children.length,
          };
        };
        if (typeof input.id === "string") {
          if (!live(input.id)) throw { code: "not_found", message: `no live task ${input.id}` };
          return JSON.stringify({ ok: true, item: readiness(input.id) });
        }
        return JSON.stringify({
          ok: true,
          items: [...new Set(input.ids)].filter(live).map(readiness),
          truncated: false,
        });
      }
      case "enhancements.configuration": {
        if (failConfiguration)
          throw { code: "worker_error", message: "Manvi temporarily unavailable" };
        return JSON.stringify({
          ok: true,
          provider: "local",
          model: blankConfiguration ? "" : "quick-fixture",
          model_source: "fixture",
          providers: ["local"],
        });
      }
      // As the store lists them: `newest` is newest first, `states` filters, and
      // the page is `limit` long with a cursor past it. The fixture used to return
      // every attempt in one page, so nothing here could ever be on page two.
      case "enhancements.list": {
        let items = [...proposals.values()].filter(
          (p) => p.task_id === input.task_id && (!input.states || input.states.includes(p.state)),
        );
        if (input.newest) items = items.reverse();
        return JSON.stringify(page(items, Number(input.cursor ?? 0), input.limit ?? 200));
      }
      case "enhancements.get":
        enhancementReads.push(input.id);
        return JSON.stringify({
          ok: true,
          item: proposals.get(input.id) ?? refinements.get(input.id),
        });
      case "enhancements.refine": {
        proposalCalls.push({ method: args.method, ...structuredClone(input) });
        const source = tasks.find((task) => task.id === input.id);
        const id = `enh-refine-${refinements.size + 1}`;
        refinements.set(id, {
          id,
          revision: 2,
          updated_at: 1,
          kind: "refine",
          state: "ready",
          task_id: source.id,
          source_revision: source.revision,
          fields: ["acceptance_criteria", "split_into", "duplicate_of"],
          provider: "local",
          model: "quick-fixture",
          automatic: false,
          created_at: 1,
          expires_at: 2,
          accepted_fields: [],
          created_item_ids: [],
          proposed: {
            acceptance_criteria: refineCriteria.map((text) => text),
            split_into: structuredClone(refineSplits),
            duplicate_of: [],
          },
        });
        return JSON.stringify({
          ok: true,
          applied: false,
          enhancement_id: id,
          task_id: source.id,
          request_id: input.request_id,
          source_revision: source.revision,
          provider: "local",
          model: "quick-fixture",
          proposal: {
            acceptance_criteria: refineCriteria.map((text) => ({ text, cites: [] })),
            split_into: refineSplits.map((split) => ({ ...split, cites: [] })),
            duplicate_of: [],
            rationale: "Fixture refinement.",
          },
          dropped: [],
          grounding: { status: "grounded", index_fresh: true, symbols: [] },
          limits: {},
        });
      }
      case "proposals.apply": {
        proposalCalls.push({ method: args.method, ...structuredClone(input) });
        const stored = refinements.get(input.id),
          index = tasks.findIndex((task) => task.id === stored?.task_id);
        // The store's one code for both sides: the proposal's own revision, then the task's.
        if (!stored || stored.revision !== input.expected_revision || stored.state !== "ready")
          throw {
            code: "revision_conflict",
            message: `expected revision ${input.expected_revision}; current revision is ${stored?.revision ?? 0}`,
          };
        if (tasks[index].revision !== input.expected_task_revision)
          throw {
            code: "revision_conflict",
            message: "the task changed before refinement acceptance",
          };
        const lockedFields = tasks[index].locked_fields ?? [];
        if (input.fields.some((field) => lockedFields.includes(field)))
          throw { code: "field_locked", message: "a selected task field is locked" };
        if (input.fields.includes("split_into")) {
          const held = unreviewedRelated(input);
          if (held.length)
            return JSON.stringify({
              ok: false,
              outcome: "related_tasks_exist",
              splits: [{ index: 0, title: stored.proposed.split_into[0].title, related: held }],
              scan_complete: true,
            });
        }
        const criteria = input.fields.includes("acceptance_criteria")
          ? stored.proposed.acceptance_criteria
              .map((text) => text.trim())
              .filter(
                (text, at, all) =>
                  text &&
                  all.indexOf(text) === at &&
                  !tasks[index].acceptance_criteria.includes(text),
              )
          : [];
        tasks[index] = {
          ...tasks[index],
          acceptance_criteria: [...tasks[index].acceptance_criteria, ...criteria],
          revision: tasks[index].revision + 1,
        };
        refinements.set(stored.id, {
          ...stored,
          revision: stored.revision + 1,
          state: "accepted",
          accepted_fields: input.fields,
        });
        return JSON.stringify({
          ok: true,
          outcome: "applied",
          item_id: stored.task_id,
          enhancement_id: stored.id,
          revision: tasks[index].revision,
          criteria_added: criteria.length,
          links_added: 0,
          created_item_ids: input.fields.includes("split_into") ? ["ft-split-1"] : [],
        });
      }
      case "enhancements.create":
      case "enhancements.generate":
      case "enhancements.complete":
      case "enhancements.accept":
      case "enhancements.undo":
      case "enhancements.dismiss": {
        if (args.method === "enhancements.dismiss" && refinements.has(input.id)) {
          const stored = refinements.get(input.id);
          if (stored.revision !== input.expected_revision)
            throw { code: "revision_conflict", message: "Suggestion changed" };
          refinements.set(stored.id, {
            ...stored,
            revision: stored.revision + 1,
            state: "dismissed",
          });
          return JSON.stringify({ ok: true, item: refinements.get(input.id) });
        }
        enhancementWrites.push({ method: args.method, ...structuredClone(input) });
        if (receipts.has(input.request_id)) return receipts.get(input.request_id);
        let proposal = proposals.get(input.id);
        if (args.method === "enhancements.create") {
          const source = structuredClone(tasks.find((task) => task.id === input.task_id));
          proposal = {
            id: input.id,
            revision: 1,
            updated_at: 1,
            task_id: input.task_id,
            source_revision: source.revision,
            source,
            fields: input.fields,
            state: "pending",
            provider: input.provider,
            model: input.model,
            automatic: false,
            created_at: Math.floor(Date.now() / 1000),
            expires_at: Math.floor(Date.now() / 1000) + 60,
          };
        } else {
          if (!proposal || proposal.revision !== input.expected_revision)
            throw { code: "revision_conflict", message: "Suggestion changed" };
          proposal = { ...proposal, revision: proposal.revision + 1 };
          if (args.method === "enhancements.generate") {
            proposal.state = "running";
            proposal.worker_id = "worker";
          }
          if (args.method === "enhancements.complete") {
            // Mirrors the store: a completion carries a proposal or a reason it
            // failed, never both, and never a field nobody asked for.
            if (input.failure !== undefined) {
              proposal.state = "failed";
              proposal.failure = input.failure;
            } else {
              for (const field of ["title", "description"]) {
                if (input[field] !== undefined && !proposal.fields.includes(field))
                  throw {
                    code: "invalid_input",
                    message: "a proposal cannot change a field that was not requested",
                  };
                if (input[field] === undefined && proposal.fields.includes(field))
                  throw { code: "invalid_input", message: `missing proposed ${field}` };
              }
              proposal.state = "ready";
              proposal.proposed = {
                ...Object.fromEntries(proposal.fields.map((field) => [field, input[field]])),
              };
              proposal.rationale = input.rationale ?? "";
            }
          }
          if (args.method === "enhancements.dismiss") {
            proposal.state = proposal.state === "running" ? "cancel_requested" : "dismissed";
          }
          if (args.method === "enhancements.accept" || args.method === "enhancements.undo") {
            const index = tasks.findIndex((task) => task.id === proposal.task_id),
              current = tasks[index];
            if (current.revision !== input.expected_task_revision)
              throw { code: "revision_conflict", message: "Task changed" };
            const fields =
              args.method === "enhancements.accept" ? input.fields : proposal.accepted_fields;
            const source =
              args.method === "enhancements.accept" ? proposal.proposed : proposal.source;
            tasks[index] = {
              ...current,
              ...Object.fromEntries(fields.map((field) => [field, source[field]])),
              revision: current.revision + 1,
            };
            proposal.state = args.method === "enhancements.accept" ? "accepted" : "undone";
            proposal.accepted_fields = fields;
          }
        }
        proposals.set(proposal.id, proposal);
        const result = JSON.stringify({ ok: true, item: proposal });
        receipts.set(input.request_id, result);
        if (loseEnhancement && args.method === "enhancements.accept") {
          loseEnhancement = false;
          throw { code: "transport_error", message: "Lost enhancement reply" };
        }
        return result;
      }
      case "items.list": {
        listQueries.push(input.query ?? "");
        if (failList) throw { code: "store_error", message: "Fixture task storage offline" };
        // dc-store schema 11: `deleted` reads deleted tasks instead of live
        // ones, `archived` filters on the flag (omitted: both), `status` is
        // optional, and `order` picks the key the store pages on.
        const matching = tasks
          .filter(
            (task) =>
              deleted.has(task.id) === (input.deleted === true) &&
              (input.status === undefined || task.status === input.status) &&
              (input.archived === undefined || task.archived === input.archived) &&
              (!input.repository_id || task.repository_ids.includes(input.repository_id)) &&
              (!input.workspace_id ||
                task.repository_ids.some((id) => workspace.repository_ids.includes(id))) &&
              (!input.query || task.title.toLowerCase().includes(input.query.toLowerCase())),
          )
          // `ORDER BY t.position,t.id`, the same key the store pages on. The
          // fixture used to page in array order, so `items.put` — which appends
          // — moved an edited task to the end of its new column and off the
          // first page. Paging is what this fixture is for, so the order it
          // pages in has to be the real one.
          .sort((a, b) => {
            const byId = a.id < b.id ? -1 : a.id > b.id ? 1 : 0;
            if (input.order === "completed")
              return (b.completed_at ?? 0) - (a.completed_at ?? 0) || byId;
            if (input.order === "updated") return b.updated_at - a.updated_at || byId;
            return a.position - b.position || byId;
          });
        const result = JSON.stringify(page(matching, Number(input.cursor ?? 0), input.limit));
        if (listHold.left > 0) {
          listHold.left--;
          return new Promise((resolve) => listHold.parked.push(() => resolve(result)));
        }
        if (holdSearch && input.query === "older")
          return new Promise((resolve) => heldSearch.push(() => resolve(result)));
        if (holdPages && input.cursor)
          return new Promise((resolve) => heldPages.push(() => resolve(result)));
        if (input.cursor && input.limit === 200) cursorReads++;
        if (input.cursor && input.limit === 200 && failFill > 0) {
          failFill--;
          throw { code: "store_error", message: "Fixture lost a page" };
        }
        if (input.cursor && input.limit === 200 && holdFill)
          return new Promise((resolve) => heldFill.push(() => resolve(result)));
        return result;
      }
      case "items.get": {
        if (failGetTaskId === input.id)
          throw { code: "transport_error", message: "Lost task read" };
        const found = tasks.find((task) => task.id === input.id);
        const result = JSON.stringify({ ok: true, item: found ? { logs: "", ...found } : found });
        if (holdGet)
          return new Promise((resolve) => {
            releaseGet = () => resolve(result);
          });
        return result;
      }
      case "items.brief.get": {
        const task = tasks.find((item) => item.id === input.id);
        if (!task || deleted.has(task.id))
          throw { code: "not_found", message: "Fixture has no such task" };
        if (task.revision !== input.expected_revision)
          throw { code: "revision_conflict", message: "Reload the task before exporting" };
        const repositories = task.repository_ids.map((id) => {
          const repo = repos.find((item) => item.id === id);
          return {
            id,
            revision: repo?.revision ?? 1,
            updated_at: repo?.updated_at ?? 1,
            name: repo?.name ?? id,
          };
        });
        const home = task.home_workspace_id
          ? workspaces.find((space) => space.id === task.home_workspace_id)
          : null;
        const logs =
          typeof task.logs === "string" && task.logs.trim()
            ? `\n## Raw logs\nPasted evidence. Keep stack frames, timestamps, error codes and quoted text exactly as written.\n\n\`\`\`\n${task.logs}\n\`\`\`\n`
            : "";
        const markdown = `# Task brief v1\n\n## Title\n${task.title}\n\nTask: ${task.id} (revision ${task.revision})\n\n## Description\n${task.description || ""}\n${logs}`;
        return JSON.stringify({
          ok: true,
          item: {
            id: task.id,
            revision: task.revision,
            updated_at: task.updated_at,
            format_version: 1,
            task: { logs: "", ...task },
            repositories,
            workspace: home
              ? {
                  id: home.id,
                  revision: home.revision,
                  updated_at: home.updated_at,
                  name: home.name,
                }
              : null,
            markdown,
          },
        });
      }
      case "items.delete": {
        deleteWrites.push(structuredClone(input));
        if (holdDelete)
          await new Promise((resolve) => {
            releaseDelete = resolve;
          });
        if (receipts.has(input.request_id)) return receipts.get(input.request_id);
        const previous = tasks.find((task) => task.id === input.id);
        if (!previous || deleted.has(input.id) || previous.revision !== input.expected_revision)
          throw { code: "revision_conflict", message: "Task changed before deletion." };
        deleted.add(input.id);
        previous.revision += 1;
        previous.updated_at = Math.floor(Date.now() / 1000);
        const result = JSON.stringify({ ok: true, item: { ...previous, deleted: true } });
        receipts.set(input.request_id, result);
        if (corruptDelete) {
          corruptDelete = false;
          return JSON.stringify({ ok: false });
        }
        if (loseDelete) {
          loseDelete = false;
          throw { code: "transport_error", message: "Lost delete reply" };
        }
        return result;
      }
      // The host's merge (intake_merge.rs). The fixture keeps its reply shape
      // and its two effects the board reads: sources deleted, target rewritten.
      // `mergeFailSource` makes that source's delete fail after its reason is
      // recorded, which the host reports as a partial merge.
      case "items.merge": {
        mergeWrites.push(structuredClone(input));
        const target = tasks.find((task) => task.id === input.into.id);
        if (!target || target.revision !== input.into.expected_revision)
          throw {
            code: "revision_conflict",
            message: "This task changed since the board drew it.",
          };
        const rows = input.sources.map((source) => {
          const task = tasks.find((item) => item.id === source.id);
          if (source.id === mergeFailSource)
            return {
              task_id: source.id,
              item_id: source.id,
              title: task.title,
              outcome: "not_merged",
              copied_revision: task.revision,
              detail:
                "Its merge reason is recorded on it, but deleting it failed (fixture), so it is still on the board.",
            };
          deleted.add(source.id);
          task.revision += 1;
          return {
            task_id: source.id,
            item_id: source.id,
            title: task.title,
            outcome: "merged",
            copied_revision: task.revision - 1,
            detail: null,
          };
        });
        target.revision += 1;
        target.description += rows
          .filter((row) => row.outcome === "merged")
          .map((row) => `\n\n## Merged from ${row.item_id}`)
          .join("");
        const ok = rows.every((row) => row.outcome !== "not_merged");
        return JSON.stringify({
          ok,
          outcome: ok ? "merged" : "partial",
          item_id: target.id,
          revision: target.revision,
          sources: rows,
          next_step: ok ? null : "Run the same merge again to finish it.",
        });
      }
      case "items.restore": {
        restoreWrites.push(structuredClone(input));
        if (receipts.has(input.request_id)) return receipts.get(input.request_id);
        const previous = tasks.find((task) => task.id === input.id);
        if (!previous) throw { code: "not_found", message: "Fixture has no such task" };
        if (!deleted.has(input.id))
          throw { code: "invalid_state", message: "This task is not deleted." };
        if (previous.revision !== input.expected_revision)
          throw { code: "conflict", message: "Task changed since it was deleted." };
        deleted.delete(input.id);
        previous.revision += 1;
        previous.updated_at = Math.floor(Date.now() / 1000);
        const result = JSON.stringify({ ok: true, item: { ...previous } });
        receipts.set(input.request_id, result);
        return result;
      }
      case "items.put": {
        writes.push(structuredClone(input));
        if (failIssueLinkOnce && input.labels?.some((label) => label.startsWith("issue-"))) {
          failIssueLinkOnce = false;
          throw { code: "conflict", message: "Task changed. Reload the saved task." };
        }
        if (holdSave)
          await new Promise((resolve) => {
            releaseSave = resolve;
          });
        if (receipts.has(input.request_id)) return receipts.get(input.request_id);
        const previous = tasks.find((task) => task.id === input.id);
        if ((previous?.revision ?? 0) !== input.expected_revision)
          throw { code: "conflict", message: "Task changed. Reload the saved task." };
        const { expected_revision, request_id, ...draft } = input;
        if ("completed_at" in draft)
          throw { code: "invalid_input", message: "unknown field completed_at" };
        // A field the request omits keeps its stored value, as dc-store's `put_item` does.
        const kept = {
          archived: previous?.archived ?? false,
          checklist: previous?.checklist ?? [],
          links: previous?.links ?? [],
        };
        const item = {
          ...kept,
          ...draft,
          due_at: draft.due_at ?? null,
          completed_at: completedAt(previous, draft.status),
          revision: expected_revision + 1,
          updated_at: 2,
        };
        tasks = [...tasks.filter((task) => task.id !== item.id), item];
        const result = JSON.stringify({ ok: true, item });
        receipts.set(request_id, result);
        if (corruptSave) {
          corruptSave = false;
          return JSON.stringify({ ok: true, item: {} });
        }
        if (loseSave) {
          loseSave = false;
          throw { code: "transport_error", message: "Fixture lost the save reply" };
        }
        return result;
      }
      // Manvi's ranking of the open tasks, as the store would answer it: the
      // priority order, scoped to a repository when one is asked for.
      case "tasks.suggest": {
        suggestCalls.push(structuredClone(input));
        if (suggestMode === "fail")
          throw { code: "store_error", message: "Fixture suggestions offline" };
        const open = suggestable(input),
          ranked = suggestRanking(input);
        const answer = JSON.stringify({
          ok: true,
          generated_at: 1,
          candidates: open.length,
          blocked: [],
          excluded: { in_progress: 0, review: 0, duplicate: 0, blocked: 0, filtered: 0 },
          board: { scanned: open.length, complete: true, unhydrated: 0 },
          verification: { checked: 0, unchecked: 0, failed: 0 },
          suggestions: ranked.map((task, i) => ({
            rank: i + 1,
            id: task.id,
            title: task.title,
            status: task.status,
            priority: task.priority,
            score: 100 - i,
            reason: `fixture rank ${i + 1}`,
            signals: [],
          })),
        });
        if (suggestMode === "hold")
          return new Promise((resolve) => heldSuggest.push(() => resolve(answer)));
        return answer;
      }
      // A reviewable priority proposal. The fixture names one change for task-3
      // from the task as it is now. Accepting it is a separate items.put.
      case "tasks.organize": {
        organizeCalls.push(structuredClone(input));
        if (organizeMode === "fail")
          throw { code: "store_error", message: "Fixture organise offline" };
        const task = tasks.find((item) => item.id === "task-3");
        return JSON.stringify({
          ok: true,
          generated_at: 1,
          method: "deterministic",
          changes: task
            ? [
                {
                  id: task.id,
                  title: task.title,
                  status: task.status,
                  revision: task.revision,
                  from: task.priority,
                  to: 0,
                  rule: "severity_critical",
                  reason: "critical severity",
                },
              ]
            : [],
          order: task ? [{ status: task.status, ids: [task.id] }] : [],
          groups: [],
          coverage: { read: 1, unread: 0, unhydrated: 0, unrevisioned: 0, complete: true },
          order_note: "Column order is priority, then due date, using the proposed priority.",
          differs: ["severity", "blockers", "age", "verification"],
        });
      }
      default:
        unknown.push(args.method);
        throw Error(`Unconfigured method: ${args.method}`);
    }
  },
  { shouldMockEvents: true },
);
applyPlatformClass();
themeStore.setTheme(params.get("theme") === "light" ? "light" : "dark");
void harnessStore.selectModel({ base_url: "http://127.0.0.1:11434/v1", model: "quick-fixture" });
window.addEventListener("error", (e) => {
  // Chrome's ResizeObserver delivery notice carries no exception: it is the
  // browser deferring a notification, not the board failing. An event with a
  // real error attached still counts (isBrowserObserverNoise's contract).
  if (
    !e.error &&
    /^ResizeObserver loop (?:limit exceeded|completed with undelivered notifications)\.?$/.test(
      String(e.message || "").trim(),
    )
  )
    return;
  crashes.push(e.message);
});
window.addEventListener("unhandledrejection", (e) => crashes.push(String(e.reason)));
const root = document.getElementById("app");
// The board's polls (a running Manvi suggestion, for one) pause while the
// window is in the background. A person is looking at the board for the whole
// run, including after a real window blur (see harness/foreground.ts). The one
// background check below sets `document.hidden`, which outranks it.
holdForeground();
// A fresh board opens most urgent first. The checks below move cards within
// their columns, which only the board's own order allows, so the run starts
// there; the order checks switch to Priority first themselves.
const openedInPriorityOrder = get(interfaceStore).taskOrder === "priority";
interfaceStore.setTaskOrder("board");
mount(TasksHost, { target: root });
let confirmations = 0,
  confirmAnswer = true;
const settle = async (ms = 30) => {
  await tick();
  await new Promise((resolve) => setTimeout(resolve, ms));
  await tick();
  const pendingPrompt = get(promptState);
  const prompt = pendingPrompt
    ? [...document.querySelectorAll('[role="dialog"]')]
        .filter((node) => node.getAttribute("aria-label") === pendingPrompt.options.title)
        .at(-1)
    : null;
  if (prompt && pendingPrompt.options.title.startsWith("Delete")) {
    button(pendingPrompt.options.confirmLabel, prompt)?.click();
    await new Promise((resolve) => setTimeout(resolve, 0));
    await tick();
  }
  if (prompt && pendingPrompt.options.title.startsWith("Discard")) {
    confirmations++;
    [...prompt.querySelectorAll("button")]
      .find(
        (button) =>
          button.textContent.trim() === (confirmAnswer ? "Discard edits" : "Keep editing"),
      )
      ?.click();
    await new Promise((resolve) => setTimeout(resolve, 0));
    await tick();
  }
  if (prompt && pendingPrompt.options.title === "Refresh from saved task?") {
    button("Refresh", prompt)?.click();
    await new Promise((resolve) => setTimeout(resolve, 0));
    await tick();
  }
};
// A popover leaves with a short exit now (`popoverExit`, 70 ms), so it is still
// on screen for a moment after the close that dismissed it. A check that asks
// "is it gone?" waits for the exit, bounded, and then asserts: it never skips
// the assertion, and a popover that stays still fails it.
const untilGone = async (probe) => {
  for (const end = Date.now() + 3000; probe() && Date.now() < end; ) await settle(30);
};
const wait = async (predicate, budgetMs = 15_000) => {
  const deadline = Date.now() + budgetMs;
  while (Date.now() < deadline) {
    if (predicate()) return;
    await settle();
  }
  throw Error(`Timed out waiting for task UI [${describeForeground()}]`);
};
const aliases = {
  "Quick Enhance": "Quick Enhance…",
  "Add task to Ready": "New task in Ready",
  "Close workspace details": "Close workspace settings",
  "Refresh tasks": "Refresh",
  "List view": "List",
  "Board view": "Board",
  "Duplicate task…": "Duplicate…",
  "Delete task": "Delete",
  "Copy for agent": "Copy task for an AI agent",
};
const button = (text, within = root) =>
  [...within.querySelectorAll("button")].find((el) => {
    const names = [text, aliases[text]].filter(Boolean);
    return (
      names.includes(el.textContent.trim()) ||
      names.includes(el.getAttribute("aria-label")) ||
      names.includes(el.querySelector(":scope > span.flex-1")?.textContent.trim())
    );
  });
const field = (text) =>
  [...root.querySelectorAll(".task-editor label")]
    .find(
      (el) =>
        el.firstChild?.textContent.trim() ===
        (text === "Due date" || text === "Due" ? "Due" : text === "Custom type" ? "Type" : text),
    )
    ?.querySelector("input,textarea,select");
// The label carries the engine's name, so matching on text alone stopped
// finding this button the moment a second engine existed. The class is the
// stable handle; the text lookups stay first so failures still name a label.
const enhanceButton = () =>
  button("Improve with Manvi") ??
  button("Enhance with Manvi") ??
  button("Draft with Manvi") ??
  root.querySelector(".manvi-assist button.ask");
// Scoped to board cards. The archive dock's rows carry `data-card-id` too, so
// an unscoped lookup returned an archive row whenever the dock was open — and
// an archive row has no context menu, no column and no drag, so every check
// built on it would have failed for a reason that had nothing to do with what
// it was testing.
const card = (id) => root.querySelector(`[data-task-card][data-card-id="${id}"]`);
// The repository control is a trigger on the pane plus a popover portaled to
// the body, which is outside `root` — so these reach it through `document`,
// the same way the context-menu helpers above already do.
const repoToggle = () => editor()?.querySelector("[data-task-repo-picker] .repo-trigger");
// Due is not a labelled input any more, so `field("Due")` cannot reach it.
const dueTrigger = () => editor()?.querySelector('[data-testid="task-due-trigger"]');
const editorSection = (id) => editor()?.querySelector(`[data-editor-section="${id}"]`);
const assistBody = () => editor()?.querySelector('[data-testid="task-assist-body"]');
const assistToggle = () => editor()?.querySelector('[data-testid="task-assist-toggle"]');
const onScreen = (el) => Boolean(el) && el.getClientRects().length > 0;
const repoPopup = () => document.querySelector("[data-task-repo-popup]");
const addRepoMenu = () => document.querySelector("[data-add-repo-popup]");
const addRepoTrigger = () => root.querySelector("[data-add-repo] button");
const workspaceTab = (name) =>
  [...root.querySelectorAll('nav[aria-label="Task scopes"] button')].find((el) =>
    el.textContent.trim().startsWith(name),
  );
const fitsViewport = (el, pad = 1) => {
  if (!el) return false;
  const r = el.getBoundingClientRect();
  return (
    r.width > 0 &&
    r.height > 0 &&
    r.left >= -pad &&
    r.top >= -pad &&
    r.right <= innerWidth + pad &&
    r.bottom <= innerHeight + pad
  );
};
const uncropped = (el) => Boolean(el) && el.scrollWidth <= el.clientWidth + 1;
const openRepoPicker = async () => {
  if (!repoPopup()) repoToggle()?.click();
  await settle(80);
  return repoPopup();
};
// Dismissed the way a reader dismisses it: a pointerdown outside. The picker
// listens on the capture phase, so this reaches it from `body`.
const closeRepoPicker = async () => {
  if (repoPopup()) document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
  await settle(60);
};
const repoRow = (name) =>
  [...(repoPopup()?.querySelectorAll(".repo-row") ?? [])].find(
    (row) => row.querySelector(".repo-name")?.textContent.trim() === name,
  );
// The whole closed control, not just the button: the trigger names the linked
// repositories as chips and the `summaryLine` sentence sits directly under it,
// because chips cannot say "no primary chosen". Both are what a reader sees
// without opening anything, so both count as the summary.
const repoSummaryText = () => editor()?.querySelector("[data-task-repo-picker]")?.textContent ?? "";
const editor = () => root.querySelector(".task-editor");
const check = (name, pass) => {
  results.push({ name, pass: Boolean(pass) });
  reportProgress(results.length, name);
};
check("a fresh Tasks board opens most urgent first", openedInPriorityOrder);
const change = async (el, value, event = "input") => {
  if (!el) throw Error("Missing form field");
  el.value = value;
  el.dispatchEvent(new Event(event, { bubbles: true }));
  await settle();
};
const click = async (text) => {
  if (text === "Clear task search")
    return change(root.querySelector('[aria-label="Search tasks"]'), "");
  const scope =
    text === "Delete selected tasks" || text === "Clear task selection"
      ? root.querySelector(".selection")
      : root;
  const el = button(
    text === "Delete selected tasks" ? "Delete" : text === "Clear task selection" ? "Clear" : text,
    scope,
  );
  if (!el) throw Error(`Missing button: ${text}`);
  el.click();
  await settle();
};
// A task menu is portaled to the body and leaves with a short exit that ends on
// a frame. Where frames come slowly (WebKitGTK drawing in software on the Linux
// runner) the menu a choice just dismissed is still in the document when the
// next one opens: it is ahead of the new one, and still on the page it was left
// on, so the first `[role=menu]` has no "Move to…" row and the click on it threw
// "undefined is not an object". So a menu is opened only once the last one has
// gone, and a row that is not there is named along with what the menu did show.
const taskMenu = () => document.querySelector('[role="menu"][aria-label="Task actions"]');
const menuRow = (label) => {
  const menu = taskMenu();
  const found = menu && button(label, menu);
  if (found) return found;
  const open = [...document.querySelectorAll('[role="menu"]')];
  throw Error(
    `The task menu has no "${label}" row (${open.length} menu(s) in the page; the first shows: ${[...(open[0]?.querySelectorAll("button") ?? [])].map((el) => el.textContent.trim()).join(" / ") || "nothing"})`,
  );
};
const moveThroughMenu = async (id, status) => {
  await untilGone(taskMenu);
  card(id).dispatchEvent(
    new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 50, clientY: 80 }),
  );
  await settle();
  menuRow("Move to…").click();
  await settle();
  menuRow(status).click();
  await settle(150);
};
await wait(() => card("task-1"));
if (params.has("check")) {
  try {
    // ---- A change must not make the board blink ---------------------------
    // The board keeps what it shows while it re-reads. Every check records the
    // DOM with a MutationObserver (a poll cannot see a blink between two
    // frames) and asserts its own setup, so it cannot pass on a board that
    // never had the thing that might flicker.
    {
      let flickerStep = "start";
      const nap = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
      // A refused live read is asked again on the loader's backoff, which doubles up to LIVE_RETRY_MAX_MS
      // (liveLoader.ts), and a change that arrives meanwhile waits for it too. A step that waits for the board's
      // next read waits for that read, bounded by the longest the backoff can be plus the read itself on a loaded
      // host; a fixed nap shorter than the backoff it has climbed to reads the board before the read that counts.
      const readBudget = LIVE_RETRY_MAX_MS + 5_000;
      const heldCue = () => root.querySelector('[data-testid="task-board-paused"]')?.dataset.held;
      const churn = (target = root) => {
        const records = [];
        // Whether a target sat in a paging row is read as it is observed: the button is gone from the document by the time a check asks.
        const note = (list) => {
          for (const record of list) {
            record.inPaging =
              record.type === "attributes" &&
              Boolean(record.target.closest?.("[data-task-paging]"));
            records.push(record);
          }
        };
        const observer = new MutationObserver(note);
        observer.observe(target, {
          childList: true,
          attributes: true,
          characterData: true,
          subtree: true,
        });
        return {
          stop: () => {
            note(observer.takeRecords());
            observer.disconnect();
            return records;
          },
        };
      };
      const hits = (node, selector) =>
        node.nodeType === 1 && (node.matches(selector) || Boolean(node.querySelector(selector)));
      const removedOf = (records, selector) =>
        records.filter((record) => [...record.removedNodes].some((node) => hits(node, selector)))
          .length;
      const addedOf = (records, selector) =>
        records.filter((record) => [...record.addedNodes].some((node) => hits(node, selector)))
          .length;
      const addedText = (records, pattern) =>
        records.filter((record) =>
          [...record.addedNodes].some((node) => pattern.test(node.textContent ?? "")),
        ).length;
      const flips = (records, name) =>
        records.filter((record) => record.inPaging && record.attributeName === name).length;
      // A removed node is out of the document, so what it is is read from its own class, not from where it sat.
      const TOTAL = "span.text-meta.font-medium";
      const HIDDEN = '[data-testid="task-hidden-columns"]';
      const CHIPS =
        '[data-testid="card-verdict"], [data-testid="card-subtasks"], [data-testid="card-parent"]';
      const NOTICES = '[role="alert"], [data-testid="board-read-notes"]';
      const addPaged = () => {
        for (let i = 0; i < 230; i++)
          tasks.push(
            makeTask(
              "task-" + (3000 + i),
              "Flicker ready " + String(i + 1).padStart(3, "0"),
              "repo-0",
              "ready",
            ),
          );
      };
      const dropPaged = () => {
        tasks = tasks.filter((task) => !task.title.startsWith("Flicker ready"));
      };
      const navRow = (id) => root.querySelector('[data-repository-row="' + id + '"]');
      const columnsTop = () =>
        root.querySelector('[data-testid="task-columns"]')?.getBoundingClientRect().top ?? NaN;
      const reads = () => ipcMethods.filter((method) => method === "items.list").length;
      const inColumn = (id, status) =>
        Boolean(
          root.querySelector('[data-task-column="' + status + '"] [data-card-id="' + id + '"]'),
        );
      const copies = (id) => root.querySelectorAll('[data-card-id="' + id + '"]').length;
      try {
        flickerStep = "a: an external burst over unchanged data";
        await wait(() => card("task-1") && root.querySelector(TOTAL));
        await settle(1700);
        const before = reads();
        const burst = churn();
        for (let i = 0; i < 4; i++) {
          await emit("workbench-changed", { sequence: null, source: "external" });
          await nap(300);
        }
        await settle(2200);
        const quiet = burst.stop();
        check(
          "a burst of outside changes that changed nothing re-reads the board and touches no DOM (" +
            (reads() - before) +
            " reads, " +
            quiet.length +
            " mutations)",
          reads() > before && quiet.length === 0,
        );

        flickerStep = "b: one local move";
        interfaceStore.toggleTaskColumn("backlog");
        addPaged();
        failFill = 1_000_000;
        await settle(200);
        await emit("workbench-changed", { sequence: null, source: "external" });
        await wait(
          () =>
            root.querySelector(HIDDEN) &&
            root.querySelector('[data-task-paging="ready"] button') &&
            root.querySelector(TOTAL),
        ).catch(() => {});
        await settle(1700);
        const missing = [
          ["the hidden-column note", HIDDEN],
          ["a Load more button", '[data-task-paging="ready"] button'],
          ["the header total", TOTAL],
        ]
          .filter(([, selector]) => !root.querySelector(selector))
          .map(([name]) => name);
        check(
          "a board with a hidden column, a paged column and a total is on screen before the move (missing: " +
            (missing.join(", ") || "nothing") +
            ")",
          missing.length === 0,
        );
        const move = churn();
        await moveThroughMenu("task-2", "In progress");
        await settle(1500);
        const moved = move.stop();
        check(
          "a card moved to another column is there (" + moved.length + " mutations)",
          inColumn("task-2", "in_progress") && !inColumn("task-2", "review"),
        );
        check(
          "a local move never removes the header total (" + removedOf(moved, TOTAL) + " removals)",
          removedOf(moved, TOTAL) === 0,
        );
        check(
          "a local move never removes and re-adds the hidden-column note (" +
            removedOf(moved, HIDDEN) +
            " removals)",
          removedOf(moved, HIDDEN) === 0,
        );
        check(
          "a local move never disables and re-enables Load more or Load all (" +
            flips(moved, "disabled") +
            " flips)",
          flips(moved, "disabled") === 0,
        );
        check(
          "a local move never flashes an empty state (" +
            addedText(moved, /No tasks (yet|match)/) +
            ")",
          addedText(moved, /No tasks (yet|match)/) === 0,
        );
        await moveThroughMenu("task-2", "Review");
        await settle(800);
        failFill = 0;
        dropPaged();
        interfaceStore.showAllTaskColumns();
        await emit("workbench-changed", { sequence: null, source: "external" });
        await settle(1500);

        flickerStep = "c: busy refusals every other read";
        verdicts.set("task-1", { ok: true, state: "passed", stale: false, record: null });
        parentOf.set("task-10", "task-1");
        await emit("workbench-changed", { sequence: null, source: "external" });
        await wait(
          () =>
            card("task-1")?.querySelector('[data-testid="card-verdict"]') &&
            card("task-1")?.querySelector('[data-testid="card-subtasks"]') &&
            card("task-10")?.querySelector('[data-testid="card-parent"]'),
        );
        await settle(1700);
        const chipsUp = root.querySelectorAll(CHIPS).length;
        check(
          "a verdict chip, a subtask chip and a parent chip are on screen before the refusals (" +
            chipsUp +
            ")",
          chipsUp >= 3,
        );
        const refusals = churn();
        const tops = [columnsTop()],
          cue = [];
        const sampler = setInterval(() => {
          tops.push(columnsTop());
          cue.push(root.querySelector('[data-testid="task-board-paused"]')?.dataset.held);
        }, 80);
        const rounds = [
          ["verifications.board", "items.lineage"],
          null,
          ["items.list"],
          null,
          ["verifications.board", "items.lineage"],
          null,
        ];
        // Each round waits for the read it is about: a refusing round until the store has refused every method it
        // names, a quiet round until a read has landed and the cue is down. Rounds of a fixed length let the reads
        // drift across them: a refusal that fell into the next round climbed the backoff to 6 s and beyond, and a streak
        // of refusals that outlived the busy grace (busyGrace.ts) cleared the chips and raised a banner.
        // The last quiet round holds its read's task-list answers in flight, so the cue is read while the read that
        // clears it has not landed yet, and again once it has.
        let parkedAnswers = 0,
          cueInFlight;
        for (const [index, methods] of rounds.entries()) {
          const since = Date.now(),
            last = index === rounds.length - 1;
          busyFault.methods = new Set(
            methods ?? ["verifications.board", "items.lineage", "items.list"],
          );
          busyFault.failing = methods !== null;
          if (last) listHold.left = 6;
          await emit("workbench-changed", { sequence: null, source: "external" });
          if (methods)
            await wait(
              () =>
                methods.every((method) =>
                  busyFault.calls.some(
                    (call) => call.refused && call.method === method && call.at >= since,
                  ),
                ),
              readBudget,
            ).catch(() => {});
          else if (!last) await wait(() => heldCue() === "false", readBudget).catch(() => {});
          else {
            await wait(() => listHold.parked.length >= 1, readBudget).catch(() => {});
            await settle(200);
            parkedAnswers = listHold.parked.length;
            cueInFlight = heldCue();
            listHold.left = 0;
            listHold.parked.splice(0).forEach((release) => {
              release();
            });
            await wait(() => heldCue() === "false", readBudget).catch(() => {});
          }
        }
        busyFault.failing = false;
        clearInterval(sampler);
        const refused = refusals.stop();
        const refusedBy = (method) =>
          busyFault.calls.filter((call) => call.refused && call.method === method).length;
        check(
          "busy refusals were actually served for the verdicts, the lineage and the task list (" +
            ["verifications.board", "items.lineage", "items.list"]
              .map((method) => method + " " + refusedBy(method))
              .join(", ") +
            ")",
          ["verifications.board", "items.lineage", "items.list"].every(
            (method) => refusedBy(method) >= 1,
          ),
        );
        const cueAfter = heldCue();
        check(
          "while the board holds what it read, a fixed slot in the header says so, and it clears once reads land (" +
            cue.filter((value) => value === "true").length +
            " samples held, then " +
            cueAfter +
            ")",
          cue.includes("true") && cueAfter === "false",
        );
        check(
          "and it stays up while the read that clears it is still in flight (" +
            parkedAnswers +
            " task-list answers held, cue " +
            cueInFlight +
            ")",
          parkedAnswers >= 1 && cueInFlight === "true",
        );
        check(
          "a busy refusal never removes a verdict, subtask or parent chip (" +
            removedOf(refused, CHIPS) +
            " removals)",
          removedOf(refused, CHIPS) === 0,
        );
        check(
          "a busy refusal never inserts a banner or a read-notes list (" +
            addedOf(refused, NOTICES) +
            " insertions)",
          addedOf(refused, NOTICES) === 0,
        );
        const spread = Math.max(...tops) - Math.min(...tops);
        check(
          "and the board does not move under the reader (spread " + spread.toFixed(1) + "px)",
          Number.isFinite(spread) && spread <= 1,
        );
        verdicts.delete("task-1");
        parentOf.delete("task-10");
        busyFault.methods = new Set();
        busyFault.calls.length = 0;
        await emit("workbench-changed", { sequence: null, source: "external" });
        await settle(2500);

        flickerStep = "d: sustained busy refusals";
        busyFault.methods = new Set(["items.list"]);
        busyFault.calls.length = 0;
        busyFault.failing = true;
        await emit("workbench-changed", { sequence: null, source: "external" });
        await nap(10_500);
        const attempts = busyFault.calls.filter((call) => call.archive).map((call) => call.at);
        await wait(() => root.querySelector('[role="alert"]')).catch(() => {});
        busyFault.failing = false;
        const gaps = attempts.slice(1).map((at, i) => at - attempts[i]);
        check(
          "a board refused for 10 s asks again at least three times (" +
            attempts.length +
            " attempts)",
          attempts.length >= 3,
        );
        check(
          "and spaces its asks further apart each time, in at most five attempts (gaps " +
            gaps.join(", ") +
            " ms)",
          attempts.length >= 3 && attempts.length <= 5 && gaps.at(-1) >= gaps[0] * 1.5,
        );
        check(
          "and once the refusal outlasts what it will hold, it says the board could not be read",
          Boolean(root.querySelector('[role="alert"]')),
        );
        busyFault.methods = new Set();
        await emit("workbench-changed", { sequence: null, source: "external" });
        // Four refusals have climbed the backoff to 12 s, so the next read comes that long after the last one.
        await wait(() => !root.querySelector('[role="alert"]'), readBudget).catch(() => {});
        await settle(500);
        check("the next answer that lands clears it", !root.querySelector('[role="alert"]'));

        flickerStep = "e1: an old read answered after a move";
        listHold.left = 6;
        await emit("workbench-changed", { sequence: null, source: "external" });
        await wait(() => listHold.parked.length >= 1);
        await settle(100);
        const heldReads = listHold.parked.length;
        await moveThroughMenu("task-2", "Ready");
        await settle(1200);
        const landing = churn();
        listHold.parked.splice(0).forEach((release) => {
          release();
        });
        await settle(1500);
        const late = landing.stop();
        check(
          "a quiet read was held while the move was made (" + heldReads + " answers)",
          heldReads >= 1,
        );
        check(
          "the moved card is in its new column once the old read answers, and was never drawn in the old one (" +
            copies("task-2") +
            " copies)",
          inColumn("task-2", "ready") &&
            !inColumn("task-2", "review") &&
            copies("task-2") === 1 &&
            addedOf(late, '[data-task-column="review"] [data-card-id="task-2"]') === 0,
        );
        await moveThroughMenu("task-2", "Review");
        await settle(800);

        flickerStep = "e2: a Load more in flight when a card is moved";
        addPaged();
        failFill = 1_000_000;
        await emit("workbench-changed", { sequence: null, source: "external" });
        await wait(() => root.querySelector('[data-task-paging="ready"] button'));
        await settle(1200);
        const more = root.querySelector(
          '[data-task-paging="ready"] button[aria-label="Load more Ready tasks"]',
        );
        check("Load more is on screen for a column the board could not finish", Boolean(more));
        holdPages = true;
        more?.click();
        await settle(300);
        await moveThroughMenu("task-2", "Ready");
        await settle(800);
        const pageLanding = churn();
        heldPages.splice(0).forEach((release) => {
          release();
        });
        holdPages = false;
        await settle(1500);
        const pageLate = pageLanding.stop();
        check(
          "the moved card shows once, in its new column, after the older page lands (" +
            copies("task-2") +
            " copies)",
          inColumn("task-2", "ready") &&
            !inColumn("task-2", "review") &&
            copies("task-2") === 1 &&
            addedOf(pageLate, '[data-task-column="review"] [data-card-id="task-2"]') === 0,
        );
        failFill = 0;
        dropPaged();
        await moveThroughMenu("task-2", "Review");
        await settle(800);

        flickerStep = "f: Load more pressed while the board re-reads after a write";
        addPaged();
        failFill = 1_000_000;
        await emit("workbench-changed", { sequence: null, source: "external" });
        await wait(() =>
          root.querySelector(
            '[data-task-paging="ready"] button[aria-label="Load more Ready tasks"]',
          ),
        );
        await settle(1200);
        listHold.left = 6;
        const pressed = () =>
          root.querySelector(
            '[data-task-paging="ready"] button[aria-label="Load more Ready tasks"]',
          );
        await moveThroughMenu("task-2", "Ready");
        await wait(() => listHold.parked.length >= 1);
        const during = pressed();
        const enabled = Boolean(during) && !during.disabled;
        const readsBefore = cursorReads;
        during?.click();
        await settle(200);
        check(
          "Load more stays enabled while the board re-reads after a write, and is not run until it has",
          enabled && cursorReads === readsBefore,
        );
        check(
          "and once pressed it is disabled, so a second click cannot replace the first (" +
            (pressed()?.disabled ? "disabled" : "enabled") +
            ")",
          pressed()?.disabled === true,
        );
        listHold.parked.splice(0).forEach((release) => {
          release();
        });
        await settle(2500);
        check(
          "and a click made then is not dropped: the page is read once the re-read is over (" +
            (cursorReads - readsBefore) +
            " page reads, a failing fill makes one)",
          cursorReads - readsBefore >= 2,
        );
        failFill = 0;
        dropPaged();
        await moveThroughMenu("task-2", "Review");
        await settle(800);

        flickerStep = "g: one refused card read, then a quiet store";
        for (const which of ["verifications.board", "items.lineage"]) {
          verdicts.set("task-1", { ok: true, state: "passed", stale: false, record: null });
          parentOf.set("task-10", "task-1");
          await emit("workbench-changed", { sequence: null, source: "external" });
          await wait(
            () =>
              card("task-1")?.querySelector('[data-testid="card-verdict"]')?.dataset.state ===
                "passed" && card("task-1")?.querySelector('[data-testid="card-subtasks"]'),
          );
          await settle(1700);
          // What the store now says differs from what is on screen, so a read that landed would show.
          verdicts.set("task-1", { ok: true, state: "failed", stale: false, record: null });
          parentOf.set("task-11", "task-1");
          busyFault.methods = new Set([which]);
          busyFault.budget = 1;
          busyFault.calls.length = 0;
          const readsBefore = which === "items.lineage" ? lineageReads.length : verdictReads.length;
          await emit("workbench-changed", { sequence: null, source: "external" });
          // No further events: the board must come back for it on its own, within a bound.
          await nap(9_000);
          const again =
            (which === "items.lineage" ? lineageReads.length : verdictReads.length) - readsBefore;
          const chip = card("task-1")?.querySelector('[data-testid="card-verdict"]')?.dataset.state;
          const subtasks =
            card("task-1")?.querySelector('[data-testid="card-subtasks"]')?.textContent ?? "";
          const held = root.querySelector('[data-testid="task-board-paused"]')?.dataset.held;
          const noted = Boolean(
            root.querySelector(
              '[data-testid="board-verdicts-error"], [data-testid="board-lineage-error"]',
            ),
          );
          check(
            "a card read refused once (" +
              which +
              ") is asked for again without another change, and the chips follow it (" +
              again +
              " reads, verdict " +
              chip +
              ", subtasks " +
              subtasks.trim() +
              ", paused " +
              held +
              ")",
            busyFault.calls.some((call) => call.refused) &&
              again >= 1 &&
              held !== "true" &&
              !noted &&
              chip === "failed" &&
              /\b0 ?\/ ?2|0 of 2|\b2\b/.test(subtasks),
          );
          busyFault.methods = new Set();
          busyFault.budget = 0;
          verdicts.delete("task-1");
          parentOf.delete("task-10");
          parentOf.delete("task-11");
          await emit("workbench-changed", { sequence: null, source: "external" });
          await settle(2200);
        }

        flickerStep = "h: Refresh pressed during a Load all and during a re-read";
        addPaged();
        failFill = 1_000_000;
        await emit("workbench-changed", { sequence: null, source: "external" });
        await wait(() =>
          root.querySelector(
            '[data-task-paging="ready"] button[aria-label="Load all Ready tasks"]',
          ),
        );
        await settle(1200);
        failFill = 0;
        holdPages = true;
        const refresh = () => root.querySelector('header [aria-label="Refresh"]');
        root
          .querySelector('[data-task-paging="ready"] button[aria-label="Load all Ready tasks"]')
          .click();
        await settle(300);
        const refreshable = !refresh().disabled;
        refresh().click();
        await settle(300);
        heldPages.splice(0).forEach((release) => {
          release();
        });
        holdPages = false;
        await settle(3000);
        const readyIds = [
          ...root.querySelectorAll('[data-task-column="ready"] [data-task-card]'),
        ].map((el) => el.dataset.cardId);
        const readyNow = tasks.filter((task) => task.status === "ready").length;
        check(
          "Refresh can be pressed during a Load all, and the column ends whole, once each, with nothing left busy (" +
            readyIds.length +
            " of " +
            readyNow +
            ", Refresh " +
            (refresh().disabled ? "disabled" : "enabled") +
            ")",
          refreshable &&
            readyIds.length === readyNow &&
            new Set(readyIds).size === readyIds.length &&
            !refresh().disabled &&
            root.querySelector('[data-testid="task-columns"]')?.getAttribute("aria-busy") !==
              "true",
        );
        dropPaged();
        failFill = 0;
        await emit("workbench-changed", { sequence: null, source: "external" });
        await settle(1500);
        // During the re-read a write started: Refresh pressed then must not let the older answer win.
        listHold.left = 6;
        await moveThroughMenu("task-2", "Ready");
        await wait(() => listHold.parked.length >= 1);
        const refreshableThen = !refresh().disabled;
        refresh().click();
        await settle(800);
        listHold.parked.splice(0).forEach((release) => {
          release();
        });
        listHold.left = 0;
        await settle(2000);
        check(
          "Refresh pressed during a re-read after a write shows the moved card once, in its new column, and ends idle (" +
            copies("task-2") +
            " copies)",
          refreshableThen &&
            inColumn("task-2", "ready") &&
            !inColumn("task-2", "review") &&
            copies("task-2") === 1 &&
            !refresh().disabled,
        );
        await moveThroughMenu("task-2", "Review");
        await settle(800);

        flickerStep = "e3: a scope change during the debounce";
        listHold.left = 6;
        await emit("workbench-changed", { sequence: null, source: "external" });
        await wait(() => listHold.parked.length >= 1);
        navRow("repo-1").querySelector("button").click();
        await nap(60);
        const scoped = churn();
        listHold.parked.splice(0).forEach((release) => {
          release();
        });
        await emit("workbench-changed", { sequence: null, source: "external" });
        await wait(() => card("task-3") && !card("task-1"));
        await settle(1200);
        const afterScope = scoped.stop();
        check(
          "an answer read for the old scope never draws its cards on the new one (" +
            addedOf(afterScope, '[data-card-id="task-1"]') +
            " drawn)",
          !card("task-1") && addedOf(afterScope, '[data-card-id="task-1"]') === 0,
        );
        button("All", root.querySelector('nav[aria-label="Task scopes"]')).click();
        await wait(() => card("task-1"));
        await settle(800);
      } catch (error) {
        check(
          "the flicker checks ran to the end (" + error.message + " at " + flickerStep + ")",
          false,
        );
      } finally {
        busyFault.failing = false;
        busyFault.methods = new Set();
        failFill = 0;
        holdPages = false;
        listHold.left = 0;
        dropPaged();
        listHold.parked.splice(0).forEach((release) => {
          release();
        });
        heldPages.splice(0).forEach((release) => {
          release();
        });
        verdicts.delete("task-1");
        parentOf.delete("task-10");
        interfaceStore.showAllTaskColumns();
      }
    }

    // ---- The header lays its tools out in two deliberate rows -------------
    // Thirteen controls in one right-aligned strip were wider than the bar,
    // so they wrapped under a near-empty title row, at four different
    // heights (24, 26, 28 and 34px). The title row keeps search, Inbox,
    // Archive, Refresh and New task; the toolbar row holds the layout and
    // view controls on the left and Manvi's tools on the right. Every control
    // sits on its row's centre line and none is taller than 28px.
    {
      const header = root.querySelector(
        '[data-testid="task-board"] .board-main > header[data-page-header]',
      );
      const actionsRow = header?.querySelector(":scope > .gp-header-actions");
      const toolbar = header?.querySelector(":scope > [data-page-header-toolbar]");
      const named = (row, label) => Boolean(row && button(label, row));
      check(
        "the title row holds search, Inbox, Archive, Refresh and New task",
        Boolean(actionsRow?.querySelector("#task-search")) &&
          ["Inbox", "Archive", "Refresh", "New task"].every((label) => named(actionsRow, label)),
      );
      check(
        "the toolbar row is inside the header and holds the layout, view and Manvi tools",
        ["Board", "List", "Filters", "Suggest next", "Organize"].every((label) =>
          named(toolbar, label),
        ) && Boolean(toolbar?.querySelector("[data-task-views-toggle]")),
      );
      const controlsIn = (row) =>
        row
          ? [...row.querySelectorAll("button, .gp-segmented")].filter(
              (el) => el.getClientRects().length && !el.parentElement.closest(".gp-segmented"),
            )
          : [];
      const geometry = (row) =>
        controlsIn(row).map((el) => {
          const box = el.getBoundingClientRect();
          return {
            label: el.getAttribute("aria-label") ?? el.textContent.trim(),
            height: box.height,
            centre: box.top + box.height / 2,
          };
        });
      const level = (rows) => {
        const centres = rows.map((row) => row.centre);
        return (
          rows.length > 0 &&
          Math.max(...centres) - Math.min(...centres) <= 2 &&
          rows.every((row) => row.height <= 28)
        );
      };
      const top = geometry(actionsRow),
        bottom = geometry(toolbar);
      check(
        `every header control is at most 28px and on its row's centre line (title row: ${top.map((row) => `${row.label} ${Math.round(row.height)}`).join(", ")}; toolbar: ${bottom.map((row) => `${row.label} ${Math.round(row.height)}`).join(", ")})`,
        level(top) && level(bottom),
      );
    }

    // ---- The drag preview sits under the pointer ----------------------------
    // The board lives in a `.gp-pane`, whose `contain: layout paint` is the
    // containing block of any `position: fixed` inside it. A ghost rendered
    // there was offset by the pane's own origin, so it trailed the pointer by
    // the header's height. Every drag here is cancelled, never dropped, so the
    // board the later blocks read is the one they expect.
    {
      const ghost = () => document.querySelector('[data-testid="task-drag-ghost"]');
      const pointer = (target, type, x, y, extra = {}) =>
        target.dispatchEvent(
          new PointerEvent(type, {
            bubbles: true,
            cancelable: true,
            composed: true,
            pointerId: 1,
            pointerType: "mouse",
            isPrimary: true,
            button: 0,
            buttons: type === "pointerup" ? 0 : 1,
            clientX: x,
            clientY: y,
            ...extra,
          }),
        );
      const grabbed = card("task-1");
      const box = grabbed.getBoundingClientRect();
      const grab = { x: Math.round(box.width * 0.8), y: Math.round(box.height * 0.6) };
      const start = { x: box.left + grab.x, y: box.top + grab.y };
      const at = { x: start.x + 37, y: start.y + 23 };
      const beginDrag = async () => {
        pointer(card("task-1"), "pointerdown", start.x, start.y);
        pointer(card("task-1"), "pointermove", at.x, at.y);
        await settle();
      };
      const writesBefore = writes.length;

      await beginDrag();
      const shown = ghost()?.getBoundingClientRect();
      check("dragging a card shows its preview", Boolean(shown));
      check(
        "the drag preview is portaled out of the contained pane",
        ghost()?.parentElement === document.body,
      );
      check(
        "the drag preview sits under the pointer",
        Boolean(shown) &&
          at.x >= shown.left &&
          at.x <= shown.right &&
          at.y >= shown.top &&
          at.y <= shown.bottom,
      );
      check(
        "the drag preview keeps the point the card was grabbed by",
        Boolean(shown) &&
          Math.abs(at.x - shown.left - grab.x) <= 1 &&
          Math.abs(at.y - shown.top - grab.y) <= 1,
      );
      check(
        "the drag preview is the card's own width",
        Boolean(shown) && Math.abs(shown.width - box.width) <= 1,
      );
      // A second finger or pen must not take over a drag the first one owns.
      pointer(card("task-1"), "pointerdown", start.x + 200, start.y, {
        pointerId: 7,
        pointerType: "touch",
        isPrimary: false,
      });
      pointer(card("task-1"), "pointermove", 5, 5, {
        pointerId: 7,
        pointerType: "touch",
        isPrimary: false,
      });
      pointer(card("task-1"), "pointerup", 5, 5, {
        pointerId: 7,
        pointerType: "touch",
        isPrimary: false,
      });
      await settle();
      const still = ghost()?.getBoundingClientRect();
      check(
        "another pointer cannot steal, move or end a drag in progress",
        Boolean(still) &&
          Math.abs(still.left - shown.left) <= 1 &&
          Math.abs(still.top - shown.top) <= 1,
      );

      // The drop target is measured once per frame, not once per pointer event.
      {
        const realFromPoint = document.elementFromPoint.bind(document);
        let probes = 0;
        document.elementFromPoint = (x, y) => {
          probes++;
          return realFromPoint(x, y);
        };
        try {
          for (let i = 0; i < 200; i++)
            pointer(card("task-1"), "pointermove", at.x + (i % 7), at.y + (i % 5));
          check("200 pointermoves in one frame measure the drop target at most once", probes <= 1);
          await settle();
          check("the drop target is measured again once the frame runs", probes >= 1);
        } finally {
          document.elementFromPoint = realFromPoint;
        }
      }
      document.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
      );
      await settle();
      check("Escape cancels a drag", !ghost());
      pointer(document.body, "pointerup", at.x, at.y);
      await settle();
      check(
        "a cancelled drag writes nothing when the pointer is released",
        writes.length === writesBefore,
      );

      // The captured card can leave the DOM mid-drag (a refresh, another agent
      // moving it), and then the release lands elsewhere. It must still end.
      await beginDrag();
      pointer(document.body, "pointerup", at.x, at.y);
      await settle();
      check("a release away from the card still ends the drag", !ghost());

      await beginDrag();
      card("task-1").dispatchEvent(
        new PointerEvent("lostpointercapture", { bubbles: true, pointerId: 1 }),
      );
      await settle();
      check("losing pointer capture ends the drag", !ghost());

      await beginDrag();
      window.dispatchEvent(new Event("blur"));
      await settle();
      check("leaving the window ends the drag", !ghost());
      pointer(document.body, "pointerup", at.x, at.y);
      await settle();
      check("drags that never dropped wrote nothing", writes.length === writesBefore);

      // A backgrounded window runs no animation frames (WKWebView suspends
      // them while hidden). The click a drop swallows used to be released by
      // the next frame, so in a hidden window every later card click was
      // swallowed too and no task would open. Frames are withheld only while
      // the release is handled, the moment the board arms its guard.
      await beginDrag();
      const frame = window.requestAnimationFrame;
      window.requestAnimationFrame = () => 0;
      try {
        pointer(document.body, "pointerup", at.x, at.y);
      } finally {
        window.requestAnimationFrame = frame;
      }
      await settle(100);
      card("task-1").click();
      let opened = false;
      for (let i = 0; i < 30 && !opened; i++) {
        opened = Boolean(editor());
        if (!opened) await settle(100);
      }
      check("a card click after a drop opens the task even when the window runs no frames", opened);
      if (editor()) await click("Close task details");
      await wait(() => !editor());
      // A press left over from any of the above would turn the next click into a drag.
      await settle(50);
    }

    // These assertions exercise the pre-fix defects through production components.
    await click("GitPulse fixture");
    await settle(400);
    check(
      "repository prop changes reload the board scope",
      !card("task-3") && Boolean(card("task-1")),
    );
    await click("Manvi fixture");
    await settle(400);
    check(
      "switching repository tabs replaces prior task cards",
      Boolean(card("task-3")) && !card("task-1"),
    );
    check(
      "each board load reads verdicts in one batch of at most 256 distinct ids",
      verdictReads.length > 0 &&
        verdictReads.every(
          (ids) => ids.length > 0 && ids.length <= 256 && new Set(ids).size === ids.length,
        ),
    );
    check(
      "a card nobody has verified shows no verdict chip",
      root.querySelectorAll('[data-testid="card-verdict"]').length === 0,
    );
    check(
      "each board load reads lineage in one batch of at most 256 distinct ids",
      lineageReads.length > 0 &&
        lineageReads.every(
          (ids) => ids.length > 0 && ids.length <= 256 && new Set(ids).size === ids.length,
        ),
    );
    check(
      "a card in no task tree shows neither a parent nor a subtask count",
      root.querySelectorAll('[data-testid="card-parent"], [data-testid="card-subtasks"]').length ===
        0,
    );
    verdicts.set("task-1", { ok: true, state: "passed", stale: false, record: null });
    // task-1 holds three subtasks, one of them Done (and archived, which is still Done).
    parentOf.set("task-2", "task-1");
    parentOf.set("task-3", "task-1");
    parentOf.set("task-100", "task-1");
    await click("Global fixture");
    await settle(400);
    check(
      "a verified card shows its verdict on the card",
      card("task-1")?.querySelector('[data-testid="card-verdict"]')?.dataset.state === "passed",
    );
    {
      const progress = card("task-1")?.querySelector('[data-testid="card-subtasks"]');
      check(
        "a parent card says how many of its subtasks are done",
        progress?.textContent.trim() === "1 of 3 subtasks done" &&
          progress.dataset.done === "1" &&
          progress.dataset.total === "3",
      );
      const parentMark = card("task-2")?.querySelector('[data-testid="card-parent"]');
      check(
        "a subtask card names its parent",
        parentMark?.dataset.parentId === "task-1" &&
          parentMark.textContent.includes("Keep repository tasks in sync"),
      );
      check(
        "a card with no subtasks and no parent shows neither mark",
        !card("task-10")?.querySelector(
          '[data-testid="card-parent"], [data-testid="card-subtasks"]',
        ),
      );
      check(
        "a subtask without subtasks of its own shows no subtask count",
        !card("task-2")?.querySelector('[data-testid="card-subtasks"]'),
      );
      check(
        "a read that worked shows no lineage error",
        !root.querySelector('[data-testid="board-lineage-error"]'),
      );
      // A lineage read that fails is said, and no card then claims a count it did not read.
      failLineage = true;
      await click("Manvi fixture");
      await settle(400);
      await click("Global fixture");
      await settle(400);
      check(
        "a failed lineage read says so on the board",
        Boolean(root.querySelector('[data-testid="board-lineage-error"]')),
      );
      check(
        "a failed lineage read leaves every card unknown, not at 0 of 0",
        root.querySelectorAll('[data-testid="card-parent"], [data-testid="card-subtasks"]')
          .length === 0,
      );
      failLineage = false;
      await click("Manvi fixture");
      await settle(400);
      await click("Global fixture");
      await settle(400);
      check(
        "the next lineage read that works clears the error and restores the marks",
        !root.querySelector('[data-testid="board-lineage-error"]') &&
          card("task-1")?.querySelector('[data-testid="card-subtasks"]')?.textContent.trim() ===
            "1 of 3 subtasks done",
      );
    }
    card("task-1").click();
    await wait(editor);
    await wait(() => editor().querySelector('[data-testid="verification-chip"]'));
    check(
      "the task sheet shows the verdict, a Verify action and the refine action",
      editor().querySelector('[data-testid="verification-chip"]').dataset.state === "passed" &&
        Boolean(editor().querySelector('[data-testid="task-verify"]')) &&
        Boolean(editor().querySelector('[data-testid="task-refine-ask"]')),
    );
    // Post verify result: off until the repository opted in, and it asks first.
    const postButton = () => editor().querySelector('[data-testid="task-verify-post"]');
    check(
      "Post verify result is disabled while the repository has not opted in",
      Boolean(postButton()) && postButton().disabled === true && verifyPosts.length === 0,
    );
    // The sheet posts for the repository tab the person has open.
    await click("Close task details");
    await settle();
    await repoStore.openRepo("/fixture/GitPulse", { activate: true });
    card("task-1").click();
    await wait(editor);
    const optInSwitch = () => editor().querySelector("#task-verify-opt-in");
    const commentSwitch = () => editor().querySelector("#task-verify-comment");
    await wait(() => optInSwitch() && optInSwitch().disabled === false);
    check(
      "Post verify result stays disabled until opted in while the opt-in switch is offered",
      postButton().disabled === true && !commentSwitch(),
    );
    optInSwitch().click();
    await wait(() => postButton() && postButton().disabled === false);
    check(
      "Post verify result is enabled once the repository opted in via the switch",
      verifySaveCalls.length === 1 &&
        verifySaveCalls[0].repoPath === "/fixture/GitPulse" &&
        verifySaveCalls[0].enabled === true &&
        postButton().disabled === false,
    );
    postButton().click();
    await settle();
    const postPrompt = [...document.querySelectorAll('[role="dialog"]')].find(
      (node) => node.getAttribute("aria-label") === "Post verify result?",
    );
    check(
      "posting asks for confirmation and sends nothing before the answer",
      Boolean(postPrompt) && verifyPosts.length === 0,
    );
    button("Cancel", postPrompt)?.click();
    await settle();
    check("cancelling the confirmation posts nothing", verifyPosts.length === 0);
    postButton().click();
    await settle();
    button(
      "Post to GitHub",
      [...document.querySelectorAll('[role="dialog"]')].find(
        (node) => node.getAttribute("aria-label") === "Post verify result?",
      ),
    )?.click();
    await settle(100);
    check(
      "confirming posts that task once, not as a dry run and without commenting by default",
      verifyPosts.length === 1 &&
        verifyPosts[0].taskId === "task-1" &&
        verifyPosts[0].dryRun === false &&
        verifyPosts[0].comment === false,
    );
    commentSwitch().click();
    await settle();
    postButton().click();
    await settle();
    const commentPrompt = [...document.querySelectorAll('[role="dialog"]')].find(
      (node) => node.getAttribute("aria-label") === "Post verify result?",
    );
    check(
      "confirming with PR comments enabled names open pull requests before sending",
      Boolean(commentPrompt) && /open pull requests/.test(commentPrompt.textContent),
    );
    button("Post to GitHub", commentPrompt)?.click();
    await settle(100);
    check(
      "confirming with PR comments enabled sends comment: true",
      verifyPosts.length === 2 &&
        verifyPosts[1].taskId === "task-1" &&
        verifyPosts[1].dryRun === false &&
        verifyPosts[1].comment === true,
    );
    await repoStore.removeRepo("/fixture/GitPulse");
    await settle();
    check(
      "closing the repository tab clears the posted notice from the task sheet",
      !editor().querySelector('[data-testid="task-verify-posted"]'),
    );
    await repoStore.openRepo("/fixture/GitPulse", { activate: true });
    await wait(() => optInSwitch() && optInSwitch().disabled === false);
    check(
      "switching repositories resets the pull-request comment toggle to off",
      Boolean(commentSwitch()) && commentSwitch().getAttribute("aria-checked") === "false",
    );
    optInSwitch().click();
    await wait(() => postButton() && postButton().disabled === true);
    check(
      "toggling opt-in back off disables Post verify result and hides comment toggle",
      postButton().disabled === true && !commentSwitch() && verifyOptIn === false,
    );
    await repoStore.removeRepo("/fixture/GitPulse");
    verdicts.delete("task-1");
    parentOf.clear();
    const title = field("Title");
    await change(title, "Unsaved task title");
    confirmations = 0;
    confirmAnswer = false;
    await click("New workspace");
    check(
      "opening a workspace cannot silently discard a task draft",
      Boolean(editor()) && field("Title")?.value === "Unsaved task title" && confirmations === 1,
    );
    confirmAnswer = true;
    if (editor()) await click("Close task details");
    // Continue even when the pre-fix workspace action incorrectly replaced the sheet.
    const workspaceClose = root.querySelector('[aria-label="Close workspace details"]');
    workspaceClose?.click();
    await settle();
    card("task-1").click();
    await wait(editor);
    holdSave = true;
    await change(field("Title"), "Saved task title");
    await click("Save task");
    check(
      "task close is disabled while its save is in flight",
      button("Close task details").disabled,
    );
    holdSave = false;
    releaseSave();
    await wait(() => !button("Save task")?.disabled);
    await click("Close task details");
    const ready = root.querySelector('[data-task-column="ready"]');
    await wait(() => ready.querySelectorAll("[data-task-card]").length === 32);
    check(
      "the board reads a column past its first page on its own, keeping the cards it had",
      ready.querySelectorAll("[data-task-card]").length === 32 &&
        Boolean(card("task-10")) &&
        !button("Load more Ready tasks", ready) &&
        !ready.querySelector("[data-task-paging]"),
    );
    await click("New workspace");
    await change(root.querySelector(".workspace-editor input"), "Unsaved workspace");
    confirmations = 0;
    confirmAnswer = false;
    await click("New task");
    check(
      "opening a task preserves unsaved workspace edits",
      Boolean(root.querySelector(".workspace-editor")) && confirmations === 1,
    );
    confirmAnswer = true;
    if (editor()) await click("Close task details");
    button("Close workspace settings")?.click();
    await settle();
    confirmations = 0;
    confirmAnswer = false;
    card("task-2").focus();
    card("task-2").click();
    await wait(editor);
    check("opening the sheet focuses its title", document.activeElement === field("Title"));
    check(
      "type offers all supported task kinds and permits custom names",
      field("Type") instanceof HTMLSelectElement &&
        field("Type").options.length === 8 &&
        [...field("Type").options].some((option) => option.value === "__custom__"),
    );
    // Repositories lead the sheet. A task cannot be saved without one, and
    // this used to be the last control on the pane, below the criteria box.
    // Collapsing the row list into a dropdown is only an improvement if the
    // closed control still answers what the list answered. Its label is
    // `summaryLine`, the same sentence the inline summary carried.
    check(
      "the repository control is on the pane and already says what is linked",
      Boolean(repoToggle()) &&
        repoToggle().getClientRects().length > 0 &&
        !repoToggle().closest("details") &&
        repoToggle().getAttribute("aria-expanded") === "false" &&
        repoSummaryText().includes("primary GitPulse"),
    );
    check(
      "the repository control comes before the title on the pane",
      Boolean(repoToggle()) &&
        repoToggle().compareDocumentPosition(field("Title")) & Node.DOCUMENT_POSITION_FOLLOWING,
    );
    // A saved task used to open on the compose surface labelled "Quick add":
    // notes, engine picker, and an accepted suggestion filled the viewport
    // while title sat below the fold. Title first, model last and folded.
    check(
      "a saved task leads with the title, not a compose surface",
      onScreen(field("Title")) &&
        fitsViewport(field("Title")) &&
        Boolean(editorSection("title")) &&
        Boolean(editorSection("assist")) &&
        (editorSection("title").compareDocumentPosition(editorSection("assist")) &
          Node.DOCUMENT_POSITION_FOLLOWING) !==
          0 &&
        Boolean(assistBody()?.hidden) &&
        !onScreen(editor().querySelector(".notes-label textarea")) &&
        !(
          editor().querySelector("h3") &&
          [...editor().querySelectorAll("h3")].some((h) => /quick add/i.test(h.textContent))
        ),
    );
    check(
      "a saved task folds the model until the reader asks",
      Boolean(assistToggle()) &&
        assistToggle().getAttribute("aria-expanded") === "false" &&
        assistToggle().textContent.trim() === "Show",
    );
    const titleTop = field("Title").getBoundingClientRect().top;
    assistToggle().click();
    await settle();
    check(
      "showing the assist on a saved task does not move the title below it",
      onScreen(field("Title")) &&
        Math.abs(field("Title").getBoundingClientRect().top - titleTop) <= 1 &&
        !assistBody()?.hidden &&
        assistToggle().getAttribute("aria-expanded") === "true" &&
        onScreen(editor().querySelector(".notes-label textarea")) &&
        (editorSection("title").compareDocumentPosition(editorSection("assist")) &
          Node.DOCUMENT_POSITION_FOLLOWING) !==
          0,
    );
    assistToggle().click();
    await settle();
    check(
      "hiding the assist again leaves the title on screen",
      Boolean(assistBody()?.hidden) &&
        onScreen(field("Title")) &&
        assistToggle().getAttribute("aria-expanded") === "false",
    );
    await openRepoPicker();
    const primaryRadio = () =>
      [...(repoPopup()?.querySelectorAll('input[type="radio"]') ?? [])].find((el) => el.checked);
    check(
      "linking and the primary choice are one control, not two that can disagree",
      Boolean(primaryRadio()) &&
        Boolean(
          primaryRadio().closest(".repo-row")?.querySelector('input[type="checkbox"]')?.checked,
        ) &&
        repoSummaryText().includes("primary GitPulse") &&
        !editor().textContent.includes("Linked repositories"),
    );
    // Collapsing the list into a dropdown costs nothing only if the closed
    // trigger still names every link and marks the primary among them, with
    // the summary sentence kept on screen for what chips cannot say.
    {
      const picker = editor().querySelector("[data-task-repo-picker]");
      const chips = [...picker.querySelectorAll(".repo-trigger .repo-chip")];
      const primaries = chips.filter((chip) => chip.classList.contains("is-primary"));
      check(
        "the closed trigger names each linked repository and stars the primary",
        chips
          .map((chip) => chip.textContent.trim())
          .sort()
          .join() === "GitPulse,Manvi" &&
          primaries.length === 1 &&
          primaries[0].textContent.trim() === "GitPulse" &&
          Boolean(primaries[0].querySelector("svg")) &&
          !chips.find((chip) => !chip.classList.contains("is-primary"))?.querySelector("svg") &&
          picker
            .querySelector('[data-testid="task-repo-summary-line"]')
            ?.textContent.includes("primary GitPulse") &&
          !picker.querySelector(".repo-trigger-label"),
      );
    }
    // Tab inside the popup moves focus; Tab off its last control closes it
    // rather than leaving a floating panel behind the reader's focus.
    {
      const focusables = () => [
        ...(repoPopup()?.querySelectorAll("input:not(:disabled), button:not(:disabled)") ?? []),
      ];
      const tab = (el, shiftKey = false) => {
        if (!el) return;
        el.focus();
        el.dispatchEvent(
          new KeyboardEvent("keydown", { key: "Tab", shiftKey, bubbles: true, cancelable: true }),
        );
      };
      tab(focusables()[0]);
      await settle(60);
      const stayed = Boolean(repoPopup());
      tab(focusables().at(-1));
      await settle(60);
      await untilGone(repoPopup);
      check(
        "Tab within the repository dropdown keeps it open; Tab off its last control closes it",
        stayed && !repoPopup() && Boolean(editor()),
      );
      await openRepoPicker();
      tab(focusables()[0], true);
      await settle(60);
      await untilGone(repoPopup);
      check(
        "Shift+Tab off the dropdown's first control closes it too",
        !repoPopup() && Boolean(editor()),
      );
      await openRepoPicker();
    }
    // A popover inside `.sheet-body` would be clipped by the scroller it is
    // trying to escape, so it is portaled — and then clamped into the viewport.
    const popupRect = () => repoPopup()?.getBoundingClientRect();
    check(
      "the repository dropdown escapes the sheet's own clip, and fits the viewport",
      Boolean(repoPopup()) &&
        !editor().contains(repoPopup()) &&
        popupRect().width > 0 &&
        popupRect().right <= innerWidth + 1 &&
        popupRect().bottom <= innerHeight + 1 &&
        popupRect().left >= -1,
    );
    // The sheet also closes on Escape. One Escape must dismiss one thing.
    repoPopup()?.querySelector("input")?.focus();
    document.activeElement?.dispatchEvent(
      new KeyboardEvent("keydown", { key: "Escape", bubbles: true }),
    );
    await settle(80);
    await untilGone(repoPopup);
    check(
      "Escape in the repository dropdown closes the dropdown, not the task",
      !repoPopup() && Boolean(editor()) && document.activeElement === repoToggle(),
    );
    // The anchor scrolling away must not leave the popover behind it. Guarded
    // throughout: if the Escape above closed the whole sheet instead of the
    // dropdown, `editor()` is null here, and an unguarded probe would throw
    // and hide every check after it behind one stack trace.
    if (!editor()) {
      card("task-2").click();
      await wait(editor);
    }
    await openRepoPicker();
    editor()?.querySelector(".sheet-body")?.dispatchEvent(new Event("scroll"));
    await settle(80);
    await untilGone(repoPopup);
    check(
      "scrolling the sheet dismisses the repository dropdown instead of leaving it floating",
      Boolean(editor()) && !repoPopup() && repoToggle()?.getAttribute("aria-expanded") === "false",
    );
    const paneTab = (id) => editor()?.querySelector(`[data-sheet-tab="${id}"]`);
    check(
      "a saved task opens on Task and draws exactly one pane",
      [...editor().querySelectorAll("[data-sheet-tab]")]
        .map((tab) => tab.getAttribute("data-sheet-tab"))
        .join(",") === "task,agent" &&
        paneTab("task").getAttribute("aria-selected") === "true" &&
        [...editor().querySelectorAll(".pane")].filter(onScreen).length === 1,
    );
    // This check used to assert the opposite for the assist: it lived behind
    // its own tab while the suggestions it produced were drawn on this one, so
    // the reader pressed a button on one pane and read the result on another.
    // Both halves are asserted, because "on screen" alone would pass for a
    // layout that had simply stopped hiding everything.
    check(
      "the assist writes where the reader is, and only the agent panel is a separate pane",
      Boolean(editor().querySelector('[aria-label="Manvi task assist"]')) &&
        Boolean(editorSection("assist")) &&
        !onScreen(editor().querySelector('[aria-label="Task agent runs"]')),
    );
    // Schedule and labels are on this pane too, beside the description rather
    // than behind a second tab.
    check(
      "the merged pane carries schedule and labels beside the task text",
      onScreen(field("Title")) &&
        onScreen(field("Owner")) &&
        onScreen(dueTrigger()) &&
        onScreen(field("Labels")),
    );
    paneTab("task").focus();
    paneTab("task").dispatchEvent(
      new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true }),
    );
    await settle();
    check(
      "arrow keys move the sheet's tab strip and the focus with it",
      paneTab("agent").getAttribute("aria-selected") === "true" &&
        document.activeElement === paneTab("agent") &&
        onScreen(editor().querySelector('[data-testid="task-handoff-form"]')),
    );
    check(
      "the agent pane offers the same handoff form the board sheet uses",
      onScreen(editor().querySelector('[data-testid="task-handoff-form"]')),
    );
    paneTab("task").click();
    await settle();
    // History was a collapsed `<details>` whose rows carried no time, above a
    // review that was suppressed whenever a ready suggestion was showing
    // beside the fields — so changing the selection could do nothing visible.
    const historyPicker = () => editor().querySelector('[data-testid="task-assist-history"]');
    check(
      "the suggestion picker is on screen the moment the assist is, and is a real picker",
      Boolean(editor().querySelector(".manvi-assist")) &&
        Boolean(historyPicker()) &&
        historyPicker() instanceof HTMLSelectElement &&
        !editor().querySelector(".history-drawer"),
    );
    check(
      "merged Manvi section has no model input",
      Boolean(editor().querySelector('.manvi-assist [data-testid="manvi-change-model"]')) &&
        ![...editor().querySelectorAll(".manvi-assist label")].some(
          (label) => label.firstChild?.textContent.trim() === "Model",
        ),
    );
    editor().querySelector(".sheet-body").scrollTop = 900;
    await settle();
    const saveRect = button("Save task").getBoundingClientRect();
    check(
      "save remains visible while the sheet scrolls",
      saveRect.top >= 0 && saveRect.bottom < innerHeight,
    );
    await click("Close task details");
    check("a clean task closes without a discard prompt", !editor() && confirmations === 0);
    check("closing restores focus to the task card", document.activeElement === card("task-2"));

    card("task-1").click();
    await wait(editor);
    card("task-2").click();
    await wait(() => root.querySelectorAll('[aria-label="Open tasks"] [role="tab"]').length === 2);
    check(
      "opening a second task keeps both in the tab strip",
      root.querySelectorAll('[aria-label="Open tasks"] [role="tab"]').length === 2 &&
        Boolean(card("task-1")?.hasAttribute("data-open-task")) &&
        Boolean(card("task-2")?.hasAttribute("data-open-task")),
    );
    const activeTab = [...root.querySelectorAll('[aria-label="Open tasks"] [role="tab"]')].find(
      (tab) => tab.getAttribute("aria-selected") === "true",
    );
    activeTab?.parentElement?.querySelector('[data-testid="task-tab-close"]')?.click();
    await wait(() => field("Title")?.value === "Saved task title");
    check(
      "closing the active tab activates its neighbor",
      Boolean(editor()) && field("Title")?.value === "Saved task title",
    );
    root.querySelector('[aria-label="Open tasks"] [data-testid="task-tab-close"]')?.click();
    await wait(() => !editor());
    check(
      "closing the last open task removes the editor",
      !editor() && !root.querySelector('[aria-label="Open tasks"]'),
    );

    // Add-repository lives on the left-rail plus, not the task sheet. The
    // pre-fix menu was a 260px absolute panel inside the 188px navigator
    // scroller: opening it grew the sidebar and cropped the rows. These
    // checks would have failed that geometry. They mutate the catalog, so
    // they restore it before any later picker assertion sees the extras.
    {
      const nav = () => root.querySelector(".navigator");
      const longName = `very-long-repo-name-${"x".repeat(180)}`;
      const longPath = `/fixture/${"deep/".repeat(40)}hostile-repo`;
      const extras = [
        {
          id: "repo-stress-long",
          name: longName,
          revision: 1,
          updated_at: 1,
          identity_key: `local:${longPath}/.git`,
          remote_url: null,
        },
        ...Array.from({ length: 47 }, (_, i) => ({
          id: `repo-stress-${i}`,
          name: `Stress ${String(i).padStart(2, "0")}`,
          revision: 1,
          updated_at: 1,
          identity_key: `local:/fixture/stress-${i}/.git`,
          remote_url: null,
        })),
      ];
      const dropExtras = () => {
        for (let i = repos.length - 1; i >= 0; i--)
          if (String(repos[i].id).startsWith("repo-stress")) repos.splice(i, 1);
      };
      try {
        await click("Global fixture");
        await wait(() => Boolean(workspaceTab("Fresh space")) && Boolean(addRepoTrigger()));
        const fresh = workspaceTab("Fresh space");
        fresh.click();
        await wait(
          () =>
            fresh.getAttribute("aria-pressed") === "true" &&
            (addRepoTrigger()?.getAttribute("aria-label") ?? "").includes("Fresh space"),
        );
        await wait(() => !root.querySelector('[aria-label="Refresh"]')?.disabled);
        repos.push(extras[0]);
        await click("Refresh");
        await wait(() => nav()?.textContent.includes("very-long-repo-name-"));
        const beforeScroll = nav()?.scrollWidth ?? 0;
        const beforeClient = nav()?.clientWidth ?? 0;
        for (let i = 0; i < 25 && !addRepoMenu(); i++) {
          addRepoTrigger()?.click();
          await settle(80);
        }
        const menu = addRepoMenu();
        const longRow = [...(menu?.querySelectorAll(".add-name") ?? [])].find((el) =>
          el.textContent.includes("very-long-repo-name-"),
        );
        const line = longRow ? Number.parseFloat(getComputedStyle(longRow).lineHeight) || 16 : 16;
        check(
          "the add-repository menu escapes the navigator instead of expanding it",
          Boolean(menu) &&
            Boolean(nav()) &&
            !nav().contains(menu) &&
            nav().scrollWidth <= beforeClient + 1 &&
            nav().scrollWidth <= beforeScroll + 1,
        );
        check("the add-repository menu stays inside the window", fitsViewport(menu));
        check(
          "a long repository name wraps in the add-repository menu instead of cropping",
          Boolean(longRow) && uncropped(longRow) && longRow.clientHeight > line * 1.5,
        );
        const choose = menu ? button("Choose folder…", menu) : null;
        check(
          "Choose folder remains fully readable in the add-repository menu",
          Boolean(choose) && uncropped(choose),
        );
        menu
          ?.querySelector('[role="menuitem"]')
          ?.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
        await settle(80);
        await untilGone(addRepoMenu);
        check(
          "Escape in the add-repository menu restores focus to the plus",
          !addRepoMenu() && document.activeElement === addRepoTrigger(),
        );
        repos.push(...extras.slice(1));
        await wait(() => !root.querySelector('[aria-label="Refresh"]')?.disabled);
        await click("Refresh");
        await wait(() => (nav()?.textContent.match(/Stress \d+/g) ?? []).length >= 20);
        for (let i = 0; i < 25 && !addRepoMenu(); i++) {
          addRepoTrigger()?.click();
          await settle(80);
        }
        const tall = addRepoMenu();
        check(
          "a long registered list still fits the window and scrolls inside the menu",
          Boolean(tall) &&
            fitsViewport(tall) &&
            tall.scrollHeight > tall.clientHeight &&
            getComputedStyle(tall).overflowY === "auto",
        );
        document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
        await settle(80);
        await untilGone(addRepoMenu);
        check("a pointer outside dismisses the add-repository menu", !addRepoMenu());
      } finally {
        if (addRepoMenu()) {
          document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
          await settle(60);
        }
        dropExtras();
        workspaceTab("All")?.click();
        await click("Refresh");
        await wait(() => Boolean(card("task-1")));
      }
    }

    // The rows of that menu. A workspace holding nothing is offered every open
    // tab and every registered repository, each with an "Add all" row, and what
    // either adds is written to the workspace's membership and said in full.
    try {
      const emptyIndex = () => workspaces.findIndex((space) => space.id === "workspace-empty");
      const emptyIt = () => {
        workspaces[emptyIndex()] = {
          ...workspaces[emptyIndex()],
          repository_ids: [],
          repository_count: 0,
        };
      };
      await repoStore.openRepo("/fixture/GitPulse", { activate: false });
      await repoStore.openRepo("/fixture/Manvi", { activate: false });
      const fresh = workspaceTab("Fresh space");
      fresh.click();
      await wait(
        () =>
          fresh.getAttribute("aria-pressed") === "true" &&
          (addRepoTrigger()?.getAttribute("aria-label") ?? "").includes("Fresh space"),
      );
      await wait(() => !root.querySelector('[aria-label="Refresh"]')?.disabled);
      const openAddMenu = async () => {
        for (let i = 0; i < 25 && !addRepoMenu(); i++) {
          addRepoTrigger()?.click();
          await settle(80);
        }
        return addRepoMenu();
      };
      const rowsOf = (menu) =>
        [...menu.querySelectorAll('[role="menuitem"]')].map((el) =>
          el.textContent.trim().replace(/\s+/g, " "),
        );
      let menu = await openAddMenu();
      check(
        "an empty workspace's add menu groups its open tabs and its registered repositories under their own headings",
        Boolean(menu) &&
          JSON.stringify(
            [...menu.querySelectorAll(".add-menu-label")].map((el) => el.textContent.trim()),
          ) === JSON.stringify(["Open", "Registered"]),
      );
      check(
        "it offers Add all open and Add all registered, and Choose folder last",
        Boolean(menu) &&
          rowsOf(menu).includes("Add all open") &&
          rowsOf(menu).includes("Add all registered") &&
          rowsOf(menu).at(-1) === "Choose folder…",
      );
      let writesBefore = workspaceWrites.length;
      button("Add all registered", menu).click();
      await wait(() => workspaces[emptyIndex()].repository_ids.length === repos.length);
      await settle(150);
      check(
        "Add all registered joins every registered repository to the workspace in one write",
        workspaceWrites.length === writesBefore + 1 &&
          JSON.stringify([...workspaceWrites.at(-1).repository_ids].sort()) ===
            JSON.stringify(repos.map((repo) => repo.id).sort()),
      );
      check(
        "and says it joined the workspace, not only the catalog",
        document.body.textContent.includes(`Added ${repos.length} repositories to Fresh space`),
      );
      emptyIt();
      await click("Refresh");
      await wait(() => !root.querySelector('[aria-label="Refresh"]')?.disabled);
      menu = await openAddMenu();
      writesBefore = workspaceWrites.length;
      button("Add all open", menu).click();
      await wait(() => workspaces[emptyIndex()].repository_ids.length === 2);
      await settle(150);
      check(
        "Add all open registers and joins every open tab in one write, naming the workspace",
        workspaceWrites.length === writesBefore + 1 &&
          JSON.stringify([...workspaceWrites.at(-1).repository_ids].sort()) ===
            JSON.stringify(["repo-0", "repo-1"]) &&
          document.body.textContent.includes("Added 2 repositories to Fresh space"),
      );
    } catch (error) {
      check(`the add menu row checks ran to the end (${error.message})`, false);
    } finally {
      if (addRepoMenu()) {
        document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
        await settle(60);
      }
      const at = workspaces.findIndex((space) => space.id === "workspace-empty");
      if (at >= 0) workspaces[at] = { ...workspaces[at], repository_ids: [], repository_count: 0 };
      await repoStore.removeRepo("/fixture/GitPulse");
      await repoStore.removeRepo("/fixture/Manvi");
      workspaceTab("All")?.click();
      await click("Refresh");
      await wait(() => Boolean(card("task-1")));
    }

    await click("Add task to Ready");
    check("column creation uses that column's status", field("Status").value === "ready");
    check("new tasks default to normal priority", field("Priority").value === "2");
    await change(field("Title"), "   ");
    check("whitespace titles cannot be saved", button("Save task").disabled);
    await change(field("Title"), "A concise task");
    await change(field("Acceptance criteria"), "  Result verified  \n\n  Recovery checked  ");
    await change(field("Status"), "review", "change");
    check(
      "select changes are marked as unsaved",
      editor().querySelector("header small").textContent === "Unsaved",
    );
    loseSave = true;
    await click("Save task");
    await wait(() => button("Try save again"));
    const pendingWrite = writes.at(-1);
    check(
      "uncertain saves lock the draft and expose an exact retry",
      field("Title").matches(":disabled") && !button("Try save again").disabled,
    );
    await click("Close task details");
    check(
      "uncertain saves cannot be discarded before reconciliation",
      Boolean(editor()) && button("Close task details").disabled,
    );
    await click("Try save again");
    await wait(() => button("Save task") && !field("Title").matches(":disabled"));
    check(
      "retrying a lost save reuses the same mutation identity",
      writes.at(-1).request_id === pendingWrite.request_id &&
        tasks.find((task) => task.id === pendingWrite.id)?.revision === 1,
    );
    check(
      "acceptance criteria are normalized and retained after saving",
      field("Acceptance criteria").value === "Result verified\nRecovery checked",
    );
    check(
      "creation persists the selected task status",
      tasks.find((task) => task.id === pendingWrite.id)?.status === "review",
    );
    const logsField = field("Raw logs");
    check(
      "the task sheet offers a raw-logs paste surface",
      Boolean(logsField) && Boolean(editor().querySelector('[data-testid="task-logs"]')),
    );
    const ansiDump = "\u001b[31merror: E42\u001b[0m\r\n    at src/main.rs:12";
    const dt = new DataTransfer();
    dt.setData("text/plain", ansiDump);
    logsField.dispatchEvent(
      new ClipboardEvent("paste", { bubbles: true, cancelable: true, clipboardData: dt }),
    );
    await settle();
    if (logsField.value.includes("\u001b") || !logsField.value.includes("E42"))
      await change(logsField, ansiDump);
    check(
      "pasted ANSI logs keep the error code and drop the escape codes",
      logsField.value.includes("error: E42") &&
        logsField.value.includes("src/main.rs:12") &&
        !logsField.value.includes("\u001b"),
    );
    const copiesBefore = copies.length;
    await click("Copy logs");
    await settle();
    check(
      "Copy logs puts the sanitized dump on the clipboard",
      copies.at(-1)?.includes("error: E42") &&
        !copies.at(-1)?.includes("\u001b") &&
        copies.length > copiesBefore,
    );
    await click("Save task");
    await wait(() => tasks.find((task) => task.id === pendingWrite.id)?.logs?.includes("E42"));
    check(
      "saving the sheet persists the raw logs",
      tasks.find((task) => task.id === pendingWrite.id)?.logs?.includes("error: E42") &&
        !tasks.find((task) => task.id === pendingWrite.id)?.logs?.includes("\u001b"),
    );
    await click("Copy for agent");
    await settle();
    check(
      "Copy for agent includes the saved raw logs as evidence",
      copies.at(-1)?.includes("## Raw logs") && copies.at(-1)?.includes("error: E42"),
    );
    await click("Close task details");
    card(pendingWrite.id).click();
    await wait(editor);
    check(
      "reopening the sheet restores the saved raw logs",
      field("Raw logs")?.value.includes("error: E42") &&
        field("Raw logs")?.value.includes("src/main.rs:12"),
    );
    const huge = `${"x".repeat(256 * 1024 + 50)}the reproduction ends with E999`;
    await change(field("Raw logs"), huge);
    check(
      "an oversized paste is cut with a visible notice instead of silently dropping the tail",
      field("Raw logs").value.includes("[logs truncated:") &&
        editor().textContent.includes("bytes kept") &&
        !field("Raw logs").value.includes("E999"),
    );
    confirmAnswer = true;
    await click("Close task details");
    await settle();

    const taskOne = tasks.find((task) => task.id === "task-1");
    taskOne.kind = "custom-category";
    card("task-1").click();
    await wait(editor);
    check(
      "existing custom task types remain editable without data loss",
      field("Type") instanceof HTMLInputElement && field("Type").value === "custom-category",
    );
    await change(field("Type"), "");
    check(
      "custom type creation requires a name",
      field("Type")?.required && button("Save task").disabled,
    );
    await change(field("Type"), "experiment");
    await change(field("Description"), "A shorter brief.");
    holdSave = true;
    await click("Save task");
    const inFlightWrites = writes.length;
    editor()
      .querySelector("form")
      .dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await settle();
    check("duplicate submissions cannot create concurrent saves", writes.length === inFlightWrites);
    holdSave = false;
    releaseSave();
    await wait(() => !field("Title").matches(":disabled"));
    check(
      "description changes and custom task types round-trip",
      tasks.find((task) => task.id === "task-1")?.description === "A shorter brief." &&
        tasks.find((task) => task.id === "task-1")?.kind === "experiment",
    );
    corruptSave = true;
    await change(field("Description"), "Updated brief after protocol failure.");
    await click("Save task");
    await settle(120);
    const malformedWrite = writes.at(-1);
    check(
      "malformed save replies retain the pending write",
      Boolean(button("Try save again")) && field("Title").matches(":disabled"),
    );
    if (button("Try save again")) {
      await click("Try save again");
      await wait(() => button("Save task") && !field("Title").matches(":disabled"));
      check(
        "malformed save recovery reuses the committed receipt",
        writes.at(-1).request_id === malformedWrite.request_id &&
          tasks.find((task) => task.id === "task-1").revision ===
            malformedWrite.expected_revision + 1,
      );
    }
    confirmAnswer = true;
    await click("Close task details");

    let beforeMove = tasks.find((task) => task.id === "task-2");
    await moveThroughMenu("task-2", "Done");
    await wait(() => card("task-2")?.closest('[data-task-column="done"]'));
    const afterMove = tasks.find((task) => task.id === "task-2");
    check(
      "card status choices persist one revision without opening a sheet",
      afterMove.revision === beforeMove.revision + 1 && !editor(),
    );
    check(
      "status changes preserve both repository links and task text",
      afterMove.repository_ids.length === 2 && afterMove.description === beforeMove.description,
    );
    // A stale card must not overwrite a concurrent edit.
    const stale = tasks.find((task) => task.id === "task-3");
    stale.revision++;
    await moveThroughMenu("task-3", "Done");
    await wait(() => root.textContent.includes("This task changed while you were moving it"));
    check(
      "stale status choices report a conflict without changing the task",
      stale.status === "backlog" && card("task-3").closest('[data-task-column="backlog"]'),
    );
    await click("Refresh tasks");
    await settle(300);

    const search = root.querySelector('[aria-label="Search tasks"]');
    await change(search, "does not exist");
    await settle(400);
    check(
      "empty searches explain the result and hide previous tasks",
      root.textContent.includes("No tasks match") &&
        root.querySelectorAll("[data-task-card]").length === 0,
    );
    await click("Clear task search");
    await wait(() => card("task-1"));
    check("clearing search restores the board", Boolean(card("task-1")));
    // A search reads one status-less candidate set plus one full-text read for
    // its most selective word; only the full-text read carries "older".
    holdSearch = true;
    await change(search, "older");
    await wait(() => heldSearch.length === 1);
    await change(search, "Ready task 01");
    await wait(() => card("task-10"));
    heldSearch.forEach((release) => {
      release();
    });
    holdSearch = false;
    heldSearch = [];
    await settle();
    check(
      "late search responses cannot replace newer results",
      Boolean(card("task-10")) && root.querySelectorAll("[data-task-card]").length === 1,
    );
    failList = true;
    await change(search, "offline");
    await settle(400);
    check(
      "failed loads remain distinct from an empty task list",
      root.textContent.includes("Fixture task storage offline") &&
        root.textContent.includes("Tasks unavailable") &&
        !root.textContent.includes("No tasks match"),
    );
    failList = false;
    await click("Try again");
    await settle(300);
    check(
      "a failed search can be retried",
      root.textContent.includes("No tasks match") &&
        !root.textContent.includes("Fixture task storage offline"),
    );
    await click("Clear task search");
    await wait(() => card("task-1"));

    // Ranked search: word forms, close spellings, related words, OR, phrases,
    // comma lists and completions, all through the one shared parser.
    const shownIds = () =>
      [...root.querySelectorAll("[data-task-card]")].map((el) => el.dataset.cardId).sort();
    const coverage = () =>
      root.querySelector('[data-testid="task-query-coverage"]')?.textContent ?? "";
    await change(search, "sheet easer");
    await settle(400);
    check(
      "search matches word forms and close spellings",
      JSON.stringify(shownIds()) === JSON.stringify(["task-2"]),
    );
    check(
      "the coverage line says what was searched and how",
      coverage().includes("1 match in all") && coverage().includes("close spellings"),
    );
    await change(search, "bot");
    await settle(400);
    check(
      "search finds related words and says why a card matched",
      JSON.stringify(shownIds()) === JSON.stringify(["task-3"]) &&
        (
          card("task-3").querySelector('[data-testid="task-match-hint"]')?.textContent ?? ""
        ).includes("related word"),
    );
    await change(search, "handoff OR sheets");
    await settle(400);
    check(
      "OR matches either word",
      JSON.stringify(shownIds()) === JSON.stringify(["task-2", "task-3"]),
    );
    await change(search, '"agent handoff"');
    await settle(400);
    check(
      "a quoted phrase matches the phrase",
      JSON.stringify(shownIds()) === JSON.stringify(["task-3"]),
    );
    await change(search, "label:usability,nothing");
    await settle(400);
    check(
      "a comma list is any of its values and shows as one removable chip",
      JSON.stringify(shownIds()) === JSON.stringify(["task-2"]) &&
        root.querySelectorAll(".query-term").length === 1 &&
        Boolean(root.querySelector('[aria-label="Remove filter label:usability,nothing"]')),
    );
    root.querySelector('[aria-label="Remove filter label:usability,nothing"]')?.click();
    await settle(400);
    check(
      "removing the chip removes the whole list",
      search.value === "" && Boolean(card("task-1")),
    );
    await change(search, "repo:manvi -review");
    await settle(400);
    check(
      "an excluded word drops its tasks",
      JSON.stringify(shownIds()) === JSON.stringify(["task-2"]),
    );
    await change(search, "ready task");
    await settle(400);
    check(
      "a worded search offers Relevance and Board order",
      button("Relevance")?.getAttribute("aria-pressed") === "true" &&
        Boolean(button("Board order")),
    );
    search.focus();
    await change(search, "label:us");
    await settle(100);
    const completions = () =>
      document.querySelector('[role="listbox"][aria-label="Search completions"]');
    check(
      "the search box completes filter values from the loaded tasks",
      (completions()?.textContent ?? "").includes("label:usability"),
    );
    search.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true }));
    await settle();
    search.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    await settle(400);
    check(
      "taking a completion writes it into the query",
      search.value.trim() === "label:usability" &&
        JSON.stringify(shownIds()) === JSON.stringify(["task-2"]),
    );
    search.blur();
    await click("Clear task search");
    await wait(() => card("task-1"));

    // Filters typed into the search box. The store's search is full-text, so
    // the board used to send `is:improvement` as words and find nothing; the
    // fixture's title match reproduces that exactly.
    listQueries.length = 0;
    await change(search, "is:improvement");
    await settle(400);
    check(
      "is: filters the board by type instead of searching for the words",
      Boolean(card("task-2")) &&
        !card("task-1") &&
        !card("task-3") &&
        !root.textContent.includes("No tasks match"),
    );
    check(
      "a search of only filters does not reload the board from the store",
      listQueries.every((query) => query === ""),
    );
    await change(search, "is:improvement Make");
    await settle(400);
    // The store is asked for the search's most selective word, folded.
    check(
      "words beside a filter still reach the store, without the filter",
      Boolean(card("task-2")) &&
        listQueries.some((query) => query.toLowerCase() === "make") &&
        !listQueries.some((query) => query.includes("is:")),
    );
    await change(search, "-is:improvement");
    await settle(400);
    check(
      "a leading minus excludes the type",
      !card("task-2") && Boolean(card("task-1")) && Boolean(card("task-3")),
    );
    await change(search, "repo:manvi");
    await settle(400);
    check(
      "repo: keeps tasks linked to that repository, primary or not",
      Boolean(card("task-2")) && Boolean(card("task-3")) && !card("task-1"),
    );
    const chip = root.querySelector('[aria-label="Remove filter repo:manvi"]');
    chip?.click();
    await settle(400);
    check(
      "a filter chip removes its filter from the search",
      Boolean(chip) && search.value === "" && Boolean(card("task-1")),
    );
    await change(search, "priority:huge");
    await settle(400);
    check(
      "an unreadable filter is reported and not applied",
      root
        .querySelector('[data-testid="task-query-problems"]')
        ?.textContent.includes("priority:huge is not a priority") && Boolean(card("task-1")),
    );
    await change(search, "");
    await settle(300);
    await click("Filters");
    await settle(100);
    await click("Bugs");
    await settle(400);
    check(
      "the Bugs quick filter writes is:bug into the search",
      search.value === "is:bug" &&
        button("Bugs").getAttribute("aria-pressed") === "true" &&
        root.textContent.includes("No tasks match"),
    );
    await click("Bugs");
    await settle(400);
    check(
      "pressing a quick filter again takes it out",
      search.value === "" && Boolean(card("task-1")),
    );
    const repoFilter = root.querySelector('[data-testid="task-filter-repository"]');
    await change(repoFilter, "repo-1", "change");
    await settle(300);
    check(
      "the repository filter narrows the global board",
      Boolean(card("task-3")) && Boolean(card("task-2")) && !card("task-1"),
    );
    root.querySelector('[data-repository-row="repo-0"] button')?.click();
    await settle(400);
    check(
      "a repository filter carried onto a repository board stays on screen",
      root.querySelector('[data-testid="task-filter-repository"]')?.value === "repo-1" &&
        Boolean(button("Clear filters")),
    );
    await change(root.querySelector('[data-testid="task-filter-repository"]'), "all", "change");
    await settle(300);
    check("clearing the carried filter brings that board's tasks back", Boolean(card("task-1")));
    button("All", root.querySelector('nav[aria-label="Task scopes"]'))?.click();
    await settle(400);
    // A facet is changed in place (`facet.kind = …`), not reassigned. The
    // selection must still be dropped, or a bulk Delete acts on cards the
    // filter has just taken off screen.
    card("task-1").dispatchEvent(new MouseEvent("click", { bubbles: true, ctrlKey: true }));
    await settle();
    const selectedBefore = root.querySelector(".selection")?.textContent.includes("1 selected");
    await change(root.querySelector('[aria-label="Filter by type"]'), "improvement", "change");
    await settle(300);
    check(
      "changing a filter drops a selection it may have hidden",
      selectedBefore && !card("task-1") && !root.querySelector(".selection"),
    );
    await change(root.querySelector('[aria-label="Filter by type"]'), "all", "change");
    await settle(300);
    await click("Filters");
    await settle(100);
    const navSearch = root.querySelector('[data-testid="task-nav-search"]');
    await change(navSearch, "manv");
    await settle(100);
    check(
      "the navigator finds a repository by name",
      Boolean(root.querySelector('[data-repository-row="repo-1"]')) &&
        !root.querySelector('[data-repository-row="repo-0"]'),
    );
    await change(navSearch, "fixture/gitpulse");
    await settle(100);
    check(
      "the navigator finds a repository by its path",
      Boolean(root.querySelector('[data-repository-row="repo-0"]')) &&
        !root.querySelector('[data-repository-row="repo-1"]'),
    );
    await change(navSearch, "zzz-nothing");
    await settle(100);
    check(
      "the navigator says when nothing matches",
      Boolean(root.querySelector('[data-testid="task-nav-no-repositories"]')) &&
        Boolean(root.querySelector('[data-testid="task-nav-no-workspaces"]')),
    );
    navSearch.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    await settle(100);
    check(
      "Escape clears the navigator search",
      navSearch.value === "" &&
        Boolean(root.querySelector('[data-repository-row="repo-0"]')) &&
        Boolean(workspaceTab("Developer tools")),
    );

    // Hiding a repository is a reader preference over the global and
    // workspace boards. A task goes by its primary repository: task-2 is
    // GitPulse's and also links Manvi, so hiding Manvi leaves it on the board.
    {
      const navRow = (id) => root.querySelector(`[data-repository-row="${id}"]`);
      const hiddenRepoNote = () =>
        root.querySelector('[data-testid="task-hidden-repository-note"]');
      const queriesBeforeHide = listQueries.length;
      navRow("repo-1").querySelector('[data-testid="repository-hide"]').click();
      await wait(() => !card("task-3") && Boolean(hiddenRepoNote()));
      check(
        `hiding a repository takes its tasks off the All board and says so (${hiddenRepoNote()?.textContent.trim()})`,
        !card("task-3") &&
          Boolean(card("task-2")) &&
          Boolean(card("task-1")) &&
          hiddenRepoNote().textContent.includes("1 task from Manvi is not on this board"),
      );
      check(
        "hiding never asks the store to filter",
        listQueries.slice(queriesBeforeHide).every((query) => !query),
      );
      const hiddenToggle = () => root.querySelector('[data-testid="task-hidden-toggle"]');
      const hiddenLabel = () => hiddenToggle()?.querySelector(".hidden-label");
      check(
        "a hidden repository leaves the list for a collapsed Hidden group that still names it",
        !navRow("repo-1") &&
          (hiddenLabel()?.textContent ?? "").includes("Manvi") &&
          (hiddenLabel()?.getBoundingClientRect().width ?? 0) >= 24,
      );
      hiddenToggle()?.click();
      await settle(100);
      check(
        "the Hidden group lists the repository with a way to show it again",
        navRow("repo-1")?.dataset.hidden === "true" &&
          Boolean(navRow("repo-1").querySelector('[data-testid="repository-show"]')),
      );
      {
        const nameEl = navRow("repo-1")?.querySelector(".nav-scope span");
        const showEl = navRow("repo-1")?.querySelector('[data-testid="repository-show"]');
        const nameWidth = nameEl?.getBoundingClientRect().width ?? 0;
        const showWidth = showEl?.getBoundingClientRect().width ?? 0;
        check(
          `a hidden repository keeps its name beside Show (${Math.round(nameWidth)}px name, ${Math.round(showWidth)}px show)`,
          (nameEl?.textContent ?? "").includes("Manvi") &&
            nameWidth >= 24 &&
            showWidth > 0 &&
            showWidth <= 36,
        );
      }
      navRow("repo-1").querySelector("button").click();
      await wait(() => Boolean(card("task-3")) && !card("task-1"));
      check(
        "a hidden repository's own board still shows its tasks",
        Boolean(card("task-3")) && !hiddenRepoNote(),
      );
      await click("Developer tools");
      await wait(() => Boolean(card("task-2")) && !card("task-1"));
      check(
        "a workspace board leaves out its hidden repository's tasks too",
        !card("task-3") && Boolean(hiddenRepoNote()),
      );
      button("All", root.querySelector('nav[aria-label="Task scopes"]'))?.click();
      await wait(() => Boolean(card("task-1")));
      check(
        "the Hidden group stays open once the reader opened it",
        hiddenToggle()?.getAttribute("aria-expanded") === "true",
      );
      navRow("repo-1").querySelector('[data-testid="repository-show"]').click();
      await wait(() => Boolean(card("task-3")));
      check(
        "Show puts the repository and its tasks back",
        Boolean(card("task-3")) &&
          !hiddenRepoNote() &&
          !root.querySelector('[data-testid="task-hidden-repositories"]') &&
          !navRow("repo-1")?.dataset.hidden,
      );
      navRow("repo-0").querySelector('[data-testid="repository-hide"]').click();
      await wait(() => !card("task-1") && Boolean(hiddenRepoNote()));
      check(
        `hiding the repository a multi-repository task calls primary hides that task (${hiddenRepoNote()?.textContent.trim()})`,
        !card("task-1") &&
          !card("task-2") &&
          Boolean(card("task-3")) &&
          hiddenRepoNote().textContent.includes(
            `${tasks.filter((task) => task.primary_repository_id === "repo-0" && !task.archived && !deleted.has(task.id)).length} tasks from GitPulse are not on this board`,
          ),
      );
      button("Show hidden repositories", hiddenRepoNote()).click();
      await wait(() => Boolean(card("task-1")));
      check(
        "the note's Show hidden repositories brings every task back",
        Boolean(card("task-1")) && Boolean(card("task-2")) && !hiddenRepoNote(),
      );
    }

    await click("Developer tools");
    await wait(() => Boolean(card("task-3")) && !card("task-1"));
    await click("New task");
    // The picker owns both halves now, so "which repository is primary" is
    // read off the checked radio rather than a separate select.
    // Read off the trigger while closed, and off the rows while open: the two
    // must agree, which is the whole reason the trigger carries the summary.
    const primaryName = () =>
      repoPopup()
        ?.querySelector('.repo-row input[type="radio"]:checked')
        ?.closest(".repo-row")
        ?.querySelector(".repo-name")
        ?.textContent.trim();
    await openRepoPicker();
    check(
      "workspace tasks default to a repository in that workspace",
      primaryName() === "Manvi" && repoSummaryText().includes("primary Manvi"),
    );
    check(
      "the picker marks which repositories the home workspace already holds",
      repoPopup()?.querySelector(".repo-row.linked .repo-mark")?.textContent.trim() ===
        "In workspace",
    );
    await closeRepoPicker();
    await change(field("Title"), "Workspace draft");
    await click("GitPulse fixture");
    await settle(400);
    await openRepoPicker();
    check(
      "repository tab switches preserve the open draft's repository",
      field("Title").value === "Workspace draft" && primaryName() === "Manvi",
    );
    await closeRepoPicker();
    confirmAnswer = true;
    await click("Close task details");

    // A workspace with no member repositories. Every one of these used to
    // fail: New task was disabled with nothing on screen saying why, the
    // empty state offered a New task anyway that opened an unsaveable sheet,
    // and nothing in the board could give the workspace a repository.
    // The navigator only exists in the global fixture, so restore it first.
    // Matched on a prefix, not the whole label, so the rest of this block
    // still runs against a build whose navigator says nothing about members.
    await click("Global fixture");
    await settle(400);
    check(
      "the navigator says which workspaces are empty before one is opened",
      workspaceTab("Fresh space").querySelector(".nav-name")?.textContent.trim() ===
        "Fresh space" &&
        workspaceTab("Fresh space").querySelector(".nav-meta")?.textContent.trim() === "Empty",
    );
    workspaceTab("Fresh space").click();
    await settle(400);
    check(
      "an empty workspace still offers New task, and says what the sheet will ask for",
      button("New task").disabled === false &&
        root
          .querySelector('[data-testid="task-create-hint"]')
          ?.textContent.includes("Fresh space has no repositories yet"),
    );
    check(
      "the empty board's own New task agrees with the header instead of contradicting it",
      Boolean(button("New task", root.querySelector(".board-main"))) &&
        root.textContent.includes("Fresh space has no repositories yet"),
    );
    // Every step below is guarded rather than allowed to throw. A build that
    // withdraws the control records a failed check and lets the rest of the
    // block report; an exception here would hide them behind one stack trace.
    const quickAddField = () => root.querySelector(".quick-add-row input");
    if (quickAddField()) {
      await change(quickAddField(), "A line with no repository");
      quickAddField().dispatchEvent(
        new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }),
      );
      await settle(200);
      check(
        "quick add refuses here by naming the marker and the editor, not just failing",
        root.textContent.includes("^name") && root.textContent.includes("Shift+Return"),
      );
      await change(quickAddField(), "");
    } else {
      check("quick add refuses here by naming the marker and the editor, not just failing", false);
    }
    button("New task")?.click();
    await settle(400);
    const summaryText = () => repoSummaryText();
    check("New task in an empty workspace opens a sheet at all", Boolean(editor()));
    if (editor()) await change(field("Title"), "First task in a fresh workspace");
    check(
      "the sheet opens with nothing linked and refuses to save until one is",
      summaryText().includes("No repository linked") && button("Save task")?.disabled === true,
    );
    await openRepoPicker();
    repoRow("GitPulse")?.querySelector('input[type="checkbox"]')?.click();
    await settle(150);
    check(
      "linking a repository from the picker is what makes the task saveable",
      button("Save task")?.disabled === false && summaryText().includes("primary GitPulse"),
    );
    // Linking must update the closed control too, and must not dismiss it —
    // a picker that shut on every tick could not link two repositories.
    check("linking updates the trigger without closing the dropdown", Boolean(repoPopup()));
    await closeRepoPicker();
    check(
      "the sheet says the link is outside the home workspace and offers the join",
      Boolean(editor()?.textContent.includes("not in Fresh space")) &&
        Boolean(editor() && button("Add to workspace", editor())),
    );
    if (editor() && button("Add to workspace", editor())) {
      await click("Add to workspace");
      await settle(250);
    }
    await openRepoPicker();
    check(
      "Add to workspace writes the membership and the row stops being an outsider",
      workspaceWrites.some(
        (write) => write.id === "workspace-empty" && write.repository_ids.includes("repo-0"),
      ) &&
        !editor()?.textContent.includes("not in Fresh space") &&
        repoRow("GitPulse")?.querySelector(".repo-mark")?.textContent.trim() === "In workspace",
    );
    await closeRepoPicker();
    if (button("Save task")) {
      await click("Save task");
      await settle(300);
    }
    check(
      "a task created from an empty workspace saves with that workspace as its home",
      tasks.some(
        (task) =>
          task.title === "First task in a fresh workspace" &&
          task.home_workspace_id === "workspace-empty" &&
          task.primary_repository_id === "repo-0",
      ),
    );
    confirmAnswer = true;
    if (editor()) await click("Close task details");
    await click("All");
    await wait(() => card("task-1"));

    await click("Global fixture");
    await settle(400);
    holdGet = true;
    card("task-1").click();
    await wait(() => releaseGet);
    // Repeated clicks while loading cannot create competing editor requests.
    card("task-2").click();
    holdGet = false;
    releaseGet();
    await wait(editor);
    check(
      "opening a task suppresses competing detail loads",
      field("Title").value === "Saved task title",
    );
    await change(field("Title"), "Keyboard draft");
    confirmAnswer = false;
    field("Title").dispatchEvent(
      new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
    );
    await settle();
    check(
      "Escape respects the unsaved draft confirmation",
      field("Title").value === "Keyboard draft",
    );
    confirmAnswer = true;
    field("Title").dispatchEvent(
      new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
    );
    await settle();
    check("Escape closes the sheet after confirmed discard", !editor());
    confirmAnswer = true;
    card("task-10").dispatchEvent(
      new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 50, clientY: 80 }),
    );
    await settle();
    check(
      "task context menu exposes Quick Enhance and task-specific actions",
      Boolean(document.querySelector('[role="menu"][aria-label="Task actions"]')) &&
        Boolean(button("Quick Enhance", document)),
    );
    document
      .querySelector('[role="menu"][aria-label="Task actions"]')
      ?.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
      );
    await settle();
    check("task organization offers board and list layouts", Boolean(button("List view")));
    check(
      "task selection supports explicit bulk actions",
      card("task-10").getAttribute("aria-keyshortcuts").includes("ContextMenu"),
    );
    card("task-10").click();
    await wait(editor);
    corruptDelete = true;
    await click("Delete task");
    const confirmDelete = document.querySelector('[role="dialog"][aria-label="Delete tasks"]');
    if (confirmDelete) {
      button("Delete 1 task", confirmDelete).click();
      await settle();
    }
    check(
      "a malformed deletion receipt is never reported as success",
      Boolean(editor()) ||
        Boolean(document.querySelector('[role="dialog"][aria-label="Delete tasks"]')),
    );
    check(
      "uncertain deletion has an explicit reconciliation retry",
      Boolean(button("Try delete again", document)),
    );
    check(
      "task surfaces participate in the shared liquid material",
      Boolean(root.querySelector(".workbench.bg-background")) &&
        Boolean(root.querySelector(".task-editor.gp-glass")),
    );

    const firstDelete = deleteWrites.at(-1);
    button("Try delete again", document).click();
    await settle(120);
    check(
      "malformed delete recovery uses the exact receipt and advances once",
      deleteWrites.at(-1).request_id === firstDelete.request_id && deleteWrites.length === 2,
    );
    await settle(300);
    check("confirmed deletion removes the task and its open sheet", !card("task-10") && !editor());

    const menu = taskMenu;
    const openMenu = async (id) => {
      await untilGone(menu);
      card(id).dispatchEvent(
        new MouseEvent("contextmenu", {
          bubbles: true,
          cancelable: true,
          clientX: innerWidth - 1,
          clientY: innerHeight - 1,
        }),
      );
      await settle();
    };
    await openMenu("task-11");
    // Measured once its entrance has finished: until then the menu is scaled.
    await settle(220);
    await untilGone(() => menu()?.getAnimations().length);
    const rect = menu().getBoundingClientRect();
    check(
      "task menus fit the bottom-right viewport boundary",
      rect.right <= innerWidth && rect.bottom <= innerHeight && rect.left >= 0 && rect.top >= 0,
    );
    // Fitting is only half the claim: a menu that never got positioned at all
    // sits at the origin, which also "fits". The anchor was the bottom-right
    // corner, so a menu that was actually placed is flush against it, one
    // 8px inset away. This is what proves the shared popover owner's inline
    // left/top survives to paint rather than being overwritten.
    check(
      "task menus are clamped to the anchor, not left at the origin",
      Math.abs(rect.right - (innerWidth - 8)) <= 1 &&
        Math.abs(rect.bottom - (innerHeight - 8)) <= 1,
    );
    menu().dispatchEvent(
      new KeyboardEvent("keydown", { key: "End", bubbles: true, cancelable: true }),
    );
    await settle();
    check(
      "End selects the last task menu action",
      document.activeElement.textContent.includes("Delete"),
    );
    menu().dispatchEvent(
      new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
    );
    await settle();
    await untilGone(menu);
    check("Escape dismisses the portaled task menu", !menu());

    // ---- Every popover the shared owner places leaves with one short exit ----
    // They animated in (gp-pop) and vanished on close. The exit is a script
    // animation Svelte plays while it still holds the node (a transition on
    // the element, because an action's destroy has nothing left to animate):
    // 70 ms or less, transform and opacity only, and the node is still on
    // screen while it plays.
    {
      // Svelte starts a transition with a zero-length placeholder animation and
      // creates the real one a frame later, so reading `getAnimations()` right
      // after the close sees only the placeholder, and a read a frame later races
      // the 70 ms on a loaded host. The probe records the node's own `animate`
      // calls instead: what Svelte asked the browser to run, load-independent.
      const probe = async (name, node, close) => {
        const asked = [];
        const animate = node.animate.bind(node);
        node.animate = (keyframes, options) => {
          asked.push({
            keyframes: [...keyframes],
            duration: options?.duration ?? 0,
            connected: node.isConnected,
          });
          return animate(keyframes, options);
        };
        close();
        await tick();
        for (
          const end = Date.now() + 1500;
          !asked.some((call) => call.duration > 0) && node.isConnected && Date.now() < end;
        )
          await settle(30);
        const exit = asked.find((call) => call.duration > 0);
        const properties = exit
          ? [...new Set(exit.keyframes.flatMap((frame) => Object.keys(frame)))]
          : [];
        check(
          `${name}: closing plays an exit animation while the popover is still on screen (${asked.length} animate calls, connected ${exit?.connected})`,
          Boolean(exit) && exit.connected,
        );
        check(
          `${name}: the exit is 70 ms or less (${exit?.duration ?? "none"})`,
          Boolean(exit) && exit.duration <= 70,
        );
        check(
          `${name}: the exit animates transform and opacity and nothing else (${properties.join(", ") || "none"})`,
          properties.length > 0 &&
            properties.every((key) => key === "transform" || key === "opacity"),
        );
        await untilGone(() => node.isConnected);
        check(`${name}: the popover is gone once the exit has run`, !node.isConnected);
      };
      await openMenu("task-11");
      await probe("the task menu", menu(), () =>
        menu().dispatchEvent(
          new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
        ),
      );
      await settle(150);
      const viewToggle = () => root.querySelector("[data-task-view-toggle]");
      const viewsToggle = () => root.querySelector("[data-task-views-toggle]");
      check(
        "the View and Views controls are on the board for the exit probes",
        Boolean(viewToggle()) && Boolean(viewsToggle()),
      );
      if (viewToggle() && viewsToggle()) {
        viewToggle().click();
        await settle();
        await probe("the View menu", document.querySelector('[data-testid="task-view-menu"]'), () =>
          viewToggle().click(),
        );
        await settle(150);
        viewsToggle().click();
        await settle();
        await probe(
          "the saved-views panel",
          document.querySelector('[data-testid="task-saved-views"]'),
          () => viewsToggle().click(),
        );
        await settle(150);
      }
    }
    await untilGone(menu);
    card("task-11").focus();
    card("task-11").dispatchEvent(
      new KeyboardEvent("keydown", { key: "F10", shiftKey: true, bubbles: true, cancelable: true }),
    );
    await settle();
    check("Shift F10 opens the focused task actions", Boolean(menu()));
    menuRow("Move to…").click();
    await settle();
    menuRow("Backlog").click();
    await settle(150);
    check(
      "context-menu status changes persist without replacing task details",
      tasks.find((task) => task.id === "task-11").status === "backlog",
    );
    await openMenu("task-11");
    button("Set priority…", menu()).click();
    await settle();
    button("Urgent", menu()).click();
    await settle(150);
    check(
      "context-menu priority choices persist",
      tasks.find((task) => task.id === "task-11").priority === 0,
    );
    await openMenu("task-11");
    button("Duplicate task…", menu()).click();
    await wait(editor);
    check(
      "duplicate opens an unsaved copy with preserved evidence and links",
      field("Title").value === tasks.find((task) => task.id === "task-11").title + " (copy)" &&
        field("Description").value === tasks.find((task) => task.id === "task-11").description &&
        field("Status").value === tasks.find((task) => task.id === "task-11").status,
    );
    confirmAnswer = true;
    await click("Close task details");

    const selectCard = async (id) => {
      card(id).dispatchEvent(new MouseEvent("click", { bubbles: true, ctrlKey: true }));
      await settle();
    };
    if (root.querySelector(".selection")) await click("Clear task selection");
    await selectCard("task-12");
    await selectCard("task-13");
    check(
      "modifier selection exposes the exact batch size",
      root.querySelector('[aria-label="Selected task actions"]').textContent.includes("2 selected"),
    );
    await click("Delete selected tasks");
    let dialog = document.querySelector('[aria-label="Delete tasks"]');
    check(
      "bulk deletion confirms every selected task and cross-scope effects",
      dialog.querySelectorAll("li").length === 2 &&
        dialog.textContent.includes("every linked repository and workspace") &&
        document.activeElement.textContent === "Cancel",
    );
    button("Cancel", dialog).click();
    await settle();
    check(
      "cancelled deletion does not issue storage writes",
      deleteWrites.length === 2 && !deleted.has("task-12"),
    );
    try {
      // A confirmed deletion is held, not sent: the store never reuses a deleted
      // id, so not sending it yet is the only undo a deletion can have.
      const undoStrip = () => root.querySelector('[data-testid="task-undo"]');
      const deleteDialog = () => document.querySelector('[aria-label="Delete tasks"]');
      await click("Delete selected tasks");
      dialog = deleteDialog();
      check(
        "the deletion confirmation says how long Undo keeps the tasks",
        dialog?.textContent.includes("12 seconds"),
      );
      button("Delete 2 tasks", dialog).click();
      await settle();
      await wait(() => !deleteDialog());
      check(
        "a confirmed deletion leaves the board at once and writes nothing yet",
        !card("task-12") &&
          !card("task-13") &&
          deleteWrites.length === 2 &&
          !deleteDialog() &&
          Boolean(undoStrip()?.textContent.includes("Deleted 2 tasks")),
      );
      button("Undo", undoStrip()).click();
      await settle();
      check(
        "Undo inside the window brings the tasks back and never sent a deletion",
        Boolean(card("task-12")) &&
          Boolean(card("task-13")) &&
          deleteWrites.length === 2 &&
          !deleted.has("task-12") &&
          !undoStrip(),
      );
      await selectCard("task-12");
      await selectCard("task-13");
      await click("Delete selected tasks");
      button("Delete 2 tasks", deleteDialog()).click();
      await settle();
      await wait(() => !deleteDialog());
      card("task-14").dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "z",
          metaKey: true,
          ctrlKey: true,
          bubbles: true,
          cancelable: true,
        }),
      );
      await settle();
      check(
        "Command- or Control-Z undoes a pending deletion from the keyboard",
        Boolean(card("task-12")) && Boolean(card("task-13")) && deleteWrites.length === 2,
      );
      // Delete now sends it, with the same receipts and partial-failure report
      // every other task action has.
      await selectCard("task-12");
      await selectCard("task-13");
      await click("Delete selected tasks");
      button("Delete 2 tasks", deleteDialog()).click();
      await settle();
      await wait(() => !deleteDialog());
      tasks.find((task) => task.id === "task-13").revision++;
      holdDelete = true;
      button("Delete now", undoStrip()).click();
      await wait(() => releaseDelete);
      check(
        "a deletion being written can no longer be undone or sent twice",
        button("Undo", undoStrip())?.disabled === true &&
          button("Delete now", undoStrip())?.disabled === true &&
          !card("task-12"),
      );
      holdDelete = false;
      releaseDelete();
      await wait(() => deleteDialog()?.textContent.includes("1 of 2 deleted"));
      dialog = deleteDialog();
      check(
        "mixed batch deletion preserves concurrent edits and reports partial failure",
        deleted.has("task-12") &&
          !deleted.has("task-13") &&
          dialog.textContent.includes("1 not changed"),
      );
      await wait(() => card("task-13"));
      check(
        "the task that was not deleted is back on the board",
        Boolean(card("task-13")) && !card("task-12") && !undoStrip(),
      );
      button("Done", dialog).click();
      await settle();
      await wait(() => !deleteDialog());
      if (root.querySelector(".selection")) await click("Clear task selection");
      // A lost reply leaves the same exact retry the dialog always offered.
      await selectCard("task-13");
      await click("Delete selected tasks");
      button("Delete 1 task", deleteDialog()).click();
      await settle();
      await wait(() => !deleteDialog());
      loseDelete = true;
      button("Delete now", undoStrip()).click();
      await wait(() => button("Try again", deleteDialog() ?? document));
      const lostDelete = deleteWrites.at(-1);
      check(
        "an uncertain deferred deletion opens the dialog with its exact retry, and it cannot be closed",
        Boolean(button("Try again", deleteDialog())) &&
          button("Close task action", deleteDialog()).disabled,
      );
      button("Try again", deleteDialog()).click();
      await wait(() => deleteDialog()?.textContent.includes("1 of 1 deleted"));
      check(
        "the retry reuses the lost request and deletes once",
        deleteWrites.at(-1).request_id === lostDelete.request_id && deleted.has("task-13"),
      );
      button("Done", deleteDialog()).click();
      await settle();
      await wait(() => !deleteDialog());
      // And with nobody pressing anything, the window closes on its own. The
      // fixture compresses the clock for this one timer — the board's 12 s
      // window — so the run does not spend twelve real seconds waiting on it.
      {
        const realSetTimeout = window.setTimeout;
        window.setTimeout = (fn, ms, ...rest) =>
          realSetTimeout(fn, ms === 12_000 ? 1_200 : ms, ...rest);
        try {
          await selectCard("task-30");
          await click("Delete selected tasks");
          button("Delete 1 task", deleteDialog()).click();
          await settle();
          await wait(() => !deleteDialog());
        } finally {
          window.setTimeout = realSetTimeout;
        }
        const writesBeforeWindow = deleteWrites.length;
        await settle(400);
        check(
          "nothing is sent while the window is open",
          deleteWrites.length === writesBeforeWindow && !card("task-30"),
        );
        const windowDeadline = Date.now() + 5_000;
        while (Date.now() < windowDeadline && !deleted.has("task-30")) await settle(100);
        check(
          "the deletion is sent once the window closes",
          deleted.has("task-30") && deleteWrites.length === writesBeforeWindow + 1 && !undoStrip(),
        );
      }
    } catch (error) {
      check(`the deferred deletion checks ran to the end (${error.message})`, false);
    }

    await selectCard("task-14");
    await selectCard("task-15");
    await openMenu("task-14");
    menuRow("Move to…").click();
    await settle();
    menuRow("Review").click();
    await wait(() => tasks.find((task) => task.id === "task-15").status === "review");
    await settle();
    check(
      "bulk organization preserves both task briefs",
      ["task-14", "task-15"].every(
        (id) =>
          tasks.find((task) => task.id === id).status === "review" &&
          tasks.find((task) => task.id === id).description.includes("Keep changes focused"),
      ),
    );
    await click("List view");
    check(
      "list layout reuses the same task data",
      Boolean(root.querySelector('[aria-label="Task list"]')) && Boolean(card("task-14")),
    );
    // A filter searches every task on the board, not just the loaded pages,
    // so it waits for its candidates like a typed search does.
    await click("Filters");
    await change(root.querySelector('[aria-label="Filter by priority"]'), "1", "change");
    await settle(400);
    check(
      "priority filtering only shows matching loaded tasks",
      [...root.querySelectorAll("[data-task-card]")].every(
        (el) => tasks.find((task) => task.id === el.dataset.cardId).priority === 1,
      ) && root.querySelectorAll("[data-task-card]").length > 0,
    );
    await change(root.querySelector('[aria-label="Filter by priority"]'), "0", "change");
    await change(root.querySelector('[aria-label="Filter by label"]'), "usability", "change");
    await settle(400);
    check(
      "filtered empty states explain how to recover",
      root.textContent.includes("No tasks match") && Boolean(button("Clear filters")),
    );
    await click("Clear filters");
    await click("Board view");
    await selectCard("task-16");
    await change(root.querySelector('[aria-label="Search tasks"]'), "Ready task");
    await settle(400);
    check(
      "changing search clears hidden selections",
      !root.querySelector('[aria-label="Selected task actions"]'),
    );
    await click("Clear task search");
    await wait(() => card("task-1"));

    failConfiguration = true;
    await openMenu("task-2");
    button("Quick Enhance", menu()).click();
    await wait(() => button("Close Quick Enhance", document));
    await settle(100);
    check(
      "Quick Enhance surfaces saved description and hidden task context",
      document
        .querySelector('[aria-labelledby="quick-enhance-title"]')
        .textContent.includes("GitPulse") &&
        document
          .querySelector('[aria-labelledby="quick-enhance-title"]')
          .textContent.includes("Manvi") &&
        document
          .querySelector('[aria-labelledby="quick-enhance-title"]')
          .textContent.includes("Bharath"),
    );
    button("Open full editor", document).click();
    await wait(editor);
    await wait(() => !document.querySelector('[aria-labelledby="quick-enhance-title"]'));
    await settle();
    check(
      "Manvi configuration failure has an explicit retry",
      Boolean(button("Try again", editor().querySelector(".manvi-assist"))),
    );
    failConfiguration = false;
    button("Try again", editor().querySelector(".manvi-assist")).click();
    await settle();
    await wait(() => {
      const el = enhanceButton();
      return Boolean(el) && !el.matches(":disabled");
    });
    await click("Improve with Manvi");
    await wait(() => [...proposals.values()].some((p) => p.state === "running"));
    check(
      "Improve with Manvi prevents duplicate generations while work is live",
      enhanceButton().matches(":disabled"),
    );
    const proposal = [...proposals.values()].at(-1);
    proposals.set(proposal.id, {
      ...proposal,
      revision: proposal.revision + 1,
      state: "ready",
      proposed: {
        title: "A focused task brief",
        description: "Test suggestion with a verifiable outcome.",
      },
      rationale: "Make the intended outcome explicit.",
    });
    await wait(
      () =>
        Boolean(button("Use both")) ||
        Boolean(button("Accept selected fields")) ||
        Boolean(button("Use this title")),
    );
    const originalTask = structuredClone(tasks.find((task) => task.id === "task-2"));
    const review = editor().querySelector('[aria-label="Enhancement review"]');
    if (review) {
      const descriptionCheck = [...review.querySelectorAll("label")]
        .find((label) => label.textContent.trim() === "Description")
        ?.querySelector("input");
      if (descriptionCheck?.checked) {
        descriptionCheck.click();
        await settle();
      }
    }
    // Choosing which fields to accept must not mark the task edited: the sheet
    // marks dirty from any change inside its form, and the unsaved-edits guard
    // would then refuse the acceptance this checkbox was selecting.
    check(
      "choosing which fields to accept is not an edit to the task",
      Boolean(button("Accept selected fields")) &&
        !button("Accept selected fields").disabled &&
        !(editor()?.textContent ?? "").includes("before accepting a suggestion"),
    );
    loseEnhancement = true;
    if (button("Accept selected fields")) await click("Accept selected fields");
    else if (button("Use this title")) await click("Use this title");
    else await click("Use both");
    await wait(() => button("Try again", editor().querySelector(".manvi-assist")));
    check(
      "uncertain enhancement acceptance blocks editor close",
      button("Close task details").disabled,
    );
    button("Try again", editor().querySelector(".manvi-assist")).click();
    await settle();
    await wait(
      () =>
        button("Undo accepted fields") ||
        tasks.find((task) => task.id === "task-2").title === "A focused task brief",
    );
    if (button("Undo accepted fields")) {
      check(
        "Quick Enhance acceptance retries once and preserves unselected content",
        tasks.find((task) => task.id === "task-2").revision === originalTask.revision + 1 &&
          tasks.find((task) => task.id === "task-2").description === originalTask.description &&
          enhancementWrites.filter((w) => w.method === "enhancements.accept").at(-1).request_id ===
            enhancementWrites.filter((w) => w.method === "enhancements.accept")[0].request_id,
      );
      await click("Undo accepted fields");
      await settle(100);
      check(
        "Quick Enhance undo restores accepted fields",
        tasks.find((task) => task.id === "task-2").title === originalTask.title,
      );
    } else {
      check(
        "inline Manvi acceptance retries once",
        tasks.find((task) => task.id === "task-2").title === "A focused task brief" &&
          enhancementWrites.filter((w) => w.method === "enhancements.accept").length >= 1,
      );
    }
    // ---- Picking a past suggestion ---------------------------------------
    // The list used to be buttons reading `state · model` + `Task revision N`
    // inside a collapsed drawer: two runs of one model against one revision
    // were the same string twice, and the review the selection drove was
    // suppressed whenever a ready suggestion was showing beside the fields.
    const picker = () => editor()?.querySelector('[data-testid="task-assist-history"]');
    const options = () => [...(picker()?.options ?? [])];
    const reviewArticle = () => editor()?.querySelector('article[aria-label="Enhancement review"]');
    const reviewText = () => reviewArticle()?.textContent ?? "";
    const liveProposal = [...proposals.values()]
      .filter((entry) => entry.task_id === "task-2")
      .at(-1);
    if (liveProposal) {
      // A second attempt: same task, same revision, same model, and stamped in
      // the same second as the first. Only the picker's own ordinal can tell
      // these apart, which is exactly the case the old label could not.
      const twin = {
        ...structuredClone(liveProposal),
        id: "enhancement-twin",
        revision: 1,
        state: "ready",
        proposed: {
          title: "A second focused brief",
          description: "A different wording of the same task.",
        },
        rationale: "An alternative phrasing.",
      };
      proposals.set(twin.id, twin);
      const refresh = button("Refresh", editor());
      if (refresh) {
        refresh.click();
        await settle(250);
      }
      check(
        "every attempt is listed, with enough on each row to tell them apart",
        Boolean(picker()) &&
          options().length >= 2 &&
          new Set(options().map((option) => option.textContent.trim())).size === options().length &&
          options().every((option) => /^#\d+ · /.test(option.textContent.trim())),
      );
      check(
        "the picker reports the page it loaded rather than implying it is complete",
        (editor()?.textContent ?? "").includes("Showing " + options().length + " of "),
      );
      const before = reviewText();
      const other = options().find((option) => option.value !== picker().value);
      if (other) {
        picker().value = other.value;
        picker().dispatchEvent(new Event("change", { bubbles: true }));
        await settle(250);
      }
      // The point of the whole control: changing it always changes what is on
      // screen. Against the old code there was no review element at all here.
      check(
        "changing the selection shows that suggestion, every time",
        Boolean(other) &&
          Boolean(reviewArticle()) &&
          reviewText() !== before &&
          picker().value === other.value,
      );
      check(
        "the picker never names a suggestion the review is not rendering",
        Boolean(reviewArticle()) &&
          Boolean(picker()) &&
          options().some((option) => option.value === picker().value),
      );
    } else {
      check("every attempt is listed, with enough on each row to tell them apart", false);
      check("the picker reports the page it loaded rather than implying it is complete", false);
      check("changing the selection shows that suggestion, every time", false);
      check("the picker never names a suggestion the review is not rendering", false);
    }

    // Due is a picker now, not a `datetime-local` box: a trigger, a portaled
    // popover, and a word box that shares quick add's `due:` grammar. Driving
    // it the way a reader does is also what proves the grammar is wired —
    // typing the date and pressing Return is the whole interaction.
    dueTrigger().click();
    await settle(80);
    const duePhrase = document.querySelector('[data-testid="task-due-phrase"]');
    await change(duePhrase, "2026-09-01 09:30");
    duePhrase.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    await settle(120);
    const dueExpected = Math.floor(new Date(2026, 8, 1, 9, 30, 0, 0).getTime() / 1000);
    check(
      "the due picker reads a typed date through quick add's own grammar",
      dueTrigger().textContent.includes("2026") &&
        !dueTrigger().textContent.includes("No due date"),
    );
    document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
    await settle(60);
    await click("Save task");
    await settle(100);
    // The stored second, not the rendered string: the trigger formats for the
    // reader's locale, so asserting its text would only test the runner's.
    check(
      "due dates round-trip through the task editor",
      tasks.some((task) => task.id === "task-2" && task.due_at === dueExpected) &&
        dueTrigger().textContent.includes("2026"),
    );
    {
      // The calendar opens on the month the task is due in, not the month the
      // reader last browsed; Escape closes the picker, not the sheet; Clear
      // removes the date and has nothing to do once there is none.
      const duePopup = () => document.querySelector('[data-testid="task-due-popup"]');
      const month = () =>
        duePopup()?.querySelector('[data-testid="task-due-month"]')?.textContent.trim();
      const september = new Date(2026, 8, 1).toLocaleDateString(undefined, {
        month: "long",
        year: "numeric",
      });
      dueTrigger().click();
      await settle(80);
      const openedOn = month();
      duePopup()?.querySelector('[aria-label="Next month"]')?.click();
      await settle(30);
      const browsedTo = month();
      document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
      await settle(60);
      dueTrigger().click();
      await settle(80);
      check(
        "the due calendar opens on the due month, and forgets the browsing once closed",
        openedOn === september && browsedTo !== september && month() === september,
      );
      duePopup()
        ?.querySelector('[data-testid="task-due-phrase"]')
        ?.dispatchEvent(
          new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
        );
      await settle(60);
      check(
        "Escape in the due picker closes it and leaves the sheet open",
        !duePopup() && Boolean(editor()),
      );
      // The popover and the save both land on the engine's own time, which a
      // software-rendered WebKitGTK stretches past a fixed pause: wait for the
      // popover before pressing Clear in it, and for the save before reading it.
      dueTrigger().click();
      await settle(80);
      await untilGone(() => !duePopup());
      const clearButton = duePopup()?.querySelector('[data-testid="task-due-clear"]');
      const clearWas = clearButton ? (clearButton.disabled ? "off" : "on") : "absent";
      clearButton?.click();
      await settle(60);
      const clearAfter = duePopup()?.querySelector('[data-testid="task-due-clear"]');
      document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
      await settle(60);
      await click("Save task");
      await settle(100);
      const savedDue = () => tasks.find((task) => task.id === "task-2")?.due_at;
      await untilGone(() => savedDue() !== null);
      const cleared =
        dueTrigger().textContent.includes("No due date") &&
        savedDue() === null &&
        (!clearAfter || clearAfter.disabled);
      check(
        `Clear removes the due date, saves as none, and has nothing to clear after${cleared ? "" : ` (Clear was ${clearWas} when pressed; the trigger reads "${dueTrigger().textContent.trim()}"; saved due_at ${savedDue()}; Clear after: ${clearAfter ? (clearAfter.disabled ? "off" : "on") : "gone"})`}`,
        cleared,
      );
    }
    editor().querySelector('[data-sheet-tab="agent"]').click();
    await settle();
    await change(field("Owner"), "ada");
    await click("Save task");
    await settle(100);
    check(
      "saving keeps the reader on the pane they were editing",
      editor().querySelector('[data-sheet-tab="agent"]').getAttribute("aria-selected") === "true",
    );
    editor().querySelector('[data-sheet-tab="task"]').click();
    await settle();
    await change(field("Description"), "Unsaved context");
    check(
      "a saved task's assist offers to improve it rather than compose a new one",
      editor().querySelector(".assist-title")?.textContent.trim() === "Improve this task" &&
        editor().querySelector(".assist-hint")?.textContent.trim() ===
          "Ask for a better title and description, or paste notes to rewrite them.",
    );
    check(
      "unsaved edits stay local until Manvi prepare saves",
      editor().querySelector("header small").textContent === "Unsaved" &&
        Boolean(enhanceButton()) &&
        !enhanceButton().matches(":disabled"),
    );
    confirmAnswer = true;
    await click("Close task details");
    await click("New task");
    const idea = root.querySelector(".notes-label textarea");
    // "Draft", not "Improve": an empty new task has no notes, title or
    // description, so `draftingKind` is `draft` and the verb follows the kind.
    // This line pinned "Improve" — the exact disagreement between the button's
    // verb and the request's kind that `draftingKind`/`draftingVerb` were
    // extracted to end, so it was asserting the bug rather than the fix.
    check(
      "new tasks start with one idea field and the current repository",
      Boolean(idea) &&
        idea.getClientRects().length > 0 &&
        Boolean(button("Draft with Manvi")) &&
        !editor().querySelector(".sheet-tabs"),
    );
    // The assist speaks compose copy only when the sheet says this is a new task.
    check(
      "a new task's assist asks what is needed and says notes become fields to accept",
      editor().querySelector(".assist-title")?.textContent.trim() === "What do you need?" &&
        /^Paste what you know\. Saving turns it into the fields below, or ask .+ to draft them\.$/.test(
          editor().querySelector(".assist-hint")?.textContent.trim() ?? "",
        ),
    );
    check(
      "a new task says why Save is disabled, and draws no split block it cannot use yet",
      editor().querySelector('[data-testid="task-save-blocker"]')?.textContent.trim() ===
        "Add a title, or paste notes above." &&
        !editor().querySelector('[data-testid="task-breakdown-section"]'),
    );
    {
      // A note from an earlier action ("Added 3 criteria") used to take the
      // reason's place, leaving Save off with nothing saying why.
      const addBox = editor().querySelector('[data-testid="task-subtask-add-input"]');
      const lines = new DataTransfer();
      lines.setData("text/plain", "One\nTwo\nThree");
      addBox.dispatchEvent(
        new ClipboardEvent("paste", { clipboardData: lines, bubbles: true, cancelable: true }),
      );
      await settle();
      check(
        "the reason Save is off stays on screen beside another note",
        /Added 3 criteria/.test(editor().querySelector("footer")?.textContent ?? "") &&
          editor().querySelector('[data-testid="task-save-blocker"]')?.textContent.trim() ===
            "Add a title, or paste notes above.",
      );
      for (let n = 0; n < 3; n++) {
        editor().querySelector('[data-testid="task-subtask-remove-0"]')?.click();
        await settle();
      }
    }
    check(
      "a new task does not fold its notes",
      !assistToggle() &&
        assistBody() &&
        !assistBody().hidden &&
        (idea.compareDocumentPosition(field("Title")) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0,
    );
    await change(
      idea,
      "Fix notification routing\nKeep saved task evidence and explain recovery steps.",
    );
    await wait(() => button("Draft with Manvi") && !button("Draft with Manvi").disabled);
    await click("Draft with Manvi");
    await wait(() =>
      [...proposals.values()].some(
        (p) => p.source.title === "Fix notification routing" && p.state === "running",
      ),
    );
    const quickProposal = [...proposals.values()].find(
      (p) => p.source.title === "Fix notification routing",
    );
    check(
      "inline drafting refuses duplicate generations while a worker is running",
      enhanceButton().matches(":disabled"),
    );
    const assistBox = editor().querySelector('[aria-label="Manvi task assist"]');
    // The intent has always been "the assist is not buried below every field".
    // A two-column layout keeps that promise sideways, so the old vertical
    // `stacked()` test no longer expresses it: assert it is reachable without
    // scrolling instead.
    const bodyBox = () => editor().querySelector(".sheet-body").getBoundingClientRect();
    check(
      "the assist is reachable without scrolling past the task",
      Boolean(assistBox) &&
        assistBox.getClientRects().length > 0 &&
        assistBox.getBoundingClientRect().top < bodyBox().bottom,
    );
    check(
      "one click saves the rough idea and starts Manvi with both fields",
      quickProposal.fields.length === 2 &&
        quickProposal.source.description.includes("explain recovery steps") &&
        quickProposal.source.repository_ids[0] === "repo-0",
    );
    check("Draft with Manvi consumes notes after extract", idea.value.trim() === "");
    check(
      "drafted sheet keeps a single Manvi assist section",
      Boolean(editor().querySelector('[aria-label="Manvi task assist"]')) &&
        !editor().querySelector('[aria-label="Manvi task enhancements"]'),
    );
    // Acceptance has exactly one home now: the review, beside the diff. The
    // sheet used to draw "Use this title" under each field while the review
    // drew no buttons at all, which is what let the history picker change
    // nothing visible. A vacuous version of this check passed either way, so
    // it asserts both halves: the review offers it, and the sheet does not.
    const acceptButton = () => button("Accept selected fields") ?? button("Apply enhancement");
    proposals.set(quickProposal.id, {
      ...quickProposal,
      revision: quickProposal.revision + 1,
      state: "ready",
      proposed: {
        title: "Reliable task notifications",
        description:
          "Preserve saved evidence, route notifications to the correct task, and verify recovery.",
      },
    });
    await wait(() => acceptButton());
    // Asserted once the suggestion is ready, which is the only state in which
    // acceptance is offered at all.
    check(
      "acceptance lives once, in the review that shows the diff",
      (() => {
        const article = editor().querySelector('article[aria-label="Enhancement review"]');
        if (!article) return false;
        if (button("Use both") || button("Use this title") || button("Use this description"))
          return false;
        return (
          Boolean(acceptButton()) &&
          article.contains(acceptButton()) &&
          article.querySelectorAll('input[type="checkbox"]').length > 0
        );
      })(),
    );
    await change(field("Description"), "Unsaved evidence that must survive");
    check(
      "acceptance refuses to overwrite unsaved task edits, and says why",
      acceptButton().matches(":disabled") &&
        editor().textContent.includes("before accepting a suggestion"),
    );
    await change(field("Description"), quickProposal.source.description);
    // Reload the saved revision so this acceptance starts from clean state.
    await click("Refresh saved");
    await settle(100);
    loseEnhancement = true;
    acceptButton().click();
    await settle();
    const retryInline = button("Try again", editor().querySelector(".manvi-assist"));
    check(
      "a lost acceptance retains a retry and blocks closing",
      Boolean(retryInline) && button("Close task details").disabled,
    );
    {
      // While that acceptance is unresolved, save and leave are refused, and each refusal names the wait.
      const savesBefore = writes.length;
      const notes = () =>
        [...editor().querySelectorAll('[role="status"]')].map((el) => el.textContent.trim());
      field("Title").dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "s",
          metaKey: true,
          ctrlKey: true,
          bubbles: true,
          cancelable: true,
        }),
      );
      await settle();
      check(
        "Command-S while an acceptance is unresolved saves nothing and says to wait for it",
        writes.length === savesBefore &&
          notes().includes("Wait for Manvi to finish before saving."),
      );
      field("Title").dispatchEvent(
        new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
      );
      await settle();
      check(
        "Escape then keeps the sheet open and says to wait for it",
        Boolean(editor()) && notes().includes("Wait for Manvi to finish before leaving this task."),
      );
    }
    if (retryInline) {
      retryInline.click();
      await settle();
    }
    await wait(
      () =>
        tasks.find((task) => task.id === quickProposal.task_id)?.title ===
        "Reliable task notifications",
    );
    check(
      "applying the default quick enhancement updates title and description together",
      tasks
        .find((task) => task.id === quickProposal.task_id)
        .description.includes("verify recovery"),
    );
    await click("Close task details");
    await click("New task");
    await change(
      root.querySelector(".notes-label textarea"),
      "Prepare Demo for Seattle start-up event",
    );
    await click("Save task");
    await settle(100);
    check(
      "notes-only task saves without native title validation blocking extraction",
      tasks.some((task) => task.title === "Prepare Demo for Seattle start-up event"),
    );
    const saveBar =
      editor().querySelector(".task-editor > footer") ?? editor().querySelector("footer");
    const footerBackground = getComputedStyle(saveBar).backgroundColor;
    const footerAlpha =
      footerBackground === "transparent"
        ? 0
        : footerBackground.startsWith("rgba") && !footerBackground.endsWith(", 1)")
          ? 0
          : 1;
    check("save bar is not an opaque slab", saveBar.parentElement === editor() && footerAlpha < 1);
    confirmAnswer = true;
    await click("Close task details");
    failConfiguration = true;
    await click("New task");
    await wait(() => editor().textContent.includes("Manvi temporarily unavailable"));
    check(
      "inline configuration failure exposes a working retry",
      Boolean(button("Try again", editor().querySelector(".manvi-assist"))) &&
        !button("Try again", editor().querySelector(".manvi-assist")).matches(":disabled"),
    );
    failConfiguration = false;
    blankConfiguration = true;
    button("Try again", editor().querySelector(".manvi-assist")).click();
    await settle();
    check(
      "an unconfigured model exposes selection beside drafting",
      Boolean(editor().querySelector('.manvi-assist [data-testid="manvi-change-model"]')) &&
        enhanceButton().matches(":disabled"),
    );
    {
      // With no model to ask, the shortcut still does what the notes can do on
      // their own: it used to only say the model was not ready.
      const notesBox = editor().querySelector(".notes-label textarea");
      await change(notesBox, "Book the venue\n- [ ] Confirm the date");
      const shortcut = new KeyboardEvent("keydown", {
        key: "Enter",
        metaKey: true,
        bubbles: true,
        cancelable: true,
      });
      notesBox.dispatchEvent(shortcut);
      await settle();
      check(
        `Cmd+Enter in the notes fills the fields when no model can draft (title: ${JSON.stringify(field("Title")?.value)})`,
        shortcut.defaultPrevented &&
          field("Title")?.value === "Book the venue" &&
          editor().querySelector('[data-testid="task-criteria"]')?.value === "Confirm the date" &&
          notesBox.value === "",
      );
    }
    blankConfiguration = false;
    await harnessStore.selectModel({
      base_url: "http://127.0.0.1:11434/v1",
      model: "replacement-fixture",
    });
    await settle(150);
    await change(editor().querySelector(".notes-label textarea"), "A recoverable task");
    check(
      "choosing a task model recovers drafting without reopening the editor",
      !button("Draft with Manvi").matches(":disabled"),
    );
    editor()
      .querySelectorAll(".field-picks button")
      .forEach((el) => {
        el.click();
      });
    await settle();
    const emptySelectionWrites = enhancementWrites.length;
    editor()
      .querySelector(".notes-label textarea")
      .dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", ctrlKey: true, bubbles: true }));
    await settle();
    // Unticking every field is a choice, not a missing model: the shortcut
    // refuses it rather than filling the fields from the notes instead.
    check(
      "empty field selection cannot widen through the keyboard shortcut",
      button("Draft with Manvi").matches(":disabled") &&
        enhancementWrites.length === emptySelectionWrites &&
        editor().querySelector(".notes-label textarea").value === "A recoverable task",
    );
    blankConfiguration = false;
    await click("Close task details");

    // ---- One-line entry -------------------------------------------------
    // Adding a task used to mean opening a sheet with twenty controls. This
    // is the LiquiTask shape: one line, parsed as you type, Enter commits.
    const quickAdd = () => root.querySelector('[data-testid="task-quick-add"] input');
    const quickPreview = () => root.querySelector('[data-testid="task-quick-add-preview"]');
    const chips = () =>
      [...(quickPreview()?.querySelectorAll(".gp-chip") ?? [])].map((el) => el.textContent.trim());
    const enter = (el, extra = {}) => {
      el.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true, ...extra }),
      );
    };
    quickAdd().focus();
    await change(
      quickAdd(),
      "Ship the release notes !high #docs #release @ada ~feature :: with the changelog",
    );
    check(
      "quick add parses markers into fields while typing",
      chips().includes("High") &&
        chips().includes("feature") &&
        chips().includes("ada") &&
        chips().includes("docs") &&
        chips().includes("release") &&
        chips().includes("notes") &&
        chips().includes("Ship the release notes"),
    );
    check(
      "quick add keeps markers out of the title",
      !chips()[0].includes("!high") && !chips()[0].includes("#docs"),
    );
    const beforeQuick = tasks.length;
    enter(quickAdd());
    await settle(250);
    const added = tasks.find((task) => task.title === "Ship the release notes");
    check(
      "quick add creates the task the preview promised",
      tasks.length === beforeQuick + 1 &&
        Boolean(added) &&
        added.priority === 1 &&
        added.kind === "feature" &&
        added.owner === "ada" &&
        [...added.labels].sort().join(",") === "docs,release" &&
        added.description === "with the changelog" &&
        quickAdd().value === "",
    );
    await change(quickAdd(), "#orphan @nobody !urgent");
    check(
      "markers with no title refuse to become a task",
      quickPreview().textContent.includes("Markers alone do not make a task") &&
        button("Add", root.querySelector('[data-testid="task-quick-add"]')).disabled,
    );
    enter(quickAdd());
    await settle(150);
    check("a refused quick add writes nothing", tasks.length === beforeQuick + 1);
    await change(quickAdd(), "Investigate the flake !2 #ci");
    enter(quickAdd(), { shiftKey: true });
    await wait(editor);
    check(
      "shift-enter hands the parsed line to the editor instead of saving",
      field("Title").value === "Investigate the flake" &&
        tasks.length === beforeQuick + 1 &&
        !editor().querySelector(".sheet-tabs"),
    );
    // A draft used to fold these behind a "Schedule and labels" switch. Two
    // columns give it room, so what the line filled in is simply on screen.
    check(
      "an expanded quick add shows the fields it already filled in",
      field("Priority")?.value === "2" &&
        Boolean(field("Labels")) &&
        field("Labels").getClientRects().length > 0 &&
        editor().textContent.includes("ci"),
    );
    confirmAnswer = true;
    await click("Close task details");
    await settle();
    // A key reaches the board through whatever holds focus. This focused a
    // column, which is not focusable, and dispatched on `document`, which the
    // board's handler never accepts — so it passed only when focus happened to
    // be in quick add already, and never exercised the shortcut.
    const boardCard = root.querySelector("[data-task-card]");
    boardCard?.focus();
    const startedElsewhere = Boolean(boardCard) && document.activeElement === boardCard;
    boardCard?.dispatchEvent(new KeyboardEvent("keydown", { key: "a", bubbles: true }));
    await settle();
    check(
      "the a shortcut puts the cursor in quick add",
      startedElsewhere && document.activeElement === quickAdd(),
    );
    await change(quickAdd(), "");

    // ---- Quick add, with the model ---------------------------------------
    // Drafting saves exactly what the manual mode saves, then asks for a title
    // and description to review. It never invents a task, and it never writes
    // before it has asked whatever it needs to ask.
    const modeGroup = () => root.querySelector('[aria-label="What Return does with this line"]');
    const modeButton = (label) =>
      [...(modeGroup()?.querySelectorAll("button") ?? [])].find(
        (el) => el.textContent.trim() === label,
      );
    const planLine = () => root.querySelector('[data-testid="task-quick-add-plan"]');
    const enhanceSheet = () => document.querySelector('[aria-labelledby="quick-enhance-title"]');
    check(
      "quick add offers a drafting mode, off until it is chosen",
      Boolean(modeGroup()) &&
        Boolean(modeButton("Manual")) &&
        Boolean(modeButton("Draft")) &&
        modeButton("Manual")?.getAttribute("aria-pressed") === "true" &&
        modeButton("Draft")?.getAttribute("aria-pressed") === "false" &&
        !planLine(),
    );
    quickAdd().focus();
    await change(quickAdd(), "Ship the second release notes !high #docs @ada ~feature");
    const manualChips = chips().join("|");
    modeButton("Draft")?.click();
    await settle(80);
    quickAdd().focus();
    await change(quickAdd(), "Ship the second release notes !high #docs @ada ~feature");
    check(
      "the drafting mode changes nothing about what the line means",
      chips().join("|") === manualChips &&
        modeButton("Draft")?.getAttribute("aria-pressed") === "true",
    );
    const beforeDraftTasks = tasks.length;
    const beforeDraftWrites = enhancementWrites.length;
    check(
      "the drafting mode says what it will write, before it writes anything",
      Boolean(planLine()) &&
        planLine().textContent.includes("Saves this line now") &&
        tasks.length === beforeDraftTasks &&
        enhancementWrites.length === beforeDraftWrites,
    );
    enter(quickAdd());
    await settle(400);
    const draftedTask = tasks.find((task) => task.title === "Ship the second release notes");
    check(
      "a drafted quick add saves the typed line first, exactly as the manual mode would",
      Boolean(draftedTask) &&
        draftedTask.priority === 1 &&
        draftedTask.kind === "feature" &&
        draftedTask.owner === "ada" &&
        [...draftedTask.labels].join(",") === "docs",
    );
    // The card on the board carries the reader's own words. There is no window
    // in which a placeholder title exists, because a line with no title is
    // refused in this mode exactly as it is in the other.
    check(
      "the drafted card carries the typed title, never a placeholder",
      Boolean(card(draftedTask?.id)) &&
        card(draftedTask.id).textContent.includes("Ship the second release notes"),
    );
    await wait(() => Boolean(enhanceSheet()));
    check(
      "a drafted quick add opens the review surface and starts the model there",
      Boolean(enhanceSheet()) &&
        enhancementWrites.some(
          (write) => write.method === "enhancements.create" && write.task_id === draftedTask?.id,
        ),
    );
    // `EnhancementField` is title|description, so the marker fields are out of
    // scope by type rather than by a rule applied afterwards.
    const draftCreate = enhancementWrites
      .filter(
        (write) => write.method === "enhancements.create" && write.task_id === draftedTask?.id,
      )
      .at(-1);
    check(
      "the model is never asked for a field the markers own",
      Boolean(draftCreate) &&
        [...(draftCreate.fields ?? [])].sort().join(",") === "description,title",
    );
    const closeEnhance = () =>
      [...(enhanceSheet()?.querySelectorAll("button") ?? [])].find(
        (el) => el.getAttribute("aria-label") === "Close Quick Enhance",
      );
    closeEnhance()?.click();
    await settle(200);
    check(
      "closing the review leaves the drafted task on the board",
      Boolean(card(draftedTask?.id)) && !enhanceSheet(),
    );

    // Opening the sheet to read a task is not a request for one. The drafting
    // counter only rises, and every fresh sheet starts from zero, so a value
    // left standing from the run above would auto-start on whatever is opened
    // next — spending a model request nobody asked for. A task made a moment
    // ago is the honest subject here: no earlier attempt and no field lock can
    // make the refusal happen for some other reason.
    modeButton("Manual")?.click();
    await settle(60);
    quickAdd().focus();
    await change(quickAdd(), "Read this one without drafting");
    enter(quickAdd());
    await settle(300);
    const readOnly = tasks.find((task) => task.title === "Read this one without drafting");
    const beforeReadWrites = enhancementWrites.length;
    confirmAnswer = true;
    if (readOnly) {
      await openMenu(readOnly.id);
      button("Quick Enhance", menu())?.click();
      await wait(() => Boolean(enhanceSheet()));
      await settle(400);
    }
    check(
      "opening Quick Enhance to read a task never starts a run of its own",
      Boolean(readOnly) && Boolean(enhanceSheet()) && enhancementWrites.length === beforeReadWrites,
    );

    // A different task is a different sheet. It loads its task once, on mount,
    // so swapping the id under a live instance would leave the reader reading
    // the previous task while the drafting request is aimed at the new one.
    modeButton("Draft")?.click();
    await settle(60);
    quickAdd().focus();
    await change(quickAdd(), "Rotate the signing key");
    enter(quickAdd());
    await settle(500);
    const swapped = tasks.find((task) => task.title === "Rotate the signing key");
    await wait(() => Boolean(enhanceSheet()?.textContent.includes("Rotate the signing key"))).catch(
      () => {},
    );
    check(
      "drafting while a review is open moves the review onto the new task",
      Boolean(swapped) &&
        Boolean(enhanceSheet()?.textContent.includes("Rotate the signing key")) &&
        !enhanceSheet()?.textContent.includes("Read this one without drafting") &&
        enhancementWrites.some(
          (write) => write.method === "enhancements.create" && write.task_id === swapped?.id,
        ),
    );
    closeEnhance()?.click();
    await settle(200);
    modeButton("Manual")?.click();
    await settle(60);
    await change(quickAdd(), "");

    // ---- Board customization, and what it costs --------------------------
    const viewToggle = () => root.querySelector("[data-task-view-toggle]");
    const viewMenu = () => document.querySelector('[data-testid="task-view-menu"]');
    const columnToggle = (status) =>
      viewMenu().querySelector(`[data-task-column-toggle="${status}"]`);
    const hiddenNote = () => root.querySelector('[data-testid="task-hidden-columns"]');
    const columnEl = (status) => root.querySelector(`[data-task-column="${status}"]`);
    viewToggle().click();
    await settle();
    check(
      "the view menu offers every column and card field",
      [...viewMenu().querySelectorAll("[data-task-column-toggle]")].length === 5 &&
        [...viewMenu().querySelectorAll("[data-task-field-toggle]")].length === 5,
    );
    const backlogCount = root.querySelectorAll(
      '[data-task-column="backlog"] [data-task-card]',
    ).length;
    columnToggle("backlog").click();
    await settle();
    check(
      "hiding a column removes it from the board",
      !columnEl("backlog") && columnToggle("backlog").getAttribute("aria-checked") === "false",
    );
    // The count is asserted exactly, not as "contains a digit": the banner
    // exists to say how much work is out of sight, and a wrong number there is
    // the failure it was written to prevent. `backlogCount > 0` is asserted
    // rather than used to skip, so a fixture that stopped seeding Backlog turns
    // this red instead of quietly passing on the empty branch.
    const hiddenCount = Number(hiddenNote()?.textContent.match(/\d+/)?.[0]);
    check(
      "a hidden column reports the work it is hiding, with an exact count",
      Boolean(hiddenNote()) &&
        hiddenNote().textContent.includes("hidden from this board") &&
        backlogCount > 0 &&
        hiddenCount === backlogCount,
    );
    for (const status of ["ready", "in_progress", "review", "done"]) {
      columnToggle(status).click();
      await settle();
    }
    // `>= 1` passed whether the toggle refused or reset every column back on,
    // which is why the reset survived: exactly one column may still stand, and
    // the control that would remove it has to be visibly closed, not merely inert.
    check(
      "the board refuses to hide its last column, and closes that control",
      [...viewMenu().querySelectorAll('[data-task-column-toggle][aria-checked="true"]')].length ===
        1 &&
        columnToggle("done").disabled === true &&
        columnToggle("done").getAttribute("aria-checked") === "true" &&
        Boolean(columnToggle("done").title) &&
        root.querySelectorAll("[data-task-column]").length >= 1,
    );
    check(
      "every other column is still free to come back",
      ["backlog", "ready", "in_progress", "review"].every(
        (status) => columnToggle(status).disabled === false,
      ),
    );
    viewMenu().querySelector('[data-task-field-toggle="repo"]').click();
    await settle();
    check(
      "card fields are a choice the card obeys",
      viewMenu().querySelector('[data-task-field-toggle="repo"]').getAttribute("aria-checked") ===
        "false",
    );
    button("Reset board view", viewMenu()).click();
    await settle();
    check(
      "reset restores every column and field",
      root.querySelectorAll("[data-task-column]").length === 5 &&
        !hiddenNote() &&
        [...viewMenu().querySelectorAll('[data-task-field-toggle][aria-checked="true"]')].length ===
          5,
    );
    check(
      "reset puts the board back to most urgent first",
      viewMenu()
        .querySelector('[data-task-order-option="priority"]')
        ?.getAttribute("aria-checked") === "true",
    );
    // The keyboard and drag checks below move cards within a column.
    viewMenu().querySelector('[data-task-order-option="board"]').click();
    await settle();
    viewToggle().click();
    await settle();
    await untilGone(viewMenu);
    check(
      "the view menu closes without leaving the board changed",
      !viewMenu() && root.querySelectorAll("[data-task-column]").length === 5,
    );

    // ---- The archive, and what it is willing to claim --------------------
    const archive = () => root.querySelector('[data-testid="task-archive"]');
    const archiveRows = () => [...root.querySelectorAll('[data-testid="task-archive-row"]')];
    const archiveSummaryText = () =>
      root
        .querySelector('[data-testid="task-archive-summary"]')
        ?.textContent.replace(/\s+/g, " ")
        .trim();
    const archiveToggle = () =>
      [...root.querySelectorAll("header button")].find(
        (el) => el.getAttribute("aria-label") === "Archive",
      );
    // Counted from the fixture rather than written as a literal: earlier
    // checks move tasks between columns and delete some, so a hard-coded
    // total would measure this block's position in the script, not the archive.
    const archivedCount = () =>
      tasks.filter((task) => !deleted.has(task.id) && task.archived).length;
    const expected = archivedCount();
    check(
      "the board badges the server's archived total, not a page of it",
      expected > 30 && archiveToggle()?.textContent.trim() === String(expected),
    );
    // The dock has its own search, so the board's must not narrow the badge:
    // a filtered board advertising fewer archived tasks misreports the archive.
    {
      const boardSearch = root.querySelector('[aria-label="Search tasks"]');
      await change(boardSearch, "Ready task 01");
      await settle(400);
      const narrowed = archiveToggle()?.textContent.trim();
      await change(boardSearch, "");
      await settle(400);
      check(
        "the archive badge counts the scope's archive whatever the board search",
        narrowed === String(expected) && archiveToggle()?.textContent.trim() === String(expected),
      );
    }
    // dc-store schema 11: Done and archived are separate. Archived Done work
    // is off the board, and the Done column holds only what is not archived.
    check(
      "archived work is not drawn in the Done column",
      tasks
        .filter((task) => task.archived && !deleted.has(task.id))
        .every((task) => !card(task.id)),
    );
    archiveToggle().click();
    await settle(200);
    await wait(() => archiveRows().length > 0);
    check(
      "the archive opens on the archived tasks for this scope",
      Boolean(archive()) && archiveRows().length === 30,
    );
    check(
      "the archive lists the most recently completed first, stamped with it",
      archiveRows()[0].getAttribute("data-card-id") ===
        [...tasks]
          .filter((task) => task.archived && !deleted.has(task.id))
          .sort((a, b) => (b.completed_at ?? 0) - (a.completed_at ?? 0))[0].id &&
        archiveRows()[0]
          .querySelector('[data-testid="task-archive-stamp"]')
          ?.textContent.startsWith("Completed"),
    );
    // The panel is named Archive and offers Restore. Until this line it never
    // said anywhere what puts a task in it, and the one place that came close
    // was the empty state — the single case a reader has no archived work to
    // ask about.
    check(
      "the archive says how a task gets into it, with rows on screen",
      archive().querySelector('[data-testid="task-archive-rule"]')?.textContent.trim() ===
        "Archive files a task away from the board in any column; Restore puts it back where it was.",
    );
    // The one number this panel must not get wrong. 30 rows on screen out of
    // 34 archived tasks has to read as both numbers, or a reader clears an
    // archive they have only partly seen.
    check(
      "a partly loaded archive says so, with both numbers",
      archiveSummaryText() ===
        `Showing 30 of ${expected} archived tasks. Load more to see the rest.`,
    );
    // Load more extends the rows, so it scrolls with them: a fixed row outside
    // the scroller competed with the list for the panel's height.
    {
      const more = button("Load more", archive()),
        list = archive().querySelector(".entries");
      check(
        "Load more sits inside the row scroller, after the last row",
        Boolean(more) &&
          list.contains(more) &&
          list.lastElementChild === more &&
          archiveRows().at(-1).compareDocumentPosition(more) === Node.DOCUMENT_POSITION_FOLLOWING,
      );
    }
    button("Load more", archive()).click();
    await settle(200);
    check(
      "Load more grows the page instead of replacing it",
      archiveRows().length === expected && archiveSummaryText() === `${expected} archived tasks.`,
    );
    check(
      "Load more is gone once the store says there is no next page",
      !button("Load more", archive()),
    );
    // "Select all" over a paged list would claim rows the dock has not loaded;
    // the head says how many it means and selects exactly those.
    {
      const head = archive().querySelector(".list-head");
      const all = head.querySelector('input[type="checkbox"]');
      all.click();
      await settle();
      const picked = archiveRows().filter(
        (row) => row.querySelector('input[type="checkbox"]').checked,
      ).length;
      check(
        "the select-all head names the loaded count and selects exactly those rows",
        head.textContent.replace(/\s+/g, " ").trim() === `Select the ${expected} loaded` &&
          picked === expected &&
          archive().querySelector(".actions")?.textContent.includes(`${expected} selected`),
      );
      button("Clear", archive().querySelector(".actions")).click();
      await settle();
      check(
        "Clear empties the archive selection and takes its actions away",
        !archive().querySelector(".actions") &&
          archiveRows().every((row) => !row.querySelector('input[type="checkbox"]').checked) &&
          all.checked === false,
      );
    }
    // A restore is the board's own update, so it must land in the board's
    // confirm dialog rather than writing straight through.
    archiveRows()[0].querySelector('input[type="checkbox"]').click();
    await settle();
    archiveRows()[1].querySelector('input[type="checkbox"]').click();
    await settle();
    // ft-30d0d11d: Cmd-Tab away and back. A blur pauses loads; it must not
    // reset the page or the selection the reader built over several pages.
    {
      const checked = () =>
        archiveRows()
          .filter((row) => row.querySelector('input[type="checkbox"]').checked)
          .map((row) => row.getAttribute("data-card-id"));
      const chosen = checked(),
        rowsBefore = archiveRows().length;
      window.dispatchEvent(new Event("blur"));
      await settle(400);
      check(
        "a window blur and return keep the archive's selection and loaded pages",
        chosen.length === 2 &&
          checked().join() === chosen.join() &&
          archiveRows().length === rowsBefore,
      );
    }
    // The defect this panel was reported for, measured rather than asserted
    // about the stylesheet. With the rows loaded, the Restore/Delete bar used
    // to render ~107px below the panel's own fold at scroll top: ticking a
    // checkbox changed nothing a reader could see, and there was no cue to
    // scroll. Both ends of the bar must be inside the panel's visible box,
    // and must stay there with the list scrolled to its end.
    const visibleIn = (el, within) => {
      const a = el.getBoundingClientRect(),
        b = within.getBoundingClientRect();
      return a.top >= b.top - 1 && a.bottom <= b.bottom + 1 && a.height > 0;
    };
    const actionBar = () => archive().querySelector(".actions");
    const entries = () => archive().querySelector(".entries");
    check(
      "selecting a row shows the actions it enables, without scrolling first",
      Boolean(actionBar()) &&
        visibleIn(actionBar(), archive()) &&
        actionBar().textContent.includes("Restore") &&
        actionBar().textContent.includes("Delete"),
    );
    entries().scrollTop = entries().scrollHeight;
    await settle(80);
    // Both are siblings of the scroller, never inside it: on macOS
    // `bg-surface` is a 50%-alpha material, and a row sliding under a
    // half-transparent bar puts a task title and that bar's own label in the
    // same pixels. Out here `.entries` clips its rows, so nothing can reach
    // them — which is a containment fact, not a geometric one. A scrolled-off
    // row keeps a rect that still intersects the bar's band while being
    // painted nowhere, so overlap is the wrong thing to measure.
    const listHead = () => archive().querySelector(".list-head");
    check(
      "the actions and the select-all head stay put while the rows scroll",
      visibleIn(actionBar(), archive()) &&
        visibleIn(listHead(), archive()) &&
        !entries().contains(listHead()) &&
        !entries().contains(actionBar()) &&
        archiveRows().every((row) => entries().contains(row)),
    );
    // One scroller. Two nested ones with independent caps is what pushed the
    // action bar out: the row list won the panel's height and the actions
    // went below a fold the panel itself reported as absent.
    check(
      "the panel scrolls its rows and nothing else",
      entries().scrollHeight > entries().clientHeight &&
        archive().scrollHeight <= archive().clientHeight + 1,
    );
    entries().scrollTop = 0;
    await settle(60);
    const restored = archiveRows()
      .slice(0, 2)
      .map((row) => row.getAttribute("data-card-id"));
    const restoredRevisions = restored.map((id) => tasks.find((task) => task.id === id)?.revision);
    button("Restore", archive()).click();
    await settle(150);
    const restoreDialog = document.querySelector('[role="dialog"][aria-label="Update tasks"]');
    check("restoring goes through the board's confirm-and-retry dialog", Boolean(restoreDialog));
    button("Update 2 tasks", restoreDialog).click();
    await settle(250);
    button("Done", restoreDialog).click();
    await settle(250);
    // Restore clears the flag and nothing else: a Done task comes back to
    // Done, which is the column it was archived from.
    check(
      "a restored task leaves the archive and returns to its own column, status unchanged",
      restored.every((id) => {
        const task = tasks.find((item) => item.id === id);
        return task?.status === "done" && task.archived === false;
      }) &&
        restored.every(
          (id, at) => tasks.find((task) => task.id === id)?.revision === restoredRevisions[at] + 1,
        ) &&
        archiveRows().every((row) => !restored.includes(row.getAttribute("data-card-id"))) &&
        restored.every((id) => Boolean(card(id)?.closest('[data-task-column="done"]'))),
    );
    // The pages already loaded are re-read in place: the reader who scrolled
    // to the second page keeps both, against the new total.
    check(
      "a restore refreshes the loaded pages in place, against the new total",
      archiveToggle().textContent.trim() === String(expected - 2) &&
        archiveRows().length === expected - 2 &&
        archiveSummaryText() === `${expected - 2} archived tasks.`,
    );
    await change(
      archive().querySelector('[aria-label="Search archived tasks"]'),
      "Completed task 30",
    );
    await settle(350);
    check(
      "the archive searches archived work without touching the board's search",
      archiveRows().length === 1 && root.querySelector('[aria-label="Search tasks"]').value === "",
    );
    // The archive had its own copy of the defect: it too sent `is:bug` to the
    // store as the words "is" and "bug".
    const archiveSearch = archive().querySelector('[aria-label="Search archived tasks"]');
    await change(archiveSearch, "");
    await settle(350);
    listQueries.length = 0;
    await change(archiveSearch, "is:feature Completed task 30");
    await settle(350);
    check(
      "the archive applies filters itself and sends the store only the words",
      archiveRows().length === 1 &&
        listQueries.includes("Completed task 30") &&
        !listQueries.some((query) => query.includes("is:")),
    );
    await change(archiveSearch, "is:bug");
    await settle(350);
    check(
      "an archive filter nothing matches says so instead of listing everything",
      archiveRows().length === 0 && archive().textContent.includes("No archived tasks match"),
    );
    listQueries.length = 0;
    await change(archiveSearch, "is:feature");
    await settle(350);
    check(
      "adding a filter to the archive's words does not re-read the store",
      listQueries.length === 0 || listQueries.every((query) => query === ""),
    );
    await change(archiveSearch, "priority:huge");
    await settle(350);
    check(
      "the archive reports an unreadable filter",
      archive()
        .querySelector('[data-testid="task-archive-query-problems"]')
        ?.textContent.includes("priority:huge"),
    );
    await change(archive().querySelector('[aria-label="Search archived tasks"]'), "");
    await settle(350);
    // ---- The Deleted view: restore a deleted task with its id ------------
    // One that was not archived, so restoring it leaves the archive's count alone.
    const gone = tasks.find((task) => deleted.has(task.id) && !task.archived);
    if (!gone) throw Error("The Deleted view checks need a task an earlier block deleted");
    archive().querySelector('[data-testid="task-archive-view-deleted"]').click();
    await settle(250);
    await wait(() => archiveRows().length > 0);
    check(
      "the Deleted view lists deleted tasks, and only those",
      archiveRows().some((row) => row.getAttribute("data-card-id") === gone.id) &&
        archiveRows().every((row) => deleted.has(row.getAttribute("data-card-id"))) &&
        archiveSummaryText().includes("deleted task"),
    );
    const goneRow = archiveRows().find((row) => row.getAttribute("data-card-id") === gone.id);
    goneRow.querySelector('input[type="checkbox"]').click();
    await settle();
    check(
      "the Deleted view offers Restore and no second Delete",
      Boolean(archive().querySelector('[data-testid="task-archive-restore"]')) &&
        !button("Delete", archive().querySelector(".actions")),
    );
    archive().querySelector('[data-testid="task-archive-restore"]').click();
    await settle(400);
    check(
      "restoring a deleted task brings the same id back, checked against its deletion's revision",
      !deleted.has(gone.id) &&
        restoreWrites.some(
          (write) => write.id === gone.id && write.expected_revision === gone.revision - 1,
        ) &&
        archiveRows().every((row) => row.getAttribute("data-card-id") !== gone.id),
    );
    archive().querySelector('[data-testid="task-archive-view-archived"]').click();
    await settle(250);
    await wait(() => archiveRows().length > 0);
    // A backgrounded window defers the query, the way the Inbox does. What it
    // must not do is answer it: an unread archive saying "No archived tasks
    // in this scope" underneath a header badge reading 34 is a check that
    // could not run reporting the same result as one that ran and passed.
    archiveToggle().click();
    await settle();
    // Through harness/hostOverrides.js, which tasks.html loads before any module.
    window.__gpStubs.set("hidden", true);
    document.dispatchEvent(new Event("visibilitychange"));
    archiveToggle().click();
    await settle(250);
    check(
      "a backgrounded window never reports an unread archive as an empty one",
      Boolean(archive()) &&
        archiveRows().length === 0 &&
        !archiveSummaryText().includes("No archived tasks") &&
        archiveSummaryText().includes("have not loaded yet") &&
        archiveSummaryText().includes("Paused while this window is in the background") &&
        archiveToggle().textContent.trim() === String(expected - 2),
    );
    window.__gpStubs.clear("hidden");
    document.dispatchEvent(new Event("visibilitychange"));
    await wait(() => archiveRows().length > 0);
    check(
      "returning to the foreground loads the archive without a manual refresh",
      archiveRows().length === Math.min(30, expected - 2) &&
        !archiveSummaryText().includes("have not loaded yet"),
    );

    archiveToggle().click();
    await settle();
    check(
      "the archive closes and leaves the board as it was",
      !archive() && root.querySelectorAll("[data-task-column]").length === 5,
    );

    // ---- Archiving a task -------------------------------------------------
    // The report this block exists for: a panel called Archive, a Restore
    // inside it, and no Archive verb anywhere in the product. Since dc-store
    // schema 11 the verb sets the task's own flag; it no longer moves it.
    const archiveRow = () =>
      [...menu().querySelectorAll("button")].find((el) => el.dataset.menuId === "archive");
    const of = (id) => tasks.find((task) => task.id === id);
    // Taken from the board as it stands, not written as literals: earlier
    // blocks in this script delete tasks and move others between columns, so
    // a hard-coded id would be measuring this block's position in the script.
    const onBoardIn = (status) =>
      [...root.querySelectorAll(`[data-task-column="${status}"] [data-task-card]`)].map((el) =>
        el.getAttribute("data-card-id"),
      );
    // Archived cards leave the board, so never one a later block opens by id.
    const [first, second, third] = onBoardIn("ready").filter(
      (id) => !["task-11", "task-31", "task-32"].includes(id),
    );
    if (!first || !second || !third)
      throw Error("Archive checks need three Ready cards on the board");
    await openMenu(first);
    check(
      "a card's own menu offers Archive, and says it keeps the status",
      Boolean(archiveRow()) &&
        !archiveRow().disabled &&
        archiveRow().textContent.includes("Archive") &&
        archiveRow().textContent.includes("Keeps status"),
    );
    const beforeArchive = archivedCount(),
      firstRevision = of(first).revision;
    archiveRow().click();
    await settle(350);
    check(
      "Archive files a Ready task away without moving it to Done or opening a dialog",
      of(first).status === "ready" &&
        of(first).archived === true &&
        of(first).revision === firstRevision + 1 &&
        !document.querySelector('[role="dialog"]') &&
        Number(archiveToggle().textContent.trim()) === beforeArchive + 1 &&
        !card(first),
    );

    // The bulk half. An archived task is off the board, so the selection
    // cannot mix the two here; `taskMenu.test.ts` holds that case.
    if (root.querySelector(".selection")) await click("Clear task selection");
    await selectCard(second);
    await selectCard(third);
    const bulkButton = () => root.querySelector('[data-testid="task-archive-selected"]');
    const before = { second: of(second).revision, third: of(third).revision };
    check(
      "the selection bar offers Archive beside Delete",
      Boolean(bulkButton()) &&
        !bulkButton().disabled &&
        root
          .querySelector('[aria-label="Selected task actions"]')
          .textContent.includes("2 selected"),
    );
    check(
      "the enabled Archive says it keeps each task's status, and does not claim they are already archived",
      bulkButton().title.includes("keeping their status") &&
        !bulkButton().title.includes("Already archived"),
    );
    bulkButton().click();
    await settle(450);
    check(
      "bulk Archive files each task away once, keeping its status",
      [second, third].every(
        (id) => of(id).archived === true && of(id).status === "ready" && !card(id),
      ) &&
        of(second).revision === before.second + 1 &&
        of(third).revision === before.third + 1 &&
        Number(archiveToggle().textContent.trim()) === beforeArchive + 3,
    );
    if (root.querySelector(".selection")) await click("Clear task selection");

    // ---- The fuller right-click menu ------------------------------------
    await openMenu("task-11");
    const labels = () => [...menu().querySelectorAll("button")].map((el) => el.textContent.trim());
    const wanted = [
      "Move to…",
      "Set priority…",
      "Due…",
      "Owner…",
      "Labels…",
      "Send to agent…",
      "Copy…",
    ];
    const missingRows = wanted.filter((name) => !labels().some((text) => text.includes(name)));
    check(
      `the menu offers schedule, owner, labels and an agent handoff${missingRows.length ? ` (missing ${missingRows.join(", ")} of ${labels().join(" / ")})` : ""}`,
      missingRows.length === 0,
    );
    button("Set priority…", menu()).click();
    await settle();
    const currentPriority = [...menu().querySelectorAll('[role="menuitemcheckbox"]')].find(
      (el) => el.getAttribute("aria-checked") === "true",
    );
    check(
      "a value submenu lists every choice and marks the current one",
      [...menu().querySelectorAll('[role="menuitemcheckbox"]')].length === 4 &&
        Boolean(currentPriority) &&
        currentPriority.textContent.includes("Urgent") &&
        currentPriority.disabled,
    );
    menu().dispatchEvent(
      new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
    );
    await settle();
    await openMenu("task-11");
    button("Due…", menu()).click();
    await settle();
    button("Tomorrow", menu()).click();
    await settle(200);
    check(
      "the menu can schedule a task without opening it",
      Number.isFinite(tasks.find((task) => task.id === "task-11").due_at),
    );
    await openMenu("task-11");
    button("Labels…", menu()).click();
    await settle();
    const firstLabel = [...menu().querySelectorAll('[role="menuitemcheckbox"]')][0];
    const labelText = firstLabel?.textContent.trim();
    firstLabel?.click();
    await settle(200);
    check(
      "the menu toggles a label in place",
      tasks.find((task) => task.id === "task-11").labels.includes(labelText),
    );
    if (menu()) {
      menu().dispatchEvent(
        new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
      );
      await settle();
    }

    // ---- Bulk edits from the selection bar, and undo ----------------------
    try {
      const undoStrip = () => root.querySelector('[data-testid="task-undo"]');
      const of = (id) => tasks.find((task) => task.id === id);
      const pick = async (id) => {
        card(id).dispatchEvent(new MouseEvent("click", { bubbles: true, ctrlKey: true }));
        await settle();
      };
      if (root.querySelector(".selection")) await click("Clear task selection");
      await pick("task-31");
      await pick("task-32");
      await untilGone(menu);
      root.querySelector('[data-testid="task-selection-change"]')?.click();
      await settle();
      const rows = () =>
        [...(menu()?.querySelectorAll("button") ?? [])].map((el) => el.textContent.trim());
      check(
        "the selection bar opens status, label, priority, owner and due changes for the whole selection",
        ["Move to…", "Labels…", "Set priority…", "Owner…", "Due…"].every((name) =>
          rows().some((text) => text.includes(name)),
        ),
      );
      const before = ["task-31", "task-32"].map((id) => ({
        id,
        labels: [...of(id).labels],
        revision: of(id).revision,
      }));
      button("Labels…", menu()).click();
      await settle();
      const bulkRow = [...menu().querySelectorAll('[role="menuitemcheckbox"]')].find(
        (el) => !before.some((entry) => entry.labels.includes(el.textContent.trim())),
      );
      const bulkLabel = bulkRow?.textContent.trim();
      bulkRow?.click();
      await wait(() => ["task-31", "task-32"].every((id) => of(id).labels.includes(bulkLabel)));
      if (menu()) {
        menu().dispatchEvent(
          new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
        );
        await settle();
      }
      check(
        "a bulk label lands on every selected task in one revision each",
        before.every((entry) => of(entry.id).revision === entry.revision + 1),
      );
      check(
        "the board offers to undo the bulk change it just wrote, and names it",
        undoStrip()?.textContent.includes(`Added label “${bulkLabel}” to 2 tasks`),
      );
      button("Undo", undoStrip()).click();
      await wait(() => ["task-31", "task-32"].every((id) => !of(id).labels.includes(bulkLabel)));
      check(
        "Undo puts back each task's own labels with a revision-checked write",
        before.every(
          (entry) =>
            JSON.stringify(of(entry.id).labels) === JSON.stringify(entry.labels) &&
            of(entry.id).revision === entry.revision + 2,
        ),
      );
      check("an undo is not offered for undo again", !undoStrip());
      await untilGone(menu);
      root.querySelector('[data-testid="task-selection-change"]')?.click();
      await settle();
      menuRow("Move to…").click();
      await settle();
      menuRow("Backlog").click();
      await wait(() => ["task-31", "task-32"].every((id) => of(id).status === "backlog"));
      check(
        "a bulk move from the selection bar moves every selected task",
        Boolean(card("task-31")?.closest('[data-task-column="backlog"]')),
      );
      card("task-31").dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "z",
          metaKey: true,
          ctrlKey: true,
          bubbles: true,
          cancelable: true,
        }),
      );
      await wait(() => ["task-31", "task-32"].every((id) => of(id).status === "ready"));
      check(
        "Command- or Control-Z undoes the last board change from the keyboard",
        Boolean(card("task-31")?.closest('[data-task-column="ready"]')) && !undoStrip(),
      );
      // Archive sets the flag; its undo clears it, and the status never moved.
      root.querySelector('[data-testid="task-archive-selected"]').click();
      await settle();
      await wait(() => ["task-31", "task-32"].every((id) => of(id).archived === true));
      check(
        "bulk Archive offers its own undo",
        undoStrip()?.textContent.includes("Archived 2 tasks"),
      );
      button("Undo", undoStrip()).click();
      await wait(() => ["task-31", "task-32"].every((id) => of(id).archived === false));
      await wait(() => card("task-32"));
      check(
        "undoing an archive returns each task to the column it left",
        Boolean(card("task-32")?.closest('[data-task-column="ready"]')) &&
          of("task-32").status === "ready",
      );
      // An undo never reverts work someone did after the change.
      if (root.querySelector(".selection")) await click("Clear task selection");
      await pick("task-31");
      await pick("task-32");
      root.querySelector('[data-testid="task-archive-selected"]').click();
      await wait(() => of("task-32").archived === true && of("task-31").archived === true);
      const edited = of("task-32");
      tasks = [
        ...tasks.filter((task) => task.id !== "task-32"),
        { ...edited, title: "Edited elsewhere", revision: edited.revision + 1 },
      ];
      button("Undo", undoStrip()).click();
      await wait(() => of("task-31").archived === false);
      await settle(100);
      check(
        "Undo is refused for a task edited since, says so, and still undoes the rest",
        of("task-32").archived === true &&
          of("task-32").title === "Edited elsewhere" &&
          of("task-31").archived === false &&
          root.textContent.includes("changed while you were moving it"),
      );
      if (root.querySelector(".selection")) await click("Clear task selection");
    } catch (error) {
      check(`the bulk edits and undo checks ran to the end (${error.message})`, false);
    }

    // ---- Filing a task as a GitHub issue ----------------------------------
    {
      // Only the prompt the store still holds is open. A dismissed dialog lingers in the DOM for its fade-out, and WebKit runs that fade
      // longer than Chrome does, so a bare DOM lookup finds the previous task's dialog and answers it.
      const livePrompt = (title) =>
        get(promptState)?.options.title === title
          ? [...document.querySelectorAll('[role="dialog"]')]
              .filter((node) => node.getAttribute("aria-label") === title)
              .at(-1)
          : undefined;
      const issuePrompt = () => livePrompt("Create GitHub issue");
      // By its stem: a selection's row reads "Create 2 GitHub issues…".
      const issueRow = () =>
        menu() &&
        [...menu().querySelectorAll("button")].find((el) =>
          /^Create (\d+ )?GitHub issues?…/.test(el.textContent.trim()),
        );
      const labelsOf = (id) => tasks.find((task) => task.id === id).labels;
      const writesBefore = writes.length;
      await openMenu("task-20");
      check(
        "a card's menu offers Create GitHub issue",
        Boolean(issueRow()) && !issueRow().disabled,
      );
      issueRow().click();
      await wait(() => Boolean(issuePrompt()));
      const promptText = issuePrompt().textContent;
      check(
        "the confirmation names the task, the repository and the checkout its remote is read from",
        promptText.includes("Ready task 11") &&
          promptText.includes("GitHub remote of GitPulse") &&
          promptText.includes("/fixture/GitPulse") &&
          promptText.includes("inferred"),
      );
      check("nothing is published before the reader confirms", issueCalls.length === 0);
      button("Create issue", issuePrompt()).click();
      await wait(() => labelsOf("task-20").includes("issue-77"));
      await settle(100);
      const sent = issueCalls[0];
      check(
        `the issue is filed through the guarded command on the task's own checkout (sent ${JSON.stringify(sent && { repoPath: sent.repoPath, title: sent.title, labels: sent.labels })})`,
        issueCalls.length === 1 &&
          sent.repoPath === "/fixture/GitPulse" &&
          sent.title === "Ready task 11" &&
          Array.isArray(sent.labels) &&
          sent.labels.length === 0,
      );
      check(
        "the issue body carries the description and no local path",
        sent.body.includes("Keep changes focused and verify the result.") &&
          !sent.body.includes("/fixture"),
      );
      check(
        "the task is linked to the new issue in one revision-checked write",
        writes.length === writesBefore + 1 &&
          writes.at(-1).id === "task-20" &&
          writes.at(-1).expected_revision === 1,
      );
      await openMenu("task-20");
      check(
        "a linked task names its issue instead of offering a duplicate",
        Boolean(issueRow()) &&
          issueRow().disabled &&
          issueRow().textContent.includes("Linked to #77"),
      );
      menu().dispatchEvent(
        new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
      );
      await settle();

      await openMenu("task-21");
      issueRow().click();
      await wait(() => Boolean(issuePrompt()));
      button("Cancel", issuePrompt()).click();
      await settle(150);
      check(
        "cancelling the confirmation files nothing and writes nothing",
        issueCalls.length === 1 &&
          writes.length === writesBefore + 1 &&
          !labelsOf("task-21").some((label) => label.startsWith("issue-")),
      );

      issueFailure = "gh: To get started with GitHub CLI, please run: gh auth login";
      await openMenu("task-22");
      issueRow().click();
      await wait(() => Boolean(issuePrompt()));
      button("Create issue", issuePrompt()).click();
      await settle(200);
      const alertText = [...root.querySelectorAll('[role="alert"]')]
        .map((node) => node.textContent)
        .join(" ");
      check(
        `a refused creation says so and links nothing (${alertText.slice(0, 160)})`,
        alertText.includes("Not created — “Ready task 13”") &&
          alertText.includes("gh auth login") &&
          writes.length === writesBefore + 1 &&
          !labelsOf("task-22").some((label) => label.startsWith("issue-")),
      );
      issueFailure = "";

      // ---- Several tasks in one run ----
      const boardAlert = () =>
        [...root.querySelectorAll('[role="alert"]')].map((node) => node.textContent).join(" ");
      const multiSelect = async (ids) => {
        if (root.querySelector('[aria-label="Selected task actions"]'))
          await click("Clear task selection");
        for (const id of ids) {
          card(id).dispatchEvent(new MouseEvent("click", { bubbles: true, ctrlKey: true }));
          await settle();
        }
      };
      const batchPrompt = () => livePrompt("Create GitHub issues");
      await multiSelect(["task-23", "task-24", "task-20"]);
      await openMenu("task-23");
      check(
        `a selection offers one run and counts the linked task it will skip (${issueRow()?.textContent.trim()})`,
        Boolean(issueRow()) &&
          !issueRow().disabled &&
          issueRow().textContent.includes("Create 2 GitHub issues") &&
          issueRow().textContent.includes("1 linked"),
      );
      const callsBeforeBatch = issueCalls.length;
      issueRow().click();
      await wait(() => Boolean(batchPrompt()));
      const batchText = batchPrompt().textContent;
      check(
        "the run asks once, listing every issue and the task it will not file",
        batchText.includes("Create 2 issues on GitHub?") &&
          batchText.includes("Ready task 14") &&
          batchText.includes("Ready task 15") &&
          batchText.includes("Not filed (1)") &&
          batchText.includes("Ready task 11 — already linked to #77") &&
          issueCalls.length === callsBeforeBatch,
      );
      button("Create 2 issues", batchPrompt()).click();
      await wait(() => labelsOf("task-24").some((label) => label.startsWith("issue-")));
      await settle(100);
      const batchCalls = issueCalls.slice(callsBeforeBatch);
      check(
        `the run files each task in board order and links each to its own issue (${batchCalls.map((call) => call.title).join(", ")})`,
        batchCalls.length === 2 &&
          batchCalls[0].title === "Ready task 14" &&
          batchCalls[1].title === "Ready task 15" &&
          labelsOf("task-23").includes(`issue-${77 + callsBeforeBatch}`) &&
          labelsOf("task-24").includes(`issue-${78 + callsBeforeBatch}`) &&
          labelsOf("task-20").filter((label) => label.startsWith("issue-")).length === 1,
      );

      // A refusal partway stops the run: nothing after it is filed.
      await multiSelect(["task-25", "task-26", "task-27"]);
      await openMenu("task-25");
      const callsBeforeStop = issueCalls.length;
      issueFailure = "gh: HTTP 403: Resource not accessible";
      issueFailOnCall = callsBeforeStop + 2;
      issueRow().click();
      await wait(() => Boolean(batchPrompt()));
      button("Create 3 issues", batchPrompt()).click();
      await settle(300);
      check(
        `a refusal partway stops the run and says what was and was not filed (${boardAlert().slice(0, 200)})`,
        issueCalls.length === callsBeforeStop + 2 &&
          labelsOf("task-25").some((label) => label.startsWith("issue-")) &&
          !labelsOf("task-26").some((label) => label.startsWith("issue-")) &&
          !labelsOf("task-27").some((label) => label.startsWith("issue-")) &&
          boardAlert().includes("Not created — “Ready task 17”") &&
          boardAlert().includes("Stopped there; 1 more task was not filed."),
      );
      issueFailure = "";
      issueFailOnCall = 0;

      // Re-running the same selection resumes: the filed task is skipped.
      await multiSelect(["task-25", "task-26", "task-27"]);
      await openMenu("task-26");
      check(
        "re-running a stopped selection skips what it already filed",
        Boolean(issueRow()) &&
          issueRow().textContent.includes("Create 2 GitHub issues") &&
          issueRow().textContent.includes("1 linked"),
      );

      // Stop takes effect before the next creation, never mid-gh.
      holdIssue = true;
      const callsBeforeHold = issueCalls.length;
      issueRow().click();
      await wait(() => Boolean(batchPrompt()));
      button("Create 2 issues", batchPrompt()).click();
      await wait(
        () =>
          Boolean(root.querySelector('[data-testid="task-issue-progress"]')) &&
          issueCalls.length === callsBeforeHold + 1,
      );
      const progress = root.querySelector('[data-testid="task-issue-progress"]');
      const progressText = progress.textContent;
      button("Stop", progress).click();
      await settle();
      holdIssue = false;
      releaseIssue?.();
      await settle(300);
      check(
        `Stop finishes the creation in flight and files nothing more (${progressText.trim()}; ${boardAlert().slice(0, 160)})`,
        progressText.includes("Filing issue 1 of 2") &&
          issueCalls.length === callsBeforeHold + 1 &&
          labelsOf("task-26").some((label) => label.startsWith("issue-")) &&
          !labelsOf("task-27").some((label) => label.startsWith("issue-")) &&
          boardAlert().includes("Stopped as asked; 1 task was not filed."),
      );

      // gh can publish and then miss its deadline: that outcome is unknown,
      // and calling it "not created" would invite a duplicate.
      issueFailure = "gh timed out after 90s";
      await multiSelect(["task-27"]);
      await openMenu("task-27");
      issueRow().click();
      await wait(() => Boolean(issuePrompt()));
      button("Create issue", issuePrompt()).click();
      await settle(300);
      check(
        `a creation that hit its deadline is reported as unknown, with the title to look for (${boardAlert().slice(0, 200)})`,
        boardAlert().includes("Couldn't confirm whether “Ready task 18” was filed") &&
          boardAlert().includes("Check GitHub for an issue titled “Ready task 18”") &&
          !boardAlert().includes("Not created"),
      );
      issueFailure = "";

      // An issue created but not linked keeps a way to link it, even after
      // the board reloads, and linking it files nothing new.
      failIssueLinkOnce = true;
      await multiSelect(["task-28"]);
      await openMenu("task-28");
      issueRow().click();
      await wait(() => Boolean(issuePrompt()));
      const callsBeforeRelink = issueCalls.length;
      button("Create issue", issuePrompt()).click();
      await settle(300);
      const relinkBanner = () => root.querySelector('[data-testid="task-issue-relink"]');
      const createdNumber = 77 + callsBeforeRelink;
      check(
        `a created issue the task could not be linked to stays linkable (${relinkBanner()?.textContent.trim()})`,
        Boolean(relinkBanner()) &&
          relinkBanner().textContent.includes(`#${createdNumber}`) &&
          boardAlert().includes(
            `Created issue #${createdNumber} for “Ready task 19”, but the task is not linked`,
          ) &&
          !labelsOf("task-28").some((label) => label.startsWith("issue-")),
      );
      await click("Refresh tasks");
      await settle(200);
      check("a board reload does not drop the way to link it", Boolean(relinkBanner()));
      // Re-running before linking must not file the same task a second time.
      await multiSelect(["task-28"]);
      await openMenu("task-28");
      issueRow().click();
      await settle(300);
      check(
        `re-running a task whose issue exists but is unlinked files nothing (${boardAlert().slice(0, 200)})`,
        issueCalls.length === callsBeforeRelink + 1 &&
          !issuePrompt() &&
          boardAlert().includes(`issue #${createdNumber} already exists for it; link it instead`),
      );
      button(`Link to #${createdNumber}`, relinkBanner()).click();
      await wait(() => labelsOf("task-28").includes(`issue-${createdNumber}`));
      await settle(100);
      check(
        "linking it afterwards writes the label, files nothing new, and clears the offer",
        !relinkBanner() && issueCalls.length === callsBeforeRelink + 1,
      );
    }

    // ---- Handing a card to an agent --------------------------------------
    await openMenu("task-11");
    button("Send to agent…", menu()).click();
    await settle();
    const agentRows = [...menu().querySelectorAll("button")].map((el) => el.textContent.trim());
    check(
      "the agent submenu offers Grok and Antigravity beside Codex and Claude Code",
      agentRows.some((text) => text.startsWith("Grok")) &&
        agentRows.some((text) => text.startsWith("Antigravity")) &&
        agentRows.some((text) => text.startsWith("Claude")) &&
        agentRows.some((text) => text.startsWith("Codex")),
    );
    const target = [...menu().querySelectorAll("button")].find((el) =>
      el.textContent.trim().startsWith("Codex"),
    );
    target.click();
    await settle(250);
    const sheet = () => document.querySelector('[data-testid="task-handoff"]');
    check(
      "the agent handoff opens from a card in two clicks, and launches nothing on its own",
      Boolean(sheet()) && preparedRuns.length === 0,
    );
    check(
      "the handoff sheet shows what it would run before it runs it",
      sheet().textContent.includes("Saved revision") &&
        Boolean(sheet().querySelector('[data-testid="task-handoff-form"]')),
    );
    // The ready hint is written the way the sheet writes it. Hard-coding the
    // macOS glyphs made this assert the host as well as the gate: off macOS
    // `shortcutTextLabel` spells ⌘ as "Ctrl+", so the comparison was false for
    // a ready gate and the check inverted on the Linux runner while passing on
    // every Mac it was written on.
    const launchHint = `${shortcutTextLabel("⌘↩", get(hostPlatform).os)} to run`;
    check(
      "the handoff names the one thing left to do rather than a dead button",
      button("Run in Codex", sheet()).disabled ===
        (sheet().querySelector(".gate").textContent.trim() !== launchHint),
    );
    sheet().dispatchEvent(
      new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
    );
    await settle();
    await wait(() => !sheet());
    check(
      "Escape closes the handoff without preparing a run",
      !sheet() && preparedRuns.length === 0,
    );
    // A launch that succeeds closes the sheet from inside the form's launch:
    // `onLaunched` nulls the board's handoff while `launch()` is still on the
    // stack, and the component is not destroyed until the next flush. A read
    // of a prop after that callback dereferenced the null handoff and crashed
    // the Tasks pane after every successful board launch.
    acceptPreparation = true;
    const crashesBeforeLaunch = crashes.length;
    await openMenu("task-11");
    button("Send to agent…", menu()).click();
    await settle();
    [...menu().querySelectorAll("button")]
      .find((el) => el.textContent.trim().startsWith("Codex"))
      .click();
    await settle(250);
    [...sheet().querySelectorAll('[role="group"][aria-label="Connection"] button')]
      .find((el) => el.textContent.trim() === "Managed")
      ?.click();
    await settle();
    const startManaged = button("Start managed Codex", sheet());
    check(
      `the sheet offers a managed start once the gate is open (${sheet()?.querySelector(".gate")?.textContent.trim()})`,
      Boolean(startManaged) && !startManaged.disabled,
    );
    startManaged.click();
    try {
      await wait(() => !sheet() || crashes.length > crashesBeforeLaunch);
    } catch {
      throw Error(
        `the launch neither closed the sheet nor crashed: ${sheet()?.textContent.trim().slice(-500)} / prepared=${preparedRuns.length}`,
      );
    }
    await settle(100);
    check(
      `a successful launch closes the sheet without crashing the board (${crashes.slice(crashesBeforeLaunch).join(" | ")})`,
      !sheet() &&
        crashes.length === crashesBeforeLaunch &&
        preparedRuns.length === 1 &&
        fixtureRuns.size === 1 &&
        [...fixtureRuns.values()][0].state === "running",
    );
    // Again, pressed twice in one tick — the button and ⌘↩
    // reach the same `launch()`. One attempt, one close, and still no crash.
    await openMenu("task-11");
    button("Send to agent…", menu()).click();
    await settle();
    [...menu().querySelectorAll("button")]
      .find((el) => el.textContent.trim().startsWith("Codex"))
      .click();
    await settle(250);
    [...sheet().querySelectorAll('[role="group"][aria-label="Connection"] button')]
      .find((el) => el.textContent.trim() === "Managed")
      ?.click();
    await settle();
    button("Start managed Codex", sheet()).click();
    sheet().dispatchEvent(
      new KeyboardEvent("keydown", {
        key: "Enter",
        metaKey: true,
        ctrlKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    try {
      await wait(() => !sheet() || crashes.length > crashesBeforeLaunch);
    } catch {
      throw Error(
        `the second launch neither closed the sheet nor crashed: ${sheet()?.textContent.trim().slice(-500)}`,
      );
    }
    await settle(100);
    check(
      `a second launch, pressed twice at once, prepares one attempt and closes cleanly (${crashes.slice(crashesBeforeLaunch).join(" | ")})`,
      !sheet() &&
        crashes.length === crashesBeforeLaunch &&
        preparedRuns.length === 2 &&
        fixtureRuns.size === 2 &&
        preparedRuns[1].task_id === "task-11" &&
        preparedRuns[1].id !== preparedRuns[0].id,
    );
    acceptPreparation = false;

    // ---- A model for one launch -------------------------------------------
    // The override rides on the preparation as `model_choice`; the host
    // overlays it on the saved default and records the result on the run.
    prepareRefusal = "invalid_input";
    await openMenu("task-11");
    button("Send to agent…", menu()).click();
    await settle();
    [...menu().querySelectorAll("button")]
      .find((el) => el.textContent.trim().startsWith("Claude"))
      .click();
    await settle(250);
    [...sheet().querySelectorAll('[role="group"][aria-label="Connection"] button')]
      .find((el) => el.textContent.trim() === "Terminal")
      ?.click();
    await settle();
    const override = () => sheet()?.querySelector('[data-testid="handoff-model-override"]');
    const overrideField = (name) => override()?.querySelector(`[aria-label="${name}"]`);
    check(
      "a terminal handoff offers this launch's model, effort and advisor for Claude Code",
      Boolean(overrideField("Model")) &&
        Boolean(overrideField("Effort")) &&
        Boolean(overrideField("Advisor model")),
    );
    // Claude Code's model is chosen from its aliases, so an id that is not a
    // model name cannot be entered at all: the select has no option to hold it.
    await change(overrideField("Model"), "opus 4", "change");
    const modelOptions = [...(overrideField("Model")?.options ?? [])].map((option) => option.value);
    check(
      "Claude Code's model is chosen from its aliases, so a model that is not a model name cannot be entered",
      overrideField("Model")?.tagName === "SELECT" &&
        modelOptions.includes("opus") &&
        !modelOptions.includes("opus 4") &&
        overrideField("Model").value === "" &&
        !sheet().querySelector(".gate").textContent.includes("opus 4"),
    );
    await change(overrideField("Model"), "opus", "change");
    await change(overrideField("Effort"), "high", "change");
    const preparedBefore = preparedRuns.length;
    const launchClaude = [...sheet().querySelectorAll("button")].find((el) =>
      el.textContent.trim().startsWith("Run in"),
    );
    launchClaude?.click();
    await wait(() => preparedRuns.length > preparedBefore);
    await settle(100);
    check(
      "the launch sends only the fields typed, as this attempt's model_choice",
      JSON.stringify(preparedRuns.at(-1).model_choice) ===
        JSON.stringify({ model: "opus", effort: "high" }) &&
        preparedRuns.at(-1).provider === "claude",
    );
    [...sheet().querySelectorAll('[role="group"][aria-label="Connection"] button')]
      .find((el) => el.textContent.trim() === "Managed")
      ?.click();
    await settle();
    check(
      "a managed attempt offers no model override, and the typed one is not carried into it",
      !override() && !sheet().querySelector(".gate").textContent.includes("model"),
    );
    sheet().dispatchEvent(
      new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
    );
    await settle();
    prepareRefusal = "store_error";

    // ---- Checklist and linked tasks in the sheet --------------------------
    try {
      card("task-11").click();
      await wait(editor);
      const relations = () => editor().querySelector('[data-testid="task-relations"]');
      check("the task sheet shows a checklist and linked tasks", Boolean(relations()));
      const entry = relations().querySelector('[data-testid="task-checklist-add"]');
      await change(entry, "Write the regression test");
      entry.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }),
      );
      await settle();
      relations().querySelector('[data-testid="task-checklist"] input[type="checkbox"]').click();
      await settle();
      check(
        "a checklist item is added and ticked in place, and the sheet is unsaved",
        relations().querySelector('[data-testid="task-checklist-count"]')?.textContent.trim() ===
          "1 of 1 done" && editor().querySelector("header small")?.textContent === "Unsaved",
      );
      await change(relations().querySelector('[aria-label="Link kind"]'), "blocks", "change");
      await change(relations().querySelector('[data-testid="task-link-search"]'), "Ready task 05");
      button("Find", relations()).click();
      await wait(() => relations().querySelector('[data-testid="task-link-results"] button'));
      const picked = relations().querySelector('[data-testid="task-link-results"] button');
      const pickedTitle = picked.textContent.trim();
      picked.click();
      await settle();
      check(
        "a found task is linked by kind, and named by its title",
        relations().querySelector('[data-testid="task-links"]')?.textContent.includes("Blocks") &&
          relations()
            .querySelector('[data-testid="task-links"]')
            ?.textContent.includes(pickedTitle),
      );
      const linkedId = tasks.find((task) => task.title === pickedTitle)?.id;
      await click("Save task");
      await wait(() => of("task-11").checklist?.length === 1);
      check(
        "saving writes the checklist and links as stored fields",
        JSON.stringify(of("task-11").checklist) ===
          JSON.stringify([{ text: "Write the regression test", done: true }]) &&
          JSON.stringify(of("task-11").links) ===
            JSON.stringify([{ kind: "blocks", item_id: linkedId }]),
      );
      // A typed, unadded checklist item is the reader's: Save adds it, one the
      // store would refuse is said out loud and stays typed, and Close asks.
      const addBox = () => relations().querySelector('[data-testid="task-checklist-add"]');
      await change(addBox(), "Second step");
      await click("Save task");
      await wait(() => of("task-11").checklist?.length === 2).catch(() => {}); // the check below names a miss
      check(
        "Save adds a checklist item that was typed but not yet added",
        of("task-11").checklist[1]?.text === "Second step" && addBox().value === "",
      );
      await change(addBox(), "界".repeat(2000));
      await click("Save task");
      await settle();
      check(
        "Save refuses a checklist item longer than the store holds, says why, and keeps it typed",
        /longer than 4096 bytes/.test(editor().textContent) &&
          addBox().value.length === 2000 &&
          of("task-11").checklist.length === 2,
      );
      await change(addBox(), "Not added yet");
      confirmations = 0;
      confirmAnswer = false;
      await click("Close task details");
      await settle();
      check(
        "closing with a checklist item typed but not added asks first",
        confirmations === 1 && Boolean(editor()),
      );
      confirmAnswer = true;
      await click("Close task details");
      await settle(100);
    } catch (error) {
      check(`the checklist and link checks ran to the end (${error.message})`, false);
      if (editor()) {
        confirmAnswer = true;
        await click("Close task details");
      }
    }

    // ---- Merge from the board ---------------------------------------------
    try {
      const mergeButton = () => root.querySelector('[data-testid="task-merge-selected"]');
      const mergeDialog = () => document.querySelector('[data-testid="task-merge-dialog"]');
      const pickCard = async (id) => {
        card(id).dispatchEvent(new MouseEvent("click", { bubbles: true, ctrlKey: true }));
        await settle();
      };
      const readyIds = [...root.querySelectorAll('[data-task-column="ready"] [data-task-card]')]
        .map((el) => el.getAttribute("data-card-id"))
        .filter((id) => !["task-11", "task-31", "task-32"].includes(id));
      const [keep, fold, partial, shared] = readyIds;
      if (!keep || !fold || !partial || !shared) throw Error("Merge checks need four Ready cards");
      if (root.querySelector(".selection")) await click("Clear task selection");
      // A task shared with another repository is never offered: deleting it
      // would delete it everywhere, and the merge refuses it.
      const sharedTask = tasks.find((task) => task.id === shared);
      sharedTask.repository_ids = ["repo-0", "repo-1"];
      sharedTask.revision += 1;
      await click("Refresh tasks");
      await wait(() => card(shared));
      await pickCard(shared);
      await pickCard(keep);
      check(
        "Merge is not offered for a selection holding a shared task, and says why",
        Boolean(mergeButton()) &&
          mergeButton().disabled &&
          mergeButton().title.includes("several repositories"),
      );
      await click("Clear task selection");
      await pickCard(keep);
      await pickCard(fold);
      await pickCard(partial);
      check(
        "Merge is offered for cards of one repository",
        Boolean(mergeButton()) && !mergeButton().disabled,
      );
      mergeButton().click();
      await wait(mergeDialog);
      const run = () => mergeDialog().querySelector('[data-testid="task-merge-run"]');
      check(
        "the merge waits for a reason before it writes anything",
        run().disabled && mergeWrites.length === 0,
      );
      await change(
        mergeDialog().querySelector('[data-testid="task-merge-reason"]'),
        "Same notification bug",
      );
      mergeFailSource = partial;
      const revisions = Object.fromEntries(
        [keep, fold, partial].map((id) => [id, tasks.find((task) => task.id === id).revision]),
      );
      run().click();
      await wait(() => mergeDialog()?.querySelector('[data-testid="task-merge-outcome"]'));
      const sent = mergeWrites.at(-1);
      check(
        "the board merge sends the card it keeps and each source at the revision the board drew",
        sent?.repository_id === "repo-0" &&
          sent.into.id === keep &&
          sent.into.expected_revision === revisions[keep] &&
          JSON.stringify(sent.sources) ===
            JSON.stringify(
              [fold, partial].map((id) => ({ id, expected_revision: revisions[id] })),
            ) &&
          sent.reason === "Same notification bug",
      );
      check(
        "a delete that fails after its reason is recorded reads as a partial merge, naming that card",
        mergeDialog()
          .querySelector('[data-testid="task-merge-outcome"]')
          .textContent.includes("Merged part of the selection") &&
          mergeDialog().textContent.includes("Still on the board") &&
          mergeDialog().textContent.includes("deleting it failed") &&
          Boolean(button("Review and run again", mergeDialog())),
      );
      button("Done", mergeDialog()).click();
      await settle(300);
      await untilGone(mergeDialog);
      check(
        "the merged source leaves the board and the one that failed stays",
        !mergeDialog() && !card(fold) && Boolean(card(partial)) && Boolean(card(keep)),
      );
      mergeFailSource = "";
      if (root.querySelector(".selection")) await click("Clear task selection");
    } catch (error) {
      check(`the merge checks ran to the end (${error.message})`, false);
      if (document.querySelector('[data-testid="task-merge-dialog"]'))
        button("Cancel", document.querySelector('[data-testid="task-merge-dialog"]'))?.click();
    }

    // ---- Which model writes the text ------------------------------------
    const enginePicks = () => root.querySelector('[data-testid="task-assist-engine"]');
    const appleButton = () =>
      [...(enginePicks()?.querySelectorAll("button") ?? [])].find((el) =>
        el.textContent.includes("Apple Intelligence"),
      );
    await click("New task");
    await change(
      editor().querySelector(".notes-label textarea"),
      "notifications go to the wrong task after a rename",
    );
    check(
      "a Mac with the on-device model offers it beside Manvi",
      Boolean(enginePicks()) &&
        Boolean(appleButton()) &&
        !appleButton().disabled &&
        appleButton().textContent.includes("On this Mac"),
    );
    appleButton().click();
    await settle();
    check(
      "choosing the on-device engine renames the action and says where it runs",
      /Apple Intelligence/.test(enhanceButton().textContent) &&
        editor().textContent.includes("Nothing leaves this Mac"),
    );
    const writesBefore = enhancementWrites.length;
    enhanceButton().click();
    await wait(() => button("Accept selected fields"));
    const appleWrites = enhancementWrites.slice(writesBefore);
    check(
      "the on-device draft is one proposal in the same store, generated here",
      appleWrites[0].method === "enhancements.create" &&
        appleWrites[0].provider === "apple-intelligence" &&
        appleWrites.some((write) => write.method === "enhancements.complete") &&
        !appleWrites.some((write) => write.method === "enhancements.generate"),
    );
    // `prepareTask` saves the draft first, which promotes raw notes into the
    // title and description — so by now the text is in those fields, not in
    // `notes`, and the ask is an "improve" rather than a "draft".
    check(
      "the task text reaches the on-device model, named, and nothing else does",
      appleDrafts.length === 1 &&
        [appleDrafts[0].notes, appleDrafts[0].title, appleDrafts[0].description]
          .join(" ")
          .includes("wrong task after a rename") &&
        appleDrafts[0].context.includes(`Repository: ${repos[0].name}`) &&
        !("model" in appleDrafts[0]) &&
        !("base_url" in appleDrafts[0]),
    );
    // "Exactly like a Manvi one" is the point: one review, both fields
    // selectable, one accept, one dismiss — whoever wrote the text.
    check(
      "an on-device suggestion is reviewed exactly like a Manvi one",
      (() => {
        const article = editor().querySelector('article[aria-label="Enhancement review"]');
        if (!article) return false;
        const labels = [...article.querySelectorAll("label")].map((el) => el.textContent.trim());
        return (
          labels.includes("Title") &&
          labels.includes("Description") &&
          Boolean(button("Accept selected fields", article)) &&
          Boolean(button("Dismiss", article))
        );
      })(),
    );
    await click("Accept selected fields");
    await settle(150);
    const drafted = [...proposals.values()].at(-1);
    check(
      "accepting an on-device suggestion goes through the same acceptance",
      drafted.state === "accepted" &&
        field("Title").value === "Route notifications to the right task",
    );
    confirmAnswer = true;
    await click("Close task details");
    await settle();

    // A Mac that could run it but has it switched off must say so and refuse,
    // not present a button that fails when pressed.
    appleStatus = {
      compiled: true,
      state: "unavailable",
      reason: "apple_intelligence_not_enabled",
      detail: "Turn on Apple Intelligence in System Settings to use it here.",
    };
    await click("New task");
    await settle();
    check(
      "an engine that is switched off is offered but not selectable",
      Boolean(appleButton()) &&
        appleButton().disabled &&
        appleButton().textContent.includes("Turned off"),
    );
    check(
      "a Mac with it switched off still drafts with Manvi",
      /Manvi/.test(enhanceButton().textContent),
    );
    confirmAnswer = true;
    await click("Close task details");
    await settle();

    // A build with no bridge hides the choice entirely: a permanently disabled
    // option is a worse answer than no option.
    appleStatus = {
      compiled: false,
      state: "unsupported_os",
      reason: "not_compiled",
      detail: "This build has no Apple Intelligence support.",
    };
    await click("New task");
    await settle();
    check("a build with no bridge offers no engine picker at all", !enginePicks());
    confirmAnswer = true;
    await click("Close task details");
    await settle();

    // The back link from a terminal session (`taskOpen.ts`): a task asked
    // for from outside the board opens on the global board, exactly once,
    // and a repository's own board leaves the request for the global one.
    {
      const titleOf = (id) => tasks.find((task) => task.id === id)?.title;
      if (editor()) {
        confirmAnswer = true;
        await click("Close task details");
        await settle();
      }
      await click("GitPulse fixture");
      await settle(400);
      requestTaskOpen("task-3");
      await settle(400);
      check(
        "a repository's board leaves a task request for the global board",
        get(taskOpenRequest) === "task-3" && !editor(),
      );
      await click("Global fixture");
      await settle(400);
      await wait(() => editor() && field("Title")?.value === titleOf("task-3"));
      check(
        "the global board opens the task a session links to, and takes the request",
        field("Title")?.value === titleOf("task-3") && get(taskOpenRequest) === null,
      );
      requestTaskOpen("task-1");
      await wait(() => field("Title")?.value === titleOf("task-1"));
      check("a second link opens its task over the first", get(taskOpenRequest) === null);
      requestTaskOpen("task-3");
      await wait(() => field("Title")?.value === titleOf("task-3"));
      check(
        "linking back to a task already opened once opens it again",
        get(taskOpenRequest) === null,
      );
      // task-1's tab is still open, so the sheet shows it; a dead link must
      // say so and leave that task where it was.
      const before = field("Title")?.value;
      requestTaskOpen("no-such-task");
      await settle(400);
      check(
        "a link to a task that no longer exists says so rather than doing nothing",
        get(taskOpenRequest) === null &&
          field("Title")?.value === before &&
          /\S/.test(root.querySelector('[role="alert"]')?.textContent ?? ""),
      );
      confirmAnswer = true;
      await click("Close task details");
      await settle();
    }

    // The board marks each card with the agents working on its task, from
    // the same reads and judgement as the task's Agents pane: how many, and
    // whether one needs the reader. Nothing was read, nothing is marked.
    {
      const refreshBoard = async () => {
        root.querySelector('button[aria-label="Refresh"]').click();
        await settle(200);
      };
      const chip = (id) => root.querySelector(`[data-card-id="${id}"] [data-testid="card-agents"]`);
      check(
        "a card with no agent working carries no agent mark",
        !root.querySelector('[data-testid="card-agents"]'),
      );
      const now = Math.floor(Date.now() / 1000);
      const base = {
        revision: 1,
        updated_at: now,
        task_id: "task-1",
        source_revision: 1,
        task_title: "Fixture",
        repository_id: repos[0].id,
        provider: "codex",
        permission_mode: "ask",
        cwd: "/fixture/GitPulse",
        created_at: now,
        expires_at: now + 600,
        exit_code: null,
        reason: "",
        outcome_uncertain: false,
      };
      boardRuns = [
        {
          ...base,
          id: "board-terminal",
          kind: "external_terminal",
          state: "running",
          session_id: "board-term",
        },
        {
          ...base,
          id: "board-managed",
          kind: "managed",
          state: "running",
          session_id: "board-managed-session",
          provider_state: "running",
          provider_thread_id: "thread",
          provider_turn_id: "turn",
        },
        {
          ...base,
          id: "board-ended",
          task_id: "task-3",
          kind: "external_terminal",
          state: "exited",
          session_id: null,
          exit_code: 0,
        },
      ];
      await refreshBoard();
      await wait(() => chip("task-1"));
      check(
        "a card counts the agents working on its task, and only those",
        chip("task-1").textContent.startsWith("2") &&
          !chip("task-1").dataset.asking &&
          !chip("task-3"),
      );
      const payload = '{"command":"cargo test"}';
      const digest = [
        ...new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(payload))),
      ]
        .map((b) => b.toString(16).padStart(2, "0"))
        .join("");
      boardDecisions = [
        {
          id: "board-request",
          revision: 1,
          updated_at: now,
          run_id: "board-managed",
          task_id: "task-1",
          source_revision: 1,
          repository_id: repos[0].id,
          repository_revision: repos[0].revision,
          owner_id: "fixture",
          session_id: "board-managed-session",
          provider_thread_id: "thread",
          provider_turn_id: "turn",
          protocol_request_id: "s:board",
          provider: "codex",
          permission_mode: "ask",
          policy_revision: 1,
          cwd: "/fixture/GitPulse",
          kind: "permission",
          payload,
          payload_digest: digest,
          created_at: now,
          expires_at: now + 300,
          state: "pending",
          decision: null,
          answer: null,
          actionable: true,
          reason: "",
        },
      ];
      await refreshBoard();
      await wait(() => chip("task-1")?.dataset.asking === "1");
      check(
        "a card whose agent is waiting on a request says it needs you",
        chip("task-1").textContent.includes("1 needs you") &&
          chip("task-1").dataset.tone === "needs-you",
      );
      boardRunsFail = true;
      await refreshBoard();
      await wait(() => root.querySelector('[data-testid="board-agents-error"]'));
      check(
        "a failed read clears the marks and says so, rather than keep old ones",
        !root.querySelector('[data-testid="card-agents"]'),
      );
      boardRunsFail = false;
      boardRuns = [];
      boardDecisions = [];
      await refreshBoard();
      await wait(() => !root.querySelector('[data-testid="board-agents-error"]'));
      check(
        "once every agent has ended, no card is marked",
        !root.querySelector('[data-testid="card-agents"]'),
      );

      // ADVERSARY (W5a): "count a terminal bell as waiting for you" must move the
      // chip by itself. Nothing below refreshes the board after the toggle, so a
      // chip that only follows the next poll or activity tick fails here. The
      // setting is read through a module flag Svelte cannot track.
      {
        const { terminalSessions } = await import("../src/lib/terminal/sessionRegistry");
        const { sessionActivity } = await import("../src/lib/terminal/sessionActivity");
        const asking = (id) => chip(id)?.dataset.asking ?? null;
        const working = (id) => chip(id)?.textContent.trim().match(/^\d+/)?.[0] ?? null;
        interfaceStore.setBellAsksForReader(true);
        const record = (key, runId, sessionId) =>
          terminalSessions.adopt({
            key,
            repoPath: "/fixture/GitPulse",
            label: "Codex",
            status: "running",
            sessionId,
            taskRunId: runId,
            close: async () => {},
          });
        // task-1: one hook-less bell. task-3: one hooked ask. task-2: both.
        const slots = [
          record("adv-bell", "adv-run-bell", "adv-bell-session"),
          record("adv-hook", "adv-run-hook", "adv-hook-session"),
          record("adv-both-bell", "adv-run-both-bell", "adv-both-bell-session"),
          record("adv-both-hook", "adv-run-both-hook", "adv-both-hook-session"),
        ];
        const mk = (id, task, session) => ({
          ...base,
          id,
          task_id: task,
          kind: "external_terminal",
          state: "running",
          session_id: session,
        });
        boardRuns = [
          mk("adv-run-bell", "task-1", "adv-bell-session"),
          mk("adv-run-hook", "task-3", "adv-hook-session"),
          mk("adv-run-both-bell", "task-2", "adv-both-bell-session"),
          mk("adv-run-both-hook", "task-2", "adv-both-hook-session"),
        ];
        await refreshBoard();
        await wait(() => chip("task-1") && chip("task-2") && chip("task-3"));
        sessionActivity.announce({ session: "adv-bell-session", channel: "bell" });
        sessionActivity.announce({
          session: "adv-hook-session",
          channel: "hook",
          event: "permission_prompt",
          detail: "Bash: cargo test",
        });
        sessionActivity.announce({ session: "adv-both-bell-session", channel: "bell" });
        sessionActivity.announce({
          session: "adv-both-hook-session",
          channel: "hook",
          event: "permission_prompt",
          detail: "Bash: cargo test",
        });
        await wait(
          () => asking("task-1") === "1" && asking("task-3") === "1" && asking("task-2") === "2",
        );
        check(
          "setting on: a hook-less bell, a hooked ask, and both together are counted",
          asking("task-1") === "1" && asking("task-3") === "1" && asking("task-2") === "2",
        );

        // The board polls its agents every 1.5 s while any run is live, and a
        // poll recomputes the chips whatever the setting did, so a chip that
        // only follows the poll would pass any check that waits. Each flip is
        // therefore judged one macrotask after it, and only counts when no
        // `runs.list` was sent in that window; a flip a poll raced is undone
        // and retried.
        const polls = () => ipcMethods.filter((method) => method === "runs.list").length;
        const flipped = async (values, judge) => {
          for (let attempt = 0; attempt < 8; attempt++) {
            const before = polls();
            for (const value of values) interfaceStore.setBellAsksForReader(value);
            await tick();
            await new Promise((resolve) => setTimeout(resolve, 0));
            await tick();
            const verdict = judge();
            if (polls() === before) return verdict;
            interfaceStore.setBellAsksForReader(!values.at(-1));
            await settle(1800);
          }
          throw Error("every flip was raced by a board poll");
        };
        check(
          "setting off: the bell chip stops asking at once, before any board poll",
          await flipped([false], () => asking("task-1") === null && working("task-1") === "1"),
        );
        check(
          "setting off: a hooked ask still counts, alone and beside a bell",
          asking("task-3") === "1" && asking("task-2") === "1" && working("task-2") === "2",
        );
        check(
          "setting off: the chip's title agrees with its count",
          !/need/.test(chip("task-1").querySelector(".agents-mark").title) &&
            /1 needs you/.test(chip("task-2").querySelector(".agents-mark").title) &&
            /2 agents working/.test(chip("task-2").querySelector(".agents-mark").title),
        );

        check(
          "setting back on: the bell chip asks again at once, before any board poll",
          await flipped(
            [true],
            () => asking("task-1") === "1" && asking("task-2") === "2" && asking("task-3") === "1",
          ),
        );

        // Three flips in one tick: the settled answer must be the last one.
        check(
          "three flips in one tick settle on the last one",
          await flipped(
            [false, true, false],
            () => asking("task-1") === null && asking("task-2") === "1",
          ),
        );
        check(
          "flipping back after that restores the count",
          await flipped([true], () => asking("task-1") === "1" && asking("task-2") === "2"),
        );

        for (const slot of slots) slot.release();
        boardRuns = [];
        await refreshBoard();
        await wait(() => !root.querySelector('[data-testid="card-agents"]'));
      }
    }

    // ---- Keyboard: moving between cards, selecting and reordering ----------
    try {
      const column = (status) => [
        ...root.querySelectorAll(`[data-task-column="${status}"] [data-task-card]`),
      ];
      const press = (el, key, extra = {}) =>
        el.dispatchEvent(
          new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...extra }),
        );
      const ready = column("ready");
      ready[0].focus();
      press(ready[0], "ArrowDown");
      await settle();
      check(
        "ArrowDown moves focus to the next card in the column",
        document.activeElement === column("ready")[1],
      );
      press(document.activeElement, "End");
      await settle();
      check(
        "End moves focus to the column's last card",
        document.activeElement === column("ready").at(-1),
      );
      press(document.activeElement, "Home");
      await settle();
      check(
        "Home moves focus to the column's first card",
        document.activeElement === column("ready")[0],
      );
      press(document.activeElement, "ArrowUp");
      await settle();
      check(
        "ArrowUp at the top stays put rather than leaving the column",
        document.activeElement === column("ready")[0],
      );
      const firstId = document.activeElement.dataset.cardId;
      press(document.activeElement, "x");
      await settle();
      check(
        "x selects the focused card without a modifier",
        root
          .querySelector('[aria-label="Selected task actions"]')
          ?.textContent.includes("1 selected"),
      );
      check(
        "a selected card says so to a screen reader",
        card(firstId)?.querySelector(".sr-only")?.textContent.includes("selected"),
      );
      press(document.activeElement, "ArrowDown", { shiftKey: true });
      await settle();
      press(document.activeElement, "ArrowDown", { shiftKey: true });
      await settle();
      check(
        "Shift+ArrowDown extends the selection with the focus",
        root
          .querySelector('[aria-label="Selected task actions"]')
          ?.textContent.includes("3 selected") && document.activeElement === column("ready")[2],
      );
      document.activeElement.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
      );
      await settle();
      check(
        "Escape clears a keyboard selection",
        !root.querySelector('[aria-label="Selected task actions"]'),
      );
      const target = column("ready")[0];
      const targetId = target.dataset.cardId;
      target.focus();
      const writesBeforeNudge = writes.length;
      press(target, "ArrowDown", { altKey: true });
      await wait(() => column("ready")[1]?.dataset.cardId === targetId);
      check(
        "Alt+ArrowDown moves a card down its column with one write",
        writes.length > writesBeforeNudge && column("ready")[1]?.dataset.cardId === targetId,
      );
      check("the moved card keeps the focus", document.activeElement?.dataset?.cardId === targetId);
      press(document.activeElement, "ArrowUp", { altKey: true });
      await wait(() => column("ready")[0]?.dataset.cardId === targetId);
      check("Alt+ArrowUp moves it back", column("ready")[0]?.dataset.cardId === targetId);
      check(
        "every card names the keys it answers to",
        [
          "ArrowUp",
          "ArrowDown",
          "Home",
          "End",
          "Shift+ArrowDown",
          "Alt+ArrowUp",
          "X",
          "ContextMenu",
        ].every((key) => target.getAttribute("aria-keyshortcuts")?.split(" ").includes(key)),
      );
      await click("List view");
      const listRows = () => [...root.querySelectorAll("[data-task-list] [data-task-card]")];
      check(
        "the list layout is a labelled group",
        root.querySelector('[aria-label="Task list"]')?.getAttribute("role") === "group",
      );
      listRows()[0].focus();
      press(listRows()[0], "ArrowDown");
      await settle();
      check(
        "ArrowDown moves through the list layout too",
        document.activeElement === listRows()[1],
      );
      press(document.activeElement, "End");
      await settle();
      check("End reaches the last row of the list", document.activeElement === listRows().at(-1));
      await click("Board view");
      if (root.querySelector('[data-testid="task-undo"]')) {
        button("Dismiss undo", root.querySelector('[data-testid="task-undo"]'))?.click();
        await settle();
      }
    } catch (error) {
      check(`the keyboard operation checks ran to the end (${error.message})`, false);
    }

    // ---- Task fields: the home workspace can be changed ---------------------
    try {
      if (editor()) {
        confirmAnswer = true;
        await click("Close task details");
      }
      card("task-3").click();
      await wait(editor);
      const home = () => field("Home workspace");
      check(
        "the task sheet offers the home workspace as a field",
        home() instanceof HTMLSelectElement &&
          [...home().options].some((option) => option.value === "workspace"),
      );
      await change(home(), "workspace", "change");
      await click("Save task");
      await wait(
        () => tasks.find((task) => task.id === "task-3")?.home_workspace_id === "workspace",
      );
      check(
        "saving writes the chosen home workspace and keeps the rest of the task",
        writes.at(-1).id === "task-3" &&
          writes.at(-1).home_workspace_id === "workspace" &&
          writes.at(-1).description === "Keep changes focused and verify the result.",
      );
      confirmAnswer = true;
      await click("Close task details");
      card("task-3").click();
      await wait(editor);
      check(
        "the home workspace reads back when the task is opened again",
        home()?.value === "workspace",
      );
      const none = [...home().options].find((option) => option.textContent.trim() === "None");
      await change(home(), none?.value ?? "", "change");
      await click("Save task");
      await wait(
        () => (tasks.find((task) => task.id === "task-3")?.home_workspace_id ?? null) === null,
      );
      check(
        "choosing None saves the task with no home workspace",
        writes.at(-1).id === "task-3" && (writes.at(-1).home_workspace_id ?? null) === null,
      );
      confirmAnswer = true;
      await click("Close task details");
      await settle(100);
    } catch (error) {
      check(`the home workspace checks ran to the end (${error.message})`, false);
    }

    // ---- Workspaces: reorder, persisted through a reload ------------------
    try {
      const navRows = () =>
        [...root.querySelectorAll('nav[aria-label="Task scopes"] [data-workspace-row]')].map(
          (row) => row.dataset.workspaceRow,
        );
      const reload = async () => {
        await click("GitPulse fixture");
        await settle(300);
        await click("Global fixture");
        await wait(() => navRows().length > 0);
        await settle(200);
      };
      check(
        "the first workspace cannot move further up",
        button("Move Developer tools up")?.disabled === true,
      );
      const before = workspaceWrites.length;
      const spaceBefore = structuredClone(
        workspaces.find((space) => space.id === "workspace-empty"),
      );
      button("Move Fresh space up").click();
      await wait(() => navRows()[0] === "workspace-empty");
      check(
        "a workspace moves up the navigator with one stored position write",
        workspaceWrites.length === before + 1 &&
          workspaceWrites.at(-1).id === "workspace-empty" &&
          workspaceWrites.at(-1).position < workspace.position,
      );
      const movedSpace = workspaces.find((space) => space.id === "workspace-empty");
      check(
        "the move changes the position and nothing else about the workspace",
        ["name", "description", "icon", "color", "pinned", "archived"].every(
          (key) => movedSpace[key] === spaceBefore[key],
        ) &&
          JSON.stringify(movedSpace.repository_ids) ===
            JSON.stringify(spaceBefore.repository_ids) &&
          movedSpace.position !== spaceBefore.position,
      );
      await reload();
      check(
        "the order is read back from the store after a reload",
        JSON.stringify(navRows().slice(0, 2)) === JSON.stringify(["workspace-empty", "workspace"]),
      );
      const row = root.querySelector('[data-workspace-row="workspace-empty"] > button');
      row.focus();
      row.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "ArrowDown",
          altKey: true,
          bubbles: true,
          cancelable: true,
        }),
      );
      await wait(() => navRows()[0] === "workspace");
      check(
        "Alt+ArrowDown moves a workspace down from the keyboard and keeps the focus on it",
        navRows()[1] === "workspace-empty" &&
          document.activeElement ===
            root.querySelector('[data-workspace-row="workspace-empty"] > button'),
      );
      await reload();
      check(
        "and that order survives a reload too",
        JSON.stringify(navRows().slice(0, 2)) === JSON.stringify(["workspace", "workspace-empty"]),
      );
    } catch (error) {
      check(`the workspace reorder checks ran to the end (${error.message})`, false);
    }

    // ---- Workspaces: importing the tab strip's groups ---------------------
    try {
      const named = (name) => workspaces.find((space) => space.name === name);
      registerUnknown = true;
      await repoStore.openRepo("/fixture/GitPulse", { activate: false, group: "Agent tools" });
      await repoStore.openRepo("/fixture/Manvi", { activate: false, group: "Agent tools" });
      await repoStore.openRepo("/fixture/Research", { activate: false, group: "Research" });
      await repoStore.openRepo("/fixture/Notes", { activate: false, group: "developer tools" });
      await repoStore.openRepo("/fixture/Loose", { activate: false });
      await settle(200);
      const importButton = () => root.querySelector('[data-testid="import-tab-groups"]');
      check(
        "the navigator offers to import every named tab group",
        importButton()?.getAttribute("aria-label") === "Import 3 tab groups as workspaces",
      );
      const writesBefore = workspaceWrites.length;
      importButton().click();
      await wait(() => Boolean(named("Agent tools")) && Boolean(named("Research")));
      await settle(200);
      check(
        "a tab group becomes a workspace holding each of its repositories once",
        JSON.stringify(named("Agent tools").repository_ids) ===
          JSON.stringify(["repo-0", "repo-1"]) && named("Research").repository_ids.length === 1,
      );
      check(
        "a group whose name a workspace already has is skipped, never written into",
        workspaces.filter((space) => space.name.toLowerCase() === "developer tools").length === 1 &&
          workspaceWrites.slice(writesBefore).every((write) => write.id !== "workspace") &&
          root.textContent.toLowerCase().includes("skipped 1 group that already has a workspace"),
      );
      const navNames = () =>
        [
          ...root.querySelectorAll('nav[aria-label="Task scopes"] [data-workspace-row] > button'),
        ].map((el) => el.textContent.trim());
      check(
        "imported workspaces join the navigator after the ones already arranged",
        navNames().findIndex((name) => name.includes("Agent tools")) >
          navNames().findIndex((name) => name.includes("Developer tools")) &&
          navNames().findIndex((name) => name.includes("Agent tools")) >
            navNames().findIndex((name) => name.includes("Fresh space")),
      );
      const created = workspaces.length;
      importButton().click();
      await settle(300);
      check(
        "importing again creates nothing: it is idempotent by name",
        workspaces.length === created,
      );
      registerUnknown = false;
    } catch (error) {
      check(`the tab group import checks ran to the end (${error.message})`, false);
    }

    // ---- Relinking a repository whose checkout moved -----------------------
    try {
      const relinkButton = () => button("Relink GitPulse to a moved checkout");
      const relinkPrompt = () =>
        [...document.querySelectorAll('[role="dialog"]')].find(
          (node) => node.getAttribute("aria-label") === "Relink GitPulse?",
        );
      const linkedBefore = tasks
        .filter((task) => task.repository_ids.includes("repo-0"))
        .map((task) => `${task.id}@${task.revision}`);
      pickFolderResult = null;
      relinkButton().click();
      await settle(100);
      check(
        "cancelling the folder picker relinks nothing",
        relinkCalls.length === 0 && !relinkPrompt(),
      );
      pickFolderResult = "/moved/GitPulse";
      relinkButton().click();
      await wait(() => relinkPrompt());
      check(
        "the confirmation names where the repository was and where it goes",
        relinkPrompt().textContent.includes("/fixture/GitPulse") &&
          relinkPrompt().textContent.includes("/moved/GitPulse") &&
          relinkPrompt().textContent.includes("never merged"),
      );
      button("Relink", relinkPrompt()).click();
      await wait(
        () =>
          repos.find((repo) => repo.id === "repo-0").identity_key === "local:/moved/GitPulse/.git",
      );
      await settle(200);
      check(
        "relinking keeps the repository's id and every task linked to it, untouched",
        relinkCalls.length === 1 &&
          relinkCalls[0].expectedRevision === 1 &&
          JSON.stringify(
            tasks
              .filter((task) => task.repository_ids.includes("repo-0"))
              .map((task) => `${task.id}@${task.revision}`),
          ) === JSON.stringify(linkedBefore),
      );
      button("GitPulse").click();
      await settle(400);
      check(
        "the repository's board still shows its tasks after the relink",
        Boolean(card("task-2")),
      );
      // A lost reply leaves a retry that sends the same request again.
      loseRelink = true;
      pickFolderResult = "/moved-again/GitPulse";
      relinkButton().click();
      await wait(() => relinkPrompt());
      button("Relink", relinkPrompt()).click();
      await wait(() => root.querySelector('[data-testid="repository-relink-uncertain"]'));
      check(
        "an uncertain relink says so and offers a retry",
        Boolean(
          button("Try again", root.querySelector('[data-testid="repository-relink-uncertain"]')),
        ),
      );
      button(
        "Try again",
        root.querySelector('[data-testid="repository-relink-uncertain"]'),
      ).click();
      await wait(() => !root.querySelector('[data-testid="repository-relink-uncertain"]'));
      check(
        "the retry reuses the request and relinks once",
        relinkCalls.length === 3 &&
          relinkCalls[1].requestId === relinkCalls[2].requestId &&
          repos.find((repo) => repo.id === "repo-0").revision === 3,
      );
      await click("Global fixture");
      await settle(200);
    } catch (error) {
      check(`the repository relink checks ran to the end (${error.message})`, false);
    }

    // ---- Unsaved suggestion edits are asked about on every board route -----
    // Editing a suggestion holds the assist busy, and the sheet used to treat
    // that busy as "cannot leave" without a word: every route below did
    // nothing, and the close button was disabled. Each must now ask.
    const nowSec = () => Math.floor(Date.now() / 1000);
    const proposalFor = (taskId, id, extra = {}) => {
      const source = structuredClone(tasks.find((task) => task.id === taskId));
      return {
        id,
        revision: 1,
        updated_at: 1,
        task_id: taskId,
        source_revision: source.revision,
        source,
        fields: ["title", "description"],
        state: "ready",
        provider: "local",
        model: "quick-fixture",
        automatic: false,
        created_at: nowSec(),
        expires_at: nowSec() + 3600,
        failure: "",
        accepted_fields: [],
        edited_fields: [],
        outcome_uncertain: false,
        proposed: { title: "Guarded title", description: "Guarded description" },
        rationale: "",
        ...extra,
      };
    };
    const openAssist = async () => {
      if (assistToggle() && assistToggle().getAttribute("aria-expanded") === "false") {
        assistToggle().click();
        await settle(100);
      }
    };
    const revisedTitle = (within = root) =>
      [...within.querySelectorAll("textarea")].find((el) =>
        el.closest("label")?.textContent.trim().startsWith("Revised title"),
      );
    let guardStep = "start";
    const showAllScopes = async () => {
      button("All", root.querySelector('nav[aria-label="Task scopes"]')).click();
      await wait(() => card("task-3") && card("task-1"));
    };
    try {
      // The relink checks leave the board on one repository's scope.
      guardStep = "scopes";
      await showAllScopes();
      proposals.set("enhancement-guard", proposalFor("task-3", "enhancement-guard"));
      card("task-1").click();
      await wait(editor);
      guardStep = "open task-3";
      card("task-3").click();
      await wait(
        () =>
          editor()?.querySelector("input[name=task-title]")?.value === "Review the agent handoff",
      );
      guardStep = "find Edit suggestion";
      await openAssist();
      await wait(() => button("Edit suggestion", editor()));
      button("Edit suggestion", editor()).click();
      await settle();
      await change(revisedTitle(), "A revised title nobody saved");
      const stillEditing = () => revisedTitle()?.value === "A revised title nobody saved";
      const routes = [
        ["opening another card", () => card("task-1").click()],
        ["switching task tabs", () => root.querySelector('[data-task-tab="task-1"]').click()],
        ["the sheet's close button", () => button("Close task details").click()],
        [
          "Escape in the sheet",
          () =>
            revisedTitle().dispatchEvent(
              new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
            ),
        ],
        ["New task", () => button("New task").click()],
        ["New workspace", () => button("New workspace").click()],
        ["a terminal's back link to another task", () => requestTaskOpen("task-1")],
      ];
      confirmAnswer = false;
      for (const [name, go] of routes) {
        confirmations = 0;
        go();
        await settle(200);
        check(
          `${name} asks before dropping unsaved suggestion edits, and Keep editing keeps them`,
          confirmations === 1 && stillEditing(),
        );
      }
      guardStep = "discard";
      confirmAnswer = true;
      confirmations = 0;
      card("task-1").click();
      await wait(
        () =>
          root.querySelector('[data-task-tab="task-1"][aria-selected="true"]') &&
          editor() &&
          !revisedTitle(),
      );
      check(
        "Discard edits on that prompt leaves for the task asked for",
        confirmations === 1 && !revisedTitle(),
      );
      await click("Close task details");
      await settle(100);
      for (const tab of [...root.querySelectorAll('[data-testid="task-tab-close"]')]) {
        tab.click();
        await settle(80);
      }

      // The same edits in Quick Enhance, which hosts the same assist.
      guardStep = "quick enhance";
      const sheet = () => document.querySelector('[aria-labelledby="quick-enhance-title"]');
      card("task-3").focus();
      card("task-3").dispatchEvent(
        new KeyboardEvent("keydown", { key: "e", bubbles: true, cancelable: true }),
      );
      await wait(() => sheet() && button("Edit suggestion", sheet()));
      button("Edit suggestion", sheet()).click();
      await settle();
      await change(revisedTitle(sheet()), "A revised title nobody saved");
      const sheetEditing = () =>
        Boolean(sheet()) && revisedTitle(sheet())?.value === "A revised title nobody saved";
      const sheetRoutes = [
        ["Quick Enhance's close button", () => button("Close Quick Enhance", sheet()).click()],
        [
          "Escape in Quick Enhance",
          () =>
            revisedTitle(sheet()).dispatchEvent(
              new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
            ),
        ],
        ["Quick Enhance's Open full editor", () => button("Open full editor", sheet()).click()],
        ["a terminal's back link while Quick Enhance is open", () => requestTaskOpen("task-1")],
      ];
      confirmAnswer = false;
      for (const [name, go] of sheetRoutes) {
        confirmations = 0;
        go();
        await settle(200);
        check(
          `${name} asks before dropping unsaved suggestion edits`,
          confirmations === 1 && sheetEditing(),
        );
      }
      confirmAnswer = true;
      confirmations = 0;
      button("Close Quick Enhance", sheet()).click();
      await wait(() => !sheet());
      check("Discard edits closes Quick Enhance", confirmations === 1);
      proposals.delete("enhancement-guard");
    } catch (error) {
      check(
        `the suggestion-edit route guard checks ran to the end (${error.message} at ${guardStep}; toggle=${assistToggle()?.getAttribute("aria-expanded")}; assist=${(editor()?.querySelector('[aria-label="Manvi task assist"]')?.textContent ?? "none").replace(/\s+/g, " ").slice(0, 400)})`,
        false,
      );
    }

    // ---- The newest active suggestion, wherever it sits in the history ---
    // Thirty attempts are listed per page. A run older than the first page
    // was never selected, never polled, and did not stop a second one.
    try {
      const pagedTask = "task-3";
      const at = nowSec() - 500;
      proposals.set(
        "paged-live",
        proposalFor(pagedTask, "paged-live", {
          state: "running",
          worker_id: "worker",
          created_at: at,
          proposed: undefined,
        }),
      );
      for (let i = 0; i < 32; i++)
        proposals.set(
          `paged-${i}`,
          proposalFor(pagedTask, `paged-${i}`, { state: "dismissed", created_at: at + 1 + i }),
        );
      const picker = () => editor()?.querySelector('[data-testid="task-assist-history"]');
      guardStep = "paged: scopes";
      await showAllScopes();
      guardStep = `paged: card ${Boolean(card(pagedTask))}`;
      card(pagedTask).click();
      await wait(editor);
      guardStep = "paged: assist";
      await openAssist();
      await wait(() => picker() && picker().options.length >= 30);
      await settle(300);
      check(
        "the review opens on the running attempt even though it is past the first page",
        picker().value === "paged-live" &&
          (editor()?.querySelector('article[aria-label="Enhancement review"]')?.textContent ?? "")
            .length > 0,
      );
      const readsBefore = enhancementReads.filter((id) => id === "paged-live").length;
      await settle(2200);
      check(
        "and that attempt is polled while it runs",
        enhancementReads.filter((id) => id === "paged-live").length >= readsBefore + 2,
      );
      check(
        "a second generation cannot start beside a live attempt on another page",
        enhanceButton()?.matches(":disabled") === true,
      );
      guardStep = "paged: refresh";
      check(
        "the picker lists the pages down to that attempt, so it can name it",
        picker().options.length === 33 && !button("Load more", editor()),
      );
      await settle(1600);
      check(
        "the history refresh a live attempt drives keeps the pages already loaded",
        picker().options.length === 33,
      );
      proposals.set("paged-live", {
        ...proposals.get("paged-live"),
        state: "dismissed",
        revision: 2,
      });
      await settle(1200);
      await click("Close task details");
      await settle(100);
      for (const tab of [...root.querySelectorAll('[data-testid="task-tab-close"]')]) {
        tab.click();
        await settle(80);
      }
      for (const id of [...proposals.keys()]) if (id.startsWith("paged-")) proposals.delete(id);
    } catch (error) {
      check(
        `the paged suggestion history checks ran to the end (${error.message} at ${guardStep})`,
        false,
      );
    }

    // ---- Checkouts that moved, and repositories with only a remote --------
    // The board header's own Refresh: other panes carry a button of that name.
    const boardRefresh = () => root.querySelector('header [aria-label="Refresh"]');
    const refreshBoard = async () => {
      await wait(() => boardRefresh() && !boardRefresh().disabled);
      boardRefresh().click();
      await settle(150);
      await wait(() => !boardRefresh().disabled);
    };
    try {
      guardStep = "checkouts: scopes";
      await showAllScopes();
      const row = (id) => root.querySelector(`[data-repository-row="${id}"]`);
      const chip = (id) => card(id)?.querySelector('[data-testid="card-checkout"]');
      const relinkPrompt = (name) =>
        [...document.querySelectorAll('[role="dialog"]')].find(
          (node) => node.getAttribute("aria-label") === `Relink ${name}?`,
        );
      missingCheckouts.add("/fixture/Manvi");
      repos.push({
        id: "repo-remote",
        name: "Docs site",
        revision: 1,
        updated_at: 1,
        identity_key: "remote:github.com/fixture/docs",
        remote_url: "https://github.com/fixture/docs.git",
      });
      tasks.push(makeTask("task-90", "Publish the docs site", "repo-remote", "backlog"));
      await refreshBoard();
      guardStep = "checkouts: missing";
      await wait(() => row("repo-1")?.dataset.checkout === "missing" && row("repo-remote"));
      check(
        "a moved checkout is marked on its navigator row before anyone relinks",
        row("repo-1").textContent.includes("Missing") &&
          row("repo-0").dataset.checkout === "available",
      );
      check(
        "the mark says where the checkout was expected",
        row("repo-1").querySelector("button").title.includes("/fixture/Manvi"),
      );
      check(
        "a card whose repository's checkout is missing says so, before any launch",
        chip("task-3")?.textContent.includes("Checkout missing") && !chip("task-1"),
      );
      check(
        "a remote-only repository is listed, marked, and offers to link a local checkout",
        row("repo-remote").dataset.checkout === "remote" &&
          row("repo-remote").textContent.includes("Remote only") &&
          Boolean(button("Link Docs site to a local checkout")) &&
          !button("Relink Docs site to a moved checkout"),
      );
      check(
        "its tasks carry no local path: the card says Remote only",
        chip("task-90")?.textContent.includes("Remote only"),
      );
      // A check that could not run is neither available nor missing.
      const gitpulsePath = repos
        .find((repo) => repo.id === "repo-0")
        .identity_key.replace(/^local:/, "")
        .replace(/\/\.git$/, "");
      uncheckableCheckouts.add(gitpulsePath);
      await refreshBoard();
      await wait(() => row("repo-0")?.dataset.checkout === "unknown");
      check(
        "a checkout that could not be checked says so instead of passing or failing",
        row("repo-0").textContent.includes("Not checked") &&
          !chip("task-1") &&
          (root.querySelector('[data-testid="checkout-unchecked"]')?.textContent ?? "").includes(
            "Operation not permitted",
          ),
      );
      // Rescan on that notice bumps `checkoutToken`, which reruns the checkout read.
      const probesBefore = uncheckableProbes;
      const rescan = [...root.querySelectorAll('[data-testid="checkout-unchecked"] button')].find(
        (b) => b.textContent.trim() === "Rescan",
      );
      check(
        "the unchecked-checkout notice is a gp-notice, tone unknown, with a Rescan action",
        root.querySelector('[data-testid="checkout-unchecked"]')?.dataset.tone === "unknown" &&
          Boolean(rescan),
      );
      rescan?.click();
      await wait(() => uncheckableProbes > probesBefore);
      check(
        "Rescan reruns the checkout read, and a check that still cannot run stays unknown",
        uncheckableProbes > probesBefore &&
          Boolean(root.querySelector('[data-testid="checkout-unchecked"]')),
      );
      uncheckableCheckouts.clear();
      guardStep = "checkouts: relink";
      pickFolderResult = "/relocated/Manvi";
      button("Relink Manvi to a moved checkout").click();
      await wait(() => relinkPrompt("Manvi"));
      button("Relink", relinkPrompt("Manvi")).click();
      await wait(() => row("repo-1")?.dataset.checkout === "available");
      check(
        "relinking clears the mark from the row and the cards",
        !row("repo-1").textContent.includes("Missing") && !chip("task-3"),
      );
      pickFolderResult = "/fixture/Docs";
      button("Link Docs site to a local checkout").click();
      await wait(() => relinkPrompt("Docs site"));
      check(
        "linking a remote-only repository says it had no local checkout",
        relinkPrompt("Docs site").textContent.includes("had no local checkout"),
      );
      button("Relink", relinkPrompt("Docs site")).click();
      await wait(() => row("repo-remote")?.dataset.checkout === "available");
      check(
        "once linked it is an ordinary local repository, with its task still on it",
        !chip("task-90") &&
          tasks.find((task) => task.id === "task-90").repository_ids[0] === "repo-remote",
      );
      missingCheckouts.clear();
      tasks = tasks.filter((task) => task.id !== "task-90");
      repos.splice(
        repos.findIndex((repo) => repo.id === "repo-remote"),
        1,
      );
      await refreshBoard();
      await wait(() => !row("repo-remote"));
    } catch (error) {
      check(
        `the checkout checks ran to the end (${error.message} at ${guardStep}; rows=${[...root.querySelectorAll("[data-repository-row]")].map((el) => `${el.dataset.repositoryRow}:${el.dataset.checkout}:${el.querySelector("button")?.title}`).join(" | ")}; unchecked=${root.querySelector('[data-testid="checkout-unchecked"]')?.textContent})`,
        false,
      );
    }

    // ---- Every page of a column, in both layouts -------------------------
    try {
      guardStep = "paging";
      for (let i = 0; i < 35; i++)
        tasks.push(
          makeTask(
            `task-${300 + i}`,
            `Paged review ${String(i + 1).padStart(2, "0")}`,
            "repo-0",
            "review",
          ),
        );
      // The rest of the column is read on its own; held here, the list shows
      // what is loaded and that the rest is coming, and offers no button for it.
      holdFill = true;
      await refreshBoard();
      button("List").click();
      await wait(
        () =>
          heldFill.length > 0 && root.querySelector('[data-task-list] [data-task-paging="review"]'),
      );
      const paging = () => root.querySelector('[data-task-list] [data-task-paging="review"]');
      const pagedRows = () =>
        [...root.querySelectorAll("[data-task-list] [data-task-card]")].filter((el) =>
          el.textContent.includes("Paged review"),
        ).length;
      check(
        "while the rest of a column loads, the list says how much is loaded and that the rest is coming",
        /^Review: 30 of \d+/.test(paging().querySelector(".paging-count").textContent.trim()) &&
          paging().textContent.includes("Loading the rest") &&
          !button("Load more Review tasks") &&
          pagedRows() < 35,
      );
      heldFill.forEach((release) => {
        release();
      });
      heldFill = [];
      holdFill = false;
      await wait(() => pagedRows() === 35);
      check(
        "the list layout reaches every task in the column without a click",
        pagedRows() === 35 && !paging() && !button("Load more Review tasks"),
      );
      // Where the automatic read cannot go on (here a page fails), the column
      // keeps its own controls, named for what they do, and says how much it
      // holds. A refresh reads a column it had filled back 200 at a time, so
      // the column has to pass 200 cards for the fill to be needed at all.
      failFill = 1;
      for (let i = 35; i < 240; i++)
        tasks.push(
          makeTask(
            `task-${2300 + i}`,
            `Paged review ${String(i + 1).padStart(3, "0")}`,
            "repo-0",
            "review",
          ),
        );
      button("Board").click();
      await settle(200);
      await refreshBoard();
      const review = () => root.querySelector('[data-task-column="review"]');
      const reviewPaged = () =>
        [...(review()?.querySelectorAll("[data-task-card]") ?? [])].filter((el) =>
          el.textContent.includes("Paged review"),
        ).length;
      await wait(() => button("Load more Review tasks", review()));
      const fillBanner = () =>
        [...root.querySelectorAll('[role="alert"]')].find((el) =>
          /all tasks/i.test(el.textContent),
        );
      check(
        "where the board cannot read the rest on its own, it says so, and the column offers Load more and Load all, named for what they do",
        Boolean(fillBanner()) &&
          Boolean(button("Load all Review tasks", review())) &&
          !button("Next", review()) &&
          !review().querySelector('[data-testid="task-column-filling"]') &&
          reviewPaged() < 240,
      );
      // The next change re-reads, the rest arrives, and the board's own
      // failure clears with it: it was never the reader's to dismiss.
      await emit("workbench-changed", { sequence: null, source: "external" });
      await wait(() => reviewPaged() === 240);
      await settle(300);
      check(
        "once a later read reaches the end, the failed read's banner clears on its own",
        !fillBanner() && !review().querySelector("[data-task-paging]"),
      );
      // Load more continues a column by hand where the read stopped, 200 at a time.
      tasks = tasks.filter((task) => !task.title.startsWith("Paged review"));
      for (let i = 0; i < 260; i++)
        tasks.push(
          makeTask(
            `task-${2600 + i}`,
            `Paged backlog ${String(i + 1).padStart(3, "0")}`,
            "repo-0",
            "backlog",
          ),
        );
      failFill = 1;
      await emit("workbench-changed", { sequence: null, source: "external" });
      const backlogCol = () => root.querySelector('[data-task-column="backlog"]');
      const backlogPaged = () =>
        [...(backlogCol()?.querySelectorAll("[data-task-card]") ?? [])].filter((el) =>
          el.textContent.includes("Paged backlog"),
        ).length;
      await wait(() => button("Load more Backlog tasks", backlogCol()));
      const shortBy = 260 - backlogPaged();
      for (
        let clicks = 0;
        clicks < 3 && button("Load more Backlog tasks", backlogCol());
        clicks++
      ) {
        button("Load more Backlog tasks", backlogCol()).click();
        await wait(() => !button("Load more Backlog tasks", backlogCol())?.disabled);
        await settle(200);
      }
      check(
        `and Load more continues the column from where it stopped (${shortBy} were short)`,
        shortBy > 0 && backlogPaged() === 260 && !backlogCol().querySelector("[data-task-paging]"),
      );
      tasks = tasks.filter((task) => !task.title.startsWith("Paged backlog"));
      await refreshBoard();
      await settle(200);
    } catch (error) {
      check(`the paging checks ran to the end (${error.message} at ${guardStep})`, false);
    } finally {
      failFill = 0;
      holdFill = false;
      heldFill.splice(0).forEach((release) => {
        release();
      });
    }

    // ---- ft-1259cd60 / ft-608b881a: what a refresh keeps, where a move lands, one event once -----
    try {
      guardStep = "board paging";
      for (let i = 0; i < 65; i++)
        tasks.push(
          makeTask(
            `task-${500 + i}`,
            `Wave4 review ${String(i + 1).padStart(2, "0")}`,
            "repo-0",
            "review",
          ),
        );
      boardRuns = [];
      boardDecisions = [];
      root.querySelector('button[aria-label="Refresh"]').click();
      await settle(300);
      const review = () => root.querySelector('[data-task-column="review"]');
      const waveCards = () =>
        [...review().querySelectorAll("[data-task-card]")].filter((el) =>
          el.textContent.includes("Wave4 review"),
        ).length;
      const reviewWhole = () => waveCards() === 65 && !review().querySelector("[data-task-paging]");
      await wait(reviewWhole);
      const refreshes = () => ipcMethods.filter((method) => method === "repositories.list").length;
      let reads = refreshes();
      const listsBefore = ipcMethods.filter((method) => method === "items.list").length;
      await emit("workbench-changed", { sequence: 100 });
      await wait(() => refreshes() > reads);
      await settle(500);
      check(
        "a workbench change after the board read every page keeps every card loaded",
        reviewWhole(),
      );
      // A column the board read on 200 at a time is read back that way: one
      // request per column (Review holds more than 60 here) and one for the
      // archive's count, not one per 30 cards.
      const listsPerChange =
        ipcMethods.filter((method) => method === "items.list").length - listsBefore;
      check(
        `one change re-reads each column in as few requests as it holds pages of 200 (${listsPerChange} reads)`,
        listsPerChange === 6,
      );
      // One write is announced twice by the host (the command, then the
      // data_version poll), and the poll cannot say whether an agent's write
      // landed in the same tick. Here one did, after the local write's refresh
      // had already read the board: dropping the poll as an echo lost it.
      // The local write's own refresh finishes first, so only the poll can
      // bring the agent's task in; it comes well inside the watcher's tick
      // window after the local write (the old echo window was 3 s).
      reads = refreshes();
      const localAt = Date.now();
      await emit("workbench-changed", { sequence: 101 });
      await wait(() => refreshes() > reads);
      await settle(150);
      tasks.push(makeTask("task-4990", "Filed by an agent in the same tick", "repo-0", "review"));
      await emit("workbench-changed", { sequence: null, source: "external" });
      const pollAfterMs = Date.now() - localAt;
      let arrived = true;
      try {
        await wait(() => Boolean(card("task-4990")));
      } catch {
        arrived = false;
      }
      await settle(900);
      check(
        `an agent's write in the same poll tick as a local one still reaches the board (poll ${pollAfterMs} ms after the write; ${refreshes() - reads} refreshes)`,
        arrived && pollAfterMs < 3_000,
      );
      check(
        `and one write with its poll costs at most two refreshes (${refreshes() - reads})`,
        refreshes() - reads <= 2,
      );
      tasks = tasks.filter((task) => task.id !== "task-4990");
      reads = refreshes();
      await emit("workbench-changed", { sequence: null, source: "external" });
      await wait(() => refreshes() > reads);
      check("a change from outside the app still refreshes the board", refreshes() - reads === 1);
      // A reader typing: the board keeps its cards, marked busy, while the load is pending.
      const searchBox = root.querySelector('[aria-label="Search tasks"]');
      const columns = () => root.querySelector('[data-testid="task-columns"]');
      const typed = [],
        counts = [];
      for (const text of ["Wa", "Wav", "Wave", "Wave4"]) {
        searchBox.focus();
        await change(searchBox, text);
        typed.push(root.querySelectorAll("[data-task-card]").length > 0 && Boolean(columns()));
        counts.push(
          `${text}:${root.querySelectorAll("[data-task-card]").length}/${columns()?.getAttribute("aria-busy")}`,
        );
      }
      check(
        `typing in search never empties the board while its load is pending (${counts.join(" ")})`,
        typed.every(Boolean),
      );
      await settle(600);
      await click("Clear task search");
      await settle(500);
      // Keyboard move to the bottom of a column with more behind it.
      guardStep = "move to the end of a paged column";
      await wait(reviewWhole);
      const lastReview = () =>
        Math.max(
          ...tasks
            .filter((task) => task.status === "review" && task.id !== "task-1")
            .map((task) => task.position),
        );
      const inProgressOf1 = tasks.find((task) => task.id === "task-1").status;
      card("task-1").focus();
      card("task-1").dispatchEvent(
        new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true, cancelable: true }),
      );
      await wait(() => tasks.find((task) => task.id === "task-1").status === "review");
      await settle(400);
      check(
        "a card moved to the bottom of a paged column sorts after every card in it, so it is still there on reload",
        inProgressOf1 !== "review" &&
          tasks.find((task) => task.id === "task-1").position > lastReview(),
      );
      check("and it is on screen", Boolean(review().querySelector('[data-card-id="task-1"]')));
      // Nothing changing costs nothing: no polls on a visible, idle board.
      guardStep = "idle board";
      await settle(1200);
      const idleFrom = ipcMethods.length;
      await new Promise((resolve) => setTimeout(resolve, 10_000));
      check(
        `a visible board with no writes makes no IPC in 10 s${ipcMethods.length === idleFrom ? "" : ` (${ipcMethods.slice(idleFrom).join(",")})`}`,
        ipcMethods.length === idleFrom,
      );
      // Leave the fixture as the next checks expect it.
      tasks = tasks
        .filter((task) => !task.title.startsWith("Wave4 review"))
        .map((task) =>
          task.id === "task-1" ? { ...task, status: "in_progress", position: 1 } : task,
        );
      root.querySelector('button[aria-label="Refresh"]').click();
      await settle(300);
    } catch (error) {
      check(`the board refresh checks ran to the end (${error.message} at ${guardStep})`, false);
    }

    // ---- Load all tasks: a search past the store's 200-row page ------------
    try {
      guardStep = "load all";
      for (let i = 0; i < 450; i++)
        tasks.push(
          makeTask(
            `task-${700 + i}`,
            `Bulkload item ${String(i + 1).padStart(3, "0")}`,
            "repo-0",
            "backlog",
          ),
        );
      root.querySelector('button[aria-label="Refresh"]').click();
      await settle(300);
      const searchBox = root.querySelector('[aria-label="Search tasks"]');
      const coverage = () =>
        root.querySelector('[data-testid="task-query-coverage"]')?.textContent ?? "";
      const bulkCards = () =>
        [...root.querySelectorAll("[data-task-card]")].filter((el) =>
          el.textContent.includes("Bulkload item"),
        ).length;
      // A search over more tasks than one page reads the rest on its own,
      // 200 at a time. Held here, it says it is partial and that the rest is
      // coming; it never reads as everything that matches.
      const refreshes = () => ipcMethods.filter((method) => method === "repositories.list").length;
      // The Refresh above set the backlog column filling; let it finish so
      // what is held below is the search's own read, not the column's.
      const pagingLeft = () =>
        [...root.querySelectorAll("[data-task-paging]")]
          .map((el) => `${el.dataset.taskPaging}: ${el.textContent.replace(/\s+/g, " ").trim()}`)
          .join(" | ");
      try {
        await wait(
          () =>
            !root.querySelector('[data-testid="task-column-filling"]') &&
            !root.querySelector("[data-task-paging]"),
        );
      } catch (error) {
        throw Error(
          `${error.message}; columns still paging: ${pagingLeft()}; banner: ${root.querySelector('[role="alert"]')?.textContent ?? "none"}`,
        );
      }
      holdFill = true;
      await change(searchBox, "is:feature");
      await wait(
        () => heldFill.length > 0 && root.querySelector('[data-testid="task-search-filling"]'),
      );
      check(
        `a search over more tasks than one page says it is partial while it reads the rest (${coverage()})`,
        /in 200 of \d+ tasks/.test(coverage()) &&
          Boolean(root.querySelector('[data-testid="task-search-filling"]')) &&
          !button("Load more tasks") &&
          !button("Load all tasks"),
      );
      const total = Number(
        /in [\d,]+ of ([\d,]+) tasks/.exec(coverage())?.[1]?.replaceAll(",", "") ?? 0,
      );
      // A background refresh that lands while that read is under way replaces
      // the set it was reading on from; the read gives way and starts again
      // from the fresh set, so no page is lost or shown twice and the board is
      // not left loading.
      guardStep = "a background refresh during the automatic read";
      const deferred = refreshes();
      await emit("workbench-changed", { sequence: 199 });
      await wait(() => refreshes() > deferred && heldFill.length > 1);
      heldFill.forEach((release) => {
        release();
      });
      heldFill = [];
      holdFill = false;
      await wait(() => coverage().includes("in all"));
      check(
        `a background refresh during the automatic read neither loses nor repeats a task, and leaves nothing loading (${coverage()})`,
        bulkCards() === 450 &&
          new Set([...root.querySelectorAll("[data-task-card]")].map((el) => el.dataset.cardId))
            .size === root.querySelectorAll("[data-task-card]").length &&
          !button("Load all tasks") &&
          !button("Load more tasks") &&
          !root.querySelector('[data-testid="task-search-filling"]'),
      );
      guardStep = "load all";
      await click("Clear task search");
      await wait(
        () =>
          !root.querySelector('[data-testid="task-column-filling"]') &&
          !root.querySelector("[data-task-paging]"),
      );
      await settle(400);
      const listed = ipcMethods.filter((method) => method === "items.list").length;
      await change(searchBox, "is:feature");
      await wait(() => coverage().includes("in all"));
      await settle(300);
      const pages = ipcMethods.filter((method) => method === "items.list").length - listed;
      // One read of the archive's count, then each page of 200 once.
      check(
        `the automatic read reads every page once (${pages} reads for ${total} tasks: ${coverage()})`,
        bulkCards() === 450 && total > 400 && pages === 1 + Math.ceil(total / 200),
      );
      const reads = refreshes();
      await emit("workbench-changed", { sequence: 200 });
      await wait(() => refreshes() > reads);
      await settle(500);
      check(
        `a workbench change after the search read everything keeps every task loaded (${coverage()})`,
        coverage().includes("in all") && bulkCards() === 450,
      );
      // Where the search's own read stops (here a page fails) it offers Load
      // more. A background refresh checks the board is idle, then reads the
      // catalog; a Load more clicked in that gap used to have its page thrown
      // away by the refresh's revision bump, and the board stayed loading.
      guardStep = "load more during a background refresh";
      await click("Clear task search");
      await wait(
        () =>
          !root.querySelector('[data-testid="task-column-filling"]') &&
          !root.querySelector("[data-task-paging]"),
      );
      await settle(300);
      failFill = 1;
      await change(searchBox, "is:feature");
      await wait(() => button("Load more tasks"));
      check(
        `where the search cannot read the rest on its own it says it is partial and offers Load more (${coverage()})`,
        /in 200 of \d+ tasks/.test(coverage()) && Boolean(button("Load all tasks")),
      );
      holdCatalog = true;
      await emit("workbench-changed", { sequence: 198 });
      await wait(() => heldCatalog.length > 0);
      holdPages = true;
      button("Load more tasks").click();
      await wait(() => heldPages.length > 0);
      heldCatalog.splice(0).forEach((release) => {
        release();
      });
      holdCatalog = false;
      await settle(200);
      const gaveWay = refreshes();
      heldPages.splice(0).forEach((release) => {
        release();
      });
      holdPages = false;
      await settle(400);
      check(
        `a Load more clicked while a background refresh starts still lands, and the board is not left loading (${coverage()})`,
        /in 400 of \d+ tasks/.test(coverage()) &&
          Boolean(button("Load all tasks")) &&
          !button("Load all tasks").disabled,
      );
      await wait(() => refreshes() > gaveWay);
      await wait(() => coverage().includes("in all"));
      await settle(300);
      check(
        `the refresh that gave way runs once the board is idle, keeps both pages, and the read goes on to the end (${coverage()})`,
        bulkCards() === 450,
      );
      await click("Clear task search");
      await settle(400);
      // Browsing, a column's first page is 30 cards and the board reads the
      // rest 200 at a time on its own. Past 600 cards a refresh used to cut it
      // to 600 (20 pages of 30), and past 256 the verdict read refused the
      // board outright.
      guardStep = "load all in a column";
      for (let i = 450; i < 650; i++)
        tasks.push(
          makeTask(
            `task-${700 + i}`,
            `Bulkload item ${String(i + 1).padStart(3, "0")}`,
            "repo-0",
            "backlog",
          ),
        );
      verdictReads.length = 0;
      root.querySelector('button[aria-label="Refresh"]').click();
      await settle(300);
      const backlog = () => root.querySelector('[data-task-column="backlog"]');
      const backlogCards = () => backlog()?.querySelectorAll("[data-task-card]").length ?? 0;
      const backlogTotal = tasks.filter(
        (task) => task.status === "backlog" && !task.archived && !deleted.has(task.id),
      ).length;
      await wait(() => backlogCards() === backlogTotal);
      await settle(300);
      check(
        `the board reads a column past 600 cards to its end on its own (${backlogCards()} of ${backlogTotal})`,
        backlogTotal > 600 && !backlog().querySelector("[data-task-paging]"),
      );
      check(
        `a board past one verdict read reads its verdicts in parts (${verdictReads.map((ids) => ids.length).join(",")})`,
        verdictReads.length > 1 &&
          verdictReads.every((ids) => ids.length <= 256) &&
          !root.querySelector('[data-testid="board-verdicts-error"]'),
      );
      const columnReads = refreshes();
      await emit("workbench-changed", { sequence: 201 });
      await wait(() => refreshes() > columnReads);
      await settle(600);
      check(
        `a workbench change keeps a column loaded past 600 cards (${backlogCards()} of ${backlogTotal})`,
        backlogCards() === backlogTotal,
      );
      tasks = tasks.filter((task) => !task.title.startsWith("Bulkload item"));
      root.querySelector('button[aria-label="Refresh"]').click();
      await settle(300);
    } catch (error) {
      check(`the load-all checks ran to the end (${error.message} at ${guardStep})`, false);
    } finally {
      holdFill = false;
      heldFill.splice(0).forEach((release) => {
        release();
      });
      failFill = 0;
      holdCatalog = false;
      heldCatalog.splice(0).forEach((release) => {
        release();
      });
      holdPages = false;
      heldPages.splice(0).forEach((release) => {
        release();
      });
    }

    // ---- Work-in-progress limits, lanes and saved views, per board --------
    try {
      guardStep = "views: scopes";
      await showAllScopes();
      const viewMenu = () => document.querySelector('[data-testid="task-view-menu"]');
      const openView = async () => {
        if (!viewMenu()) {
          root.querySelector("[data-task-view-toggle]").click();
          await settle();
        }
        return viewMenu();
      };
      const closeView = async () => {
        if (viewMenu()) {
          root.querySelector("[data-task-view-toggle]").click();
          await settle();
        }
      };
      const column = (status) => root.querySelector(`[data-task-column="${status}"]`);
      const head = (status) =>
        root.querySelector(`[data-task-column-head="${status}"]`) ?? column(status);
      const wipInput = (status) => viewMenu().querySelector(`[data-task-wip-input="${status}"]`);
      // The column counts what the board reads: live tasks that are not archived.
      // The archive block above files Ready tasks away without moving them.
      const readyTotal = () =>
        tasks.filter((task) => !deleted.has(task.id) && !task.archived && task.status === "ready")
          .length;

      guardStep = "views: wip";
      await openView();
      const limit = readyTotal() - 1;
      await change(wipInput("ready"), String(limit), "change");
      await closeView();
      const loadedReady = column("ready").querySelectorAll("[data-task-card]").length;
      check(
        "a column over its work-in-progress limit is marked over it, in its head",
        column("ready").dataset.wip === "over" &&
          Boolean(column("ready").querySelector('[data-testid="task-column-over"]')) &&
          column("ready").querySelector('[data-testid="task-column-count"]').textContent.trim() ===
            `${readyTotal()}/${limit}`,
      );
      check(
        "over is judged on the column's total, not on the page loaded",
        loadedReady <= limit || readyTotal() <= 30,
      );
      check(
        "a column with no limit carries no mark",
        !column("review")?.dataset.wip &&
          !column("review")?.querySelector('[data-testid="task-column-over"]'),
      );
      await openView();
      await change(wipInput("ready"), String(readyTotal()), "change");
      await closeView();
      check(
        "exactly at the limit is not over it",
        column("ready").dataset.wip === "at" &&
          !column("ready").querySelector('[data-testid="task-column-over"]'),
      );
      await openView();
      await change(wipInput("ready"), "0", "change");
      check(
        "a limit the board cannot hold is refused, and the box says none",
        wipInput("ready").value === "" && !get(interfaceStore).taskBoards.global,
      );
      await change(wipInput("ready"), String(limit), "change");
      await closeView();
      workspaceTab("Developer tools").click();
      await settle(400);
      await openView();
      check(
        "limits belong to one board: the workspace's board has none",
        wipInput("ready").value === "" &&
          get(interfaceStore).taskBoards.global?.wip.ready === limit,
      );
      await closeView();
      await showAllScopes();
      await settle(200);
      check("and the global board still has its own", column("ready").dataset.wip === "over");
      await openView();
      await change(wipInput("ready"), "", "change");
      await closeView();
      check("clearing the limit clears the mark", !column("ready").dataset.wip);

      guardStep = "views: lanes";
      await openView();
      viewMenu().querySelector('[data-task-lane-option="owner"]').click();
      await settle(200);
      await closeView();
      const lanes = () => [...root.querySelectorAll(".columns [data-task-lane]")];
      const laneOf = (id) => card(id)?.closest("[data-task-lane]")?.dataset.taskLane;
      const ownerOf2 = tasks.find((task) => task.id === "task-2").owner;
      check(
        "owner lanes put each card in its owner's lane, unassigned last",
        lanes().length >= 2 &&
          laneOf("task-2") === `owner:${ownerOf2}` &&
          lanes().at(-1).dataset.taskLane === "owner:",
      );
      const drawnIds = [...root.querySelectorAll(".columns [data-task-card]")].map(
        (el) => el.dataset.cardId,
      );
      check(
        "every card is drawn once across the lanes",
        drawnIds.length > 0 && new Set(drawnIds).size === drawnIds.length,
      );
      const heads = root.querySelectorAll("[data-task-column-head]").length;
      check(
        "the column heads, with counts and limits, are drawn once above the lanes",
        heads > 0 &&
          lanes().every((lane) => lane.querySelectorAll("[data-task-column]").length === heads),
      );
      guardStep = `views: lane move from ${card("task-2")?.closest("[data-task-column]")?.dataset.taskColumn}`;
      const order = ["backlog", "ready", "in_progress", "review", "done"];
      const from = card("task-2").closest("[data-task-column]").dataset.taskColumn,
        to = order[order.indexOf(from) - 1];
      const before = writes.length;
      card("task-2").focus();
      card("task-2").dispatchEvent(
        new KeyboardEvent("keydown", { key: "ArrowLeft", bubbles: true, cancelable: true }),
      );
      await wait(
        () =>
          writes.length > before &&
          card("task-2")?.closest("[data-task-column]")?.dataset.taskColumn === to,
      );
      await settle();
      check(
        "after ArrowLeft the moved card holds focus",
        document.activeElement === card("task-2"),
      );
      check(
        "after ArrowLeft the live region names the new column",
        /moved to /.test(
          root.querySelector('[role="status"][aria-live="polite"].sr-only')?.textContent ?? "",
        ) &&
          root
            .querySelector('[role="status"][aria-live="polite"].sr-only')
            .textContent.toLowerCase()
            .includes(to.replace("_", " ")),
      );
      check(
        "a keyboard move in a lane changes the status and keeps the card in its lane",
        writes.at(-1).status === to &&
          writes.at(-1).owner === ownerOf2 &&
          laneOf("task-2") === `owner:${ownerOf2}`,
      );
      guardStep = `views: lane move back; now ${card("task-2")?.closest("[data-task-column]")?.dataset.taskColumn} writes=${writes.length}`;
      card("task-2").focus();
      card("task-2").dispatchEvent(
        new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true, cancelable: true }),
      );
      await wait(() => tasks.find((task) => task.id === "task-2").status === from);
      await openView();
      viewMenu().querySelector('[data-task-lane-option="status"]').click();
      await settle(200);
      check(
        "status lanes are not drawn on the board, and the menu says why",
        lanes().length === 0 &&
          Boolean(viewMenu().querySelector('[data-testid="task-lanes-note"]')),
      );
      await closeView();
      button("List").click();
      await settle(200);
      const listLanes = [...root.querySelectorAll("[data-task-list] [data-task-lane]")].map(
        (el) => el.dataset.taskLane,
      );
      check(
        "in the list, status lanes group the rows by status",
        listLanes.length >= 2 &&
          [...root.querySelectorAll("[data-task-list] [data-task-card]")].every(
            (row) =>
              row.closest("[data-task-lane]")?.dataset.taskLane ===
              `status:${tasks.find((task) => task.id === row.dataset.cardId)?.status}`,
          ),
      );

      guardStep = "views: list in priority order";
      await openView();
      viewMenu().querySelector('[data-task-lane-option="none"]').click();
      await settle();
      viewMenu().querySelector('[data-task-order-option="priority"]').click();
      await settle(200);
      check(
        "the View menu offers the order and says what it does to the list",
        viewMenu()
          .querySelector('[data-task-order-option="priority"]')
          .getAttribute("aria-checked") === "true" &&
          Boolean(viewMenu().querySelector('[data-testid="task-order-note"]')),
      );
      await closeView();
      const rowPriority = (row) =>
        tasks.find((task) => task.id === row.dataset.cardId)?.priority ?? 2;
      const rows = [...root.querySelectorAll("[data-task-list] [data-task-card]")];
      const rowStatuses = new Set(
        rows.map((row) => tasks.find((task) => task.id === row.dataset.cardId)?.status),
      );
      check(
        `under Priority first the list puts the most urgent rows first across every status (${rows.map(rowPriority).join("")})`,
        rows.length > 2 &&
          rowStatuses.size >= 2 &&
          rows.every((row, i) => i === 0 || rowPriority(rows[i - 1]) <= rowPriority(row)),
      );
      await openView();
      viewMenu().querySelector('[data-task-order-option="board"]').click();
      await settle(200);
      await closeView();
      button("Board").click();
      await settle(150);

      guardStep = "views: saved";
      const showAll = async () => {
        const all = button("All", root.querySelector('nav[aria-label="Task scopes"]'));
        all.click();
        await wait(() => all.getAttribute("aria-pressed") === "true");
        await settle(400);
      };
      const viewsPanel = () => document.querySelector('[data-testid="task-saved-views"]');
      const viewsToggle = () => root.querySelector("[data-task-views-toggle]");
      const openViews = async () => {
        if (!viewsPanel()) {
          viewsToggle().click();
          await settle();
        }
        return viewsPanel();
      };
      const closeViews = async () => {
        if (viewsPanel()) {
          viewsToggle().click();
          await settle();
        }
      };
      const saveAs = async (name) => {
        await openViews();
        await change(viewsPanel().querySelector('input[aria-label="View name"]'), name);
        button("Save", viewsPanel()).click();
        await settle();
      };
      await openView();
      viewMenu().querySelector('[data-task-lane-option="owner"]').click();
      await settle();
      await closeView();
      if (!root.querySelector('[aria-label="Filter by priority"]')) {
        await click("Filters");
      }
      await change(root.querySelector('[aria-label="Filter by priority"]'), "1", "change");
      await saveAs("Owners");
      check(
        "saving a view names it on the control and keeps it for this board",
        viewsToggle().textContent.trim() === "Owners" &&
          get(interfaceStore).taskBoards.global?.views.some(
            (view) =>
              view.name === "Owners" && view.swimlane === "owner" && view.facet.priority === 1,
          ),
      );
      // Preference saves are deferred; leaving the page flushes them, as this does.
      interfaceStore.flush();
      check(
        "a saved view survives a reload: it is in the stored preferences",
        JSON.stringify({ ...localStorage }).includes("Owners"),
      );
      await closeViews();
      {
        // The panel opens leftwards from a trigger near the pane's edge. Placed by CSS inside the paint-contained pane it
        // was cut off at the pane edge (left edge x=109 at 1200 px), so the owner places it against the window instead.
        // The app frame stands in for the window at 1200 and 900 px: the panel must lie whole inside it, and outside the pane.
        const frame = document.getElementById("app");
        const fit = [];
        try {
          for (const width of [1200, 900]) {
            frame.style.width = `${width}px`;
            await settle(350);
            await closeViews();
            await openViews();
            const panel = viewsPanel(),
              box = panel.getBoundingClientRect(),
              edge = frame.getBoundingClientRect();
            fit.push(
              `${width}: ${Math.round(box.left)}..${Math.round(box.right)} in ${Math.round(edge.left)}..${Math.round(edge.right)}`,
            );
            check(
              `the saved-views panel lies whole inside a ${width} px window and is not inside the clipping pane (${fit.at(-1)})`,
              box.width > 0 &&
                box.height > 0 &&
                box.left >= edge.left - 1 &&
                box.right <= edge.right + 1 &&
                box.left >= 0 &&
                box.top >= 0 &&
                box.right <= innerWidth &&
                box.bottom <= innerHeight &&
                !panel.closest(".gp-pane"),
            );
            const toggleBox = viewsToggle().getBoundingClientRect();
            check(
              `and it opens under its trigger, not over it, at ${width} px`,
              box.top >= toggleBox.bottom - 1 || box.bottom <= toggleBox.top + 1,
            );
            // The View menu beside it is placed the same way and has the same failure.
            await closeViews();
            await openView();
            const menuBox = viewMenu().getBoundingClientRect();
            check(
              `the View menu lies whole inside a ${width} px window and is not inside the clipping pane (${Math.round(menuBox.left)}..${Math.round(menuBox.right)})`,
              menuBox.width > 0 &&
                menuBox.left >= edge.left - 1 &&
                menuBox.right <= edge.right + 1 &&
                menuBox.left >= 0 &&
                menuBox.top >= 0 &&
                menuBox.right <= innerWidth &&
                menuBox.bottom <= innerHeight &&
                !viewMenu().closest(".gp-pane"),
            );
            await closeView();
          }
        } finally {
          frame.style.width = "";
          await settle(350);
          await closeViews();
        }
      }
      await openView();
      viewMenu().querySelector('[data-task-lane-option="none"]').click();
      await settle();
      await closeView();
      button("List").click();
      await settle(150);
      await click("Clear filters");
      check(
        "changing what is on screen leaves the saved view, and the control stops naming it",
        viewsToggle().textContent.trim() === "Views",
      );
      await openViews();
      button("Owners", viewsPanel()).click();
      await settle(300);
      check(
        "applying a view puts back its layout, lanes and filters",
        get(interfaceStore).taskLayout === "board" &&
          get(interfaceStore).taskSwimlane === "owner" &&
          root.querySelector('[aria-label="Filter by priority"]')?.value === "1" &&
          lanes().length >= 1 &&
          viewsToggle().textContent.trim() === "Owners",
      );
      await closeViews();
      workspaceTab("Developer tools").click();
      await settle(400);
      await openViews();
      check(
        "views belong to one board: the workspace's board lists none of the global board's",
        !button("Owners", viewsPanel()) && viewsPanel().textContent.includes("None yet"),
      );
      await saveAs("Workspace view");
      await closeViews();
      await showAll();
      await openViews();
      check(
        "and the global board does not list the workspace's",
        Boolean(button("Owners", viewsPanel())) && !button("Workspace view", viewsPanel()),
      );
      viewsPanel().querySelector('[aria-label="Delete view Owners"]').click();
      await settle();
      check(
        "deleting a view removes it from this board only",
        !button("Owners", viewsPanel()) &&
          get(interfaceStore).taskBoards["workspace:workspace"]?.views.some(
            (view) => view.name === "Workspace view",
          ),
      );
      await closeViews();
      // Leave the board as the next checks expect it.
      interfaceStore.deleteTaskView(
        "workspace:workspace",
        get(interfaceStore).taskBoards["workspace:workspace"]?.views[0]?.id ?? "",
      );
      interfaceStore.setTaskSwimlane("none");
      await click("Clear filters");
      await settle(200);
    } catch (error) {
      check(
        `the board view checks ran to the end (${error.message} at ${guardStep}; error=${root.querySelector(".banner.error")?.textContent ?? ""})`,
        false,
      );
    }

    // ---- Claims the board's source-text tests used to make from the markup ---
    try {
      guardStep = "claims: chrome";
      const scopes = root.querySelector('nav[aria-label="Task scopes"]');
      button("All", scopes).click();
      await settle(400);
      if (button("Board")) {
        button("Board").click();
        await settle(200);
      }
      const drawn = root.textContent;
      const banned = [
        "GLOBAL BOARD",
        "WORKSPACE BOARD",
        "REPOSITORY BOARD",
        "Drop a Git repository",
        "Drop a task here",
        "Activity inbox",
        "Add repositories to start creating linked tasks",
      ];
      check(
        `the board chrome carries none of the generic marketing labels (${banned.filter((label) => drawn.includes(label)).join(", ")})`,
        banned.every((label) => !drawn.includes(label)),
      );
      check(
        "the header offers New task and an Inbox",
        Boolean(button("New task")) && Boolean(root.querySelector('[aria-label="Inbox"]')),
      );
      const urgent = card("task-2")?.querySelector('[aria-label$=" priority"]');
      check(
        "a card names its priority for a screen reader, not by colour alone",
        /^High priority$/.test(urgent?.getAttribute("aria-label") ?? ""),
      );

      guardStep = "claims: CI notices in the inbox";
      {
        // What `signals.record` leaves in the inbox (dc-store), plus a kind a newer store might write. The page
        // must draw the CI facts it understands and name the one it cannot, and one must not blank the other.
        const notice = (n, kind, title, extra = {}) => ({
          id: `event-${n}`,
          revision: 1,
          updated_at: 1000,
          source_sequence: n,
          task_id: "task-1",
          task_revision: 1,
          target_type: "run",
          target_id: "run-1",
          target_revision: 1,
          target_status: "current",
          kind,
          title,
          created_at: 1000,
          read_at: null,
          dismissed_at: null,
          snoozed_until: null,
          ...extra,
        });
        const facts = {
          source: "github",
          external_id: "77",
          kind: "ci_failed",
          conclusion: "failure",
          workflow: "CI",
          branch: "gitpulse/fix-1234abcd",
          url: "https://github.com/acme/app/actions/runs/77",
          head_sha: "b".repeat(40),
        };
        attentionRows = [
          notice(52, "run_ci_failed", "Coding agent branch failed CI", { signal: facts }),
          notice(51, "run_ci_passed", "Coding agent branch passed CI", {
            signal: {
              ...facts,
              source: "ci_local",
              kind: "ci_passed",
              conclusion: "success",
              workflow: "ci.local",
              url: null,
            },
          }),
          notice(50, "run_quarantined", "Coding agent was quarantined"),
        ];
        // (This is the notification inbox, not a board column.)
        const toggle = root.querySelector('.gp-icon-btn[aria-label="Inbox"]');
        const inbox = () => root.querySelector('section.inbox[aria-label="Inbox"]');
        if (!inbox()) toggle.click();
        // Three notices are a pile: the front card and a button that spreads them.
        // ("3 notifications, 2 unread": the label counts what is buried behind the front card.)
        const spread = () =>
          [...(inbox() ?? root).querySelectorAll("button")].find((el) =>
            el.textContent.trim().startsWith("3 notifications"),
          );
        await wait(() => Boolean(spread()));
        spread().click();
        await wait(() => inbox()?.querySelectorAll("article").length === 3);
        const rows = [...inbox().querySelectorAll("article")];
        check(
          "a failed CI notice says what failed, on which branch and how",
          /Coding agent branch failed CI/.test(rows[0].textContent) &&
            /CI · gitpulse\/fix-1234abcd · failure/.test(rows[0].textContent) &&
            rows[0].dataset.noticeKind === "run_ci_failed",
        );
        check(
          "a local CI result is marked as local",
          /ci\.local · gitpulse\/fix-1234abcd · success \(local\)/.test(rows[1].textContent),
        );
        check(
          "a CI notice opens its task",
          Boolean(button("Open", rows[0])) && Boolean(button("Open", rows[1])),
        );
        check(
          "a kind this version cannot read is a row that says so, not an error",
          /A notice this version of Waylode cannot read/.test(rows[2].textContent) &&
            /run_quarantined/.test(rows[2].textContent) &&
            !inbox().querySelector('[role="alert"]'),
        );
        check(
          "and offers nothing to open, since what it targets is unknown",
          !button("Open", rows[2]),
        );
        attentionRows = [];
        toggle.click();
        await settle();
      }

      guardStep = "claims: quick add dims";
      const quickRow = () => root.querySelector('[data-testid="task-quick-add-row"]');
      check(
        "the quick-add row is live while no task sheet is open",
        !editor() &&
          !quickRow().classList.contains("dimmed") &&
          !quickRow().querySelector("input").disabled,
      );
      card("task-3").dispatchEvent(new MouseEvent("click", { bubbles: true }));
      await wait(editor);
      check(
        "the quick-add row is dimmed and disabled while a task sheet is open",
        quickRow().classList.contains("dimmed") && quickRow().querySelector("input").disabled,
      );
      confirmAnswer = true;
      await click("Close task details");
      await wait(() => !editor());
      check(
        "closing the sheet brings the quick-add row back",
        !quickRow().classList.contains("dimmed") && !quickRow().querySelector("input").disabled,
      );

      guardStep = "claims: priority order locks moves";
      const readyIds = () =>
        [...root.querySelectorAll('[data-task-column="ready"] [data-task-card]')].map(
          (el) => el.dataset.cardId,
        );
      const pickOrder = async (option) => {
        root.querySelector("[data-task-view-toggle]").click();
        await settle();
        document
          .querySelector(`[data-testid="task-view-menu"] [data-task-order-option="${option}"]`)
          .click();
        await settle(200);
        root.querySelector("[data-task-view-toggle]").click();
        await settle();
      };
      await pickOrder("priority");
      const lockedFrom = readyIds(),
        lockedWrites = writes.length;
      const lockedCard = root.querySelector('[data-task-column="ready"] [data-task-card]');
      lockedCard.focus();
      lockedCard.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "ArrowDown",
          altKey: true,
          bubbles: true,
          cancelable: true,
        }),
      );
      await settle(300);
      check(
        "under Priority first a card is not moved within its column, and the board says why",
        writes.length === lockedWrites &&
          readyIds().join() === lockedFrom.join() &&
          /Switch to Board order/.test(
            root.querySelector('[role="status"][aria-live="polite"].sr-only')?.textContent ?? "",
          ),
      );
      await pickOrder("board");
      const freeFirst = root.querySelector('[data-task-column="ready"] [data-task-card]');
      freeFirst.focus();
      freeFirst.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "ArrowDown",
          altKey: true,
          bubbles: true,
          cancelable: true,
        }),
      );
      await wait(() => writes.length > lockedWrites);
      check(
        "back in Board order the same key moves the card with a write",
        writes.length === lockedWrites + 1,
      );

      guardStep = "claims: drop onto a column";
      // Every drag above is cancelled; this one is released over another
      // column, which is the only path that writes a status from a drag.
      {
        const pointer = (target, type, x, y) =>
          target.dispatchEvent(
            new PointerEvent(type, {
              bubbles: true,
              cancelable: true,
              composed: true,
              pointerId: 1,
              pointerType: "mouse",
              isPrimary: true,
              button: 0,
              buttons: type === "pointerup" ? 0 : 1,
              clientX: x,
              clientY: y,
            }),
          );
        const draggedId = readyIds()[0];
        const dragged = card(draggedId),
          from = tasks.find((task) => task.id === draggedId);
        const grabBox = dragged.getBoundingClientRect();
        const target = root.querySelector('[data-task-column="backlog"]').getBoundingClientRect();
        const dest = {
          x: target.left + target.width / 2,
          y: target.top + Math.min(target.height - 4, 60),
        };
        const dropWrites = writes.length;
        pointer(dragged, "pointerdown", grabBox.left + 10, grabBox.top + 10);
        pointer(dragged, "pointermove", dest.x, dest.y);
        await settle(80);
        pointer(dragged, "pointermove", dest.x, dest.y + 1);
        await settle(80);
        pointer(document.body, "pointerup", dest.x, dest.y + 1);
        await wait(() => tasks.find((task) => task.id === draggedId).status === "backlog");
        await settle(300);
        check(
          "releasing a dragged card over another column writes that status, once",
          writes.length === dropWrites + 1 &&
            writes.at(-1).id === draggedId &&
            writes.at(-1).status === "backlog",
        );
        check(
          "and the card is drawn in that column",
          Boolean(root.querySelector(`[data-task-column="backlog"] [data-card-id="${draggedId}"]`)),
        );
        tasks = tasks.map((task) =>
          task.id === draggedId ? { ...task, status: from.status, position: from.position } : task,
        );
      }

      {
        guardStep = "long column: every loaded card is drawn";
        // A column past 35 cards used to be windowed at a fixed row height
        // (cfac83b3, undone by 8a611e6e): cards painted over each other, the drop
        // slot was computed from the mounted cards only, and Home/End stopped at
        // the mounted ends. These drive the real drop, keys and re-render with 60
        // cards in one column, so none of it can come back unseen. The oracle is
        // the fixture's own column order (position, id), never the DOM. Board
        // order is on (pickOrder above), which is what makes a card movable.
        const LONG = 60,
          STEP = 100,
          BASE = 100000;
        const longTasks = Array.from({ length: LONG }, (_, i) => ({
          ...makeTask(
            `task-${5000 + i}`,
            `Windowed review ${String(i + 1).padStart(2, "0")}${i % 3 === 1 ? " with a long title that wraps across several lines of its card, so the card is taller than a fixed row slot would allow" : ""}`,
            "repo-0",
            "review",
          ),
          position: BASE + i * STEP,
        }));
        const movers = [0, 1].map((i) =>
          makeTask(`task-${5100 + i}`, `Windowed mover ${i + 1}`, "repo-0", "backlog"),
        );
        const longId = (i) => longTasks[i].id;
        const refreshLong = async () => {
          root.querySelector('button[aria-label="Refresh"]').click();
          await settle(300);
        };
        const reviewIds = () =>
          [...root.querySelectorAll('[data-task-column="review"] [data-task-card]')].map(
            (el) => el.dataset.cardId,
          );
        const positionOf = (id) => tasks.find((task) => task.id === id).position;
        const fixtureOrder = () =>
          tasks
            .filter((task) => task.status === "review" && !task.archived && !deleted.has(task.id))
            .sort((a, b) => a.position - b.position || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0))
            .map((task) => task.id);
        const settled = async (predicate) => {
          try {
            await wait(predicate);
            return true;
          } catch {
            return false;
          }
        };
        const keyDown = (el, key) =>
          el?.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }));
        const mid = (a, b) => Math.floor((positionOf(a) + positionOf(b)) / 2);
        try {
          tasks.push(...longTasks, ...movers);
          await refreshLong();
          const loadAll = () =>
            [
              ...(root.querySelector('[data-task-column="review"]')?.querySelectorAll("button") ??
                []),
            ].find((el) => /^Load all .* tasks$/.test(el.getAttribute("aria-label") ?? ""));
          await wait(
            () =>
              !loadAll() &&
              !root.querySelector('[data-task-column="review"] [data-task-paging]') &&
              reviewIds().length === fixtureOrder().length,
          );
          await settle(300);
          const order = fixtureOrder();
          check(
            `a column past 35 cards draws every one of them (${reviewIds().length} drawn of ${order.length})`,
            order.length > 35 && reviewIds().length === order.length,
          );
          check("and draws them in the column's order", reviewIds().join() === order.join());
          // Cards of different heights (the wrapping titles above) must each own a
          // slot: a fixed-height window painted a tall card over the next one.
          const boxes = reviewIds().map((id) => card(id).getBoundingClientRect());
          const heights = new Set(boxes.map((box) => Math.round(box.height)));
          const overlapped = boxes
            .map((box, i) => (i > 0 && box.top < boxes[i - 1].bottom - 1 ? reviewIds()[i] : null))
            .filter(Boolean);
          check(
            `cards of varied height (${heights.size} distinct heights) each get their own slot, none painted over the one before (overlaps: ${overlapped.slice(0, 5).join(", ") || "none"})`,
            heights.size > 1 && overlapped.length === 0 && boxes.every((box) => box.height > 0),
          );
          check(
            "every drawn card is its own task (title and id agree)",
            reviewIds().every((id) =>
              card(id)?.textContent.includes(tasks.find((task) => task.id === id)?.title),
            ) && reviewIds().length > 0,
          );

          guardStep = "long column: Home and End";
          const startCard = card(longId(30)) ?? card(order[Math.floor(order.length / 2)]);
          startCard?.focus();
          keyDown(document.activeElement, "End");
          await settle();
          check(
            "End on a card in a long column focuses the column's last card",
            document.activeElement?.dataset?.cardId === order.at(-1),
          );
          keyDown(document.activeElement, "Home");
          await settle();
          check(
            "Home focuses the column's first card",
            document.activeElement?.dataset?.cardId === order[0],
          );
          card(longId(40))?.focus();
          keyDown(document.activeElement, "ArrowDown");
          await settle();
          check(
            "ArrowDown deep in the column moves to the next card in the column",
            document.activeElement?.dataset?.cardId === longId(41),
          );

          guardStep = "long column: re-render keeps each card's element";
          const elements = new Map(order.map((id) => [id, card(id)]));
          card(longId(30))?.focus();
          tasks = tasks.map((task) =>
            task.id === longId(0)
              ? { ...task, position: BASE + (LONG + 5) * STEP, revision: task.revision + 1 }
              : task,
          );
          await refreshLong();
          const reordered = await settled(
            () =>
              reviewIds().join() === fixtureOrder().join() &&
              reviewIds().indexOf(longId(0)) > reviewIds().indexOf(longId(59)),
          );
          await settle(200);
          const swapped = order.filter((id) => card(id) === null || card(id) !== elements.get(id));
          check(
            `a reordered column keeps the same element on the same card id${swapped.length ? ` (changed: ${swapped.slice(0, 5).join(", ")} of ${swapped.length})` : ""}`,
            reordered && swapped.length === 0,
          );
          check(
            "a focused card keeps its focus, and its own element, when the column reorders around it",
            document.activeElement === elements.get(longId(30)) &&
              document.activeElement?.dataset?.cardId === longId(30),
          );
          check(
            "and each card still shows its own task after the reorder",
            reviewIds().length === order.length &&
              reviewIds().every((id) =>
                card(id).textContent.includes(tasks.find((task) => task.id === id).title),
              ),
          );
          tasks = tasks.filter((task) => task.id !== longId(10));
          await refreshLong();
          await settled(() => !card(longId(10)));
          await settle(200);
          check(
            "removing one card leaves every other card's element in place",
            reviewIds().length === order.length - 1 &&
              order
                .filter((id) => id !== longId(10))
                .every((id) => card(id) !== null && card(id) === elements.get(id)),
          );

          // Press `draggedId`, release it on the upper half of `targetId` (scrolled
          // into view, as a reader's drag would have it), and return what was written.
          const pointer = (target, type, x, y) =>
            target.dispatchEvent(
              new PointerEvent(type, {
                bubbles: true,
                cancelable: true,
                composed: true,
                pointerId: 1,
                pointerType: "mouse",
                isPrimary: true,
                button: 0,
                buttons: type === "pointerup" ? 0 : 1,
                clientX: x,
                clientY: y,
              }),
            );
          const dragBefore = async (draggedId, targetId) => {
            if (!card(draggedId) || !card(targetId)) return null;
            card(targetId).scrollIntoView({ block: "center" });
            await settle(60);
            const box = card(targetId).getBoundingClientRect(),
              grab = card(draggedId).getBoundingClientRect();
            const x = box.left + box.width / 2,
              y = box.top + 2,
              before = writes.length;
            pointer(card(draggedId), "pointerdown", grab.left + 10, grab.top + 10);
            pointer(card(draggedId), "pointermove", x, y);
            await settle(80);
            pointer(card(draggedId), "pointermove", x, y + 1);
            await settle(80);
            pointer(document.body, "pointerup", x, y + 1);
            await settled(() => writes.length > before);
            await settle(300);
            return { write: writes.at(-1), count: writes.length - before };
          };

          guardStep = "long column: drop far down";
          const far = await dragBefore(movers[0].id, longId(55));
          check(
            `a card dropped on the 56th task of a ${LONG}-card column lands between its 55th and 56th, with one write`,
            far !== null &&
              far.count === 1 &&
              far.write.id === movers[0].id &&
              far.write.status === "review" &&
              far.write.position === mid(longId(54), longId(55)),
          );
          await settled(() => reviewIds().includes(movers[0].id));
          await settle(200);
          check(
            "and it is drawn at that slot once the board reloads",
            reviewIds().indexOf(movers[0].id) > 0 &&
              reviewIds()[reviewIds().indexOf(movers[0].id) - 1] === longId(54) &&
              reviewIds()[reviewIds().indexOf(movers[0].id) + 1] === longId(55),
          );

          guardStep = "long column: drop within the column";
          const within = await dragBefore(longId(1), longId(58));
          check(
            "a card dragged down its own column counts its slot without itself, over cards that were never near it",
            within !== null &&
              within.count === 1 &&
              within.write.id === longId(1) &&
              within.write.status === "review" &&
              within.write.position === mid(longId(57), longId(58)),
          );
          await settled(
            () => reviewIds().indexOf(longId(1)) === reviewIds().indexOf(longId(58)) - 1,
          );
          await settle(200);
          check(
            "and the card is drawn just before the card it was dropped on",
            reviewIds().indexOf(longId(1)) === reviewIds().indexOf(longId(58)) - 1,
          );

          guardStep = "long column: list layout";
          await click("List view");
          const listRows = () => [...root.querySelectorAll("[data-task-list] [data-task-card]")];
          const listed = listRows().map((el) => el.dataset.cardId);
          const expectedRows = fixtureOrder();
          check(
            `the list layout draws every loaded card past 35 rows (${listed.length} rows, ${expectedRows.length} loaded in Review)`,
            listed.length > 35 && expectedRows.every((id) => listed.includes(id)),
          );
          listRows()[0]?.focus();
          keyDown(document.activeElement, "End");
          await settle();
          check(
            "End in the list focuses the list's last row",
            listRows().length > 0 && document.activeElement === listRows().at(-1),
          );
        } catch (error) {
          check(`the long-column checks ran to the end (${error.message} at ${guardStep})`, false);
        } finally {
          // Whatever failed above, the fixture goes back as the later blocks expect it.
          try {
            if (root.querySelector("[data-task-list]")) await click("Board view");
            tasks = tasks.filter((task) => !task.title.startsWith("Windowed"));
            await refreshLong();
          } catch (error) {
            check(`the long-column fixture was put back (${error.message})`, false);
          }
        }
      }

      guardStep = "claims: editor subtasks and shortcuts";
      {
        card("task-3").dispatchEvent(new MouseEvent("click", { bubbles: true }));
        await wait(editor);
        const part = (testid) => editor().querySelector(`[data-testid="${testid}"]`);
        const typed = async (text) => {
          await change(part("task-subtask-add-input"), text);
        };
        const row = (index) => part(`task-subtask-item-${index}`)?.querySelector(".subtask-text");
        const unsaved = () =>
          editor()?.querySelector("header small")?.textContent.trim() === "Unsaved";
        // Typing into a box that only stages something — a criterion not yet
        // added, a link search — is not an edit to the task. It used to mark the
        // sheet Unsaved, which then asked to discard edits nobody had made and
        // refused to accept a suggestion.
        await change(editor().querySelector('[data-testid="task-link-search"]'), "Find something");
        await typed("Write the tests");
        check(
          "typing in the link search or the add box does not mark the task Unsaved",
          !unsaved(),
        );
        await change(editor().querySelector('[data-testid="task-link-search"]'), "");
        check(
          "the criteria are one list: the raw text is behind Edit as text, and Extract waits for a checklist to extract",
          onScreen(part("task-subtask-add-input")) &&
            !onScreen(part("task-criteria")) &&
            !part("task-extract-subtasks"),
        );
        await typed("");
        check(
          "Add stays disabled until a subtask is typed",
          part("task-subtask-add-button").disabled === true,
        );
        await typed("Write the tests");
        check("and is enabled once one is", part("task-subtask-add-button").disabled === false);
        part("task-subtask-add-button").click();
        await settle();
        check(
          "Add lists the subtask, puts it in the criteria and clears the box",
          row(0)?.value === "Write the tests" &&
            part("task-criteria").value === "Write the tests" &&
            part("task-subtask-add-input").value === "" &&
            unsaved(),
        );
        await typed("Ship it");
        part("task-subtask-add-input").dispatchEvent(
          new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }),
        );
        await settle();
        check(
          "Enter in the box adds one too",
          row(1)?.value === "Ship it" && part("task-criteria").value === "Write the tests\nShip it",
        );
        await change(row(0), "Write the tests first ");
        check(
          "a row edits in place, keeping the space being typed",
          row(0)?.value === "Write the tests first " &&
            part("task-criteria").value === "Write the tests first \nShip it",
        );
        row(0).dispatchEvent(
          new KeyboardEvent("keydown", {
            key: "ArrowDown",
            altKey: true,
            bubbles: true,
            cancelable: true,
          }),
        );
        await settle();
        check(
          "Alt+Down moves a criterion down",
          part("task-criteria").value === "Ship it\nWrite the tests first ",
        );
        {
          // The same reorder for the pointer, which held its press so a cleared
          // row's blur cannot shift the index under it.
          const press = new MouseEvent("mousedown", { bubbles: true, cancelable: true });
          part("task-subtask-up-1").dispatchEvent(press);
          part("task-subtask-up-1").click();
          await settle();
          const upped = part("task-criteria").value === "Write the tests first \nShip it";
          part("task-subtask-down-0").click();
          await settle();
          check(
            `the up and down buttons reorder, and the ends cannot move past the list (criteria: ${JSON.stringify(part("task-criteria").value)})`,
            press.defaultPrevented &&
              upped &&
              part("task-criteria").value === "Ship it\nWrite the tests first " &&
              part("task-subtask-up-0").disabled &&
              part("task-subtask-down-1").disabled,
          );
          // A long criterion is read whole: its row grows rather than scrolling sideways.
          const oneLine = row(1).offsetHeight;
          await change(
            row(1),
            `Write the tests first ${"and cover every edge the parser meets ".repeat(8)}`,
          );
          check(
            `a long criterion's row grows to show all of it (${oneLine}px → ${row(1).offsetHeight}px)`,
            row(1).offsetHeight > oneLine * 1.5 && row(1).scrollHeight <= row(1).clientHeight + 1,
          );
          // Rows are reused by position, so a move hands the long text to
          // another box without an input event; and a list hidden behind "Edit
          // as text" had no width to measure. Either left text cut off below a
          // one-line box, with no scrollbar to show it was there.
          const fits = (index) => row(index).scrollHeight <= row(index).clientHeight + 1;
          part("task-subtask-up-1").click();
          await settle();
          check(
            `a moved criterion's rows refit: the long one grows where it lands, the short one shrinks (${row(0).offsetHeight}px, ${row(1).offsetHeight}px)`,
            fits(0) && row(0).offsetHeight > oneLine * 1.5 && row(1).offsetHeight <= oneLine + 1,
          );
          part("task-criteria-raw-toggle").click();
          await settle();
          part("task-criteria-raw-toggle").click();
          await settle(80);
          check(
            `rows refit after the list comes back from Edit as text (${row(0).offsetHeight}px)`,
            fits(0) && row(0).offsetHeight > oneLine * 1.5,
          );
          {
            // A narrower sheet wraps the same text onto more lines; the row has
            // to follow its width, not only its text.
            // The sheet's own width is owned by its strip (an inline width on it
            // is ignored), so the criteria section stands in for a narrower sheet.
            const wide = row(0).offsetHeight;
            const section = part("task-criteria-section");
            // The refit follows the width on a later frame, and a fixed 120 ms only guessed at when: on the
            // Linux runner the row had not moved yet in two runs of three. Wait for it to have moved.
            section.style.width = "60%";
            await untilGone(() => row(0).offsetHeight <= wide);
            const narrow = row(0).offsetHeight;
            const fitsNarrow = fits(0);
            section.style.width = "";
            await untilGone(() => row(0).offsetHeight > wide + 1);
            check(
              `a row refits when the sheet's width changes (${wide}px → ${narrow}px → ${row(0).offsetHeight}px)`,
              fitsNarrow && narrow > wide && fits(0) && row(0).offsetHeight <= wide + 1,
            );
          }
          part("task-subtask-down-0").click();
          await settle();
          await change(row(1), "Write the tests first ");
          check("and shrinks back when it is short again", row(1).offsetHeight <= oneLine + 1);
        }
        part("task-subtask-remove-1").click();
        await settle();
        check(
          "Remove drops that subtask and keeps the other",
          row(0)?.value === "Ship it" &&
            !part("task-subtask-item-1") &&
            part("task-criteria").value === "Ship it",
        );
        check(
          "Split says it reads the saved criteria while the list on screen differs from them",
          Boolean(editor().querySelector('[data-testid="task-split-unsaved"]')),
        );
        {
          // A cleared row removes itself when it loses focus. Pressing its own X
          // used to blur it first (one removal) and then click the next row's
          // reused button (a second), so the X's press keeps focus where it is.
          for (const text of ["Gamma", "Delta"]) {
            await typed(text);
            part("task-subtask-add-input").dispatchEvent(
              new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }),
            );
            await settle();
          }
          await change(row(1), "");
          const press = new MouseEvent("mousedown", { bubbles: true, cancelable: true });
          part("task-subtask-remove-1").dispatchEvent(press);
          part("task-subtask-remove-1").click();
          await settle();
          check(
            `removing a cleared row takes that row only (criteria: ${JSON.stringify(part("task-criteria").value)})`,
            press.defaultPrevented && part("task-criteria").value === "Ship it\nDelta",
          );
          // With a row after it: moving on before removing used to send focus to
          // a row the removal then deleted, leaving it on nothing.
          await typed("Omega");
          part("task-subtask-add-input").dispatchEvent(
            new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }),
          );
          await settle();
          await change(row(1), "");
          row(1).focus();
          row(1).dispatchEvent(
            new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }),
          );
          await settle();
          check(
            `Enter on a cleared row removes that row only and stays on the row that took its place (criteria: ${JSON.stringify(part("task-criteria").value)})`,
            part("task-criteria").value === "Ship it\nOmega" &&
              document.activeElement === row(1) &&
              row(1)?.value === "Omega",
          );
          part("task-subtask-remove-1")?.click();
          await settle();
        }
        {
          const data = new DataTransfer();
          data.setData("text/plain", "- [ ] Gamma\n2. Delta\n\nship it");
          part("task-subtask-add-input").dispatchEvent(
            new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true }),
          );
          await settle();
          check(
            `pasting lines adds one criterion each, markers stripped, a repeat refused and said so (criteria: ${JSON.stringify(part("task-criteria").value)}; note: ${JSON.stringify(editor().querySelector("footer [role=status]")?.textContent ?? "")})`,
            part("task-criteria").value === "Ship it\nGamma\nDelta" &&
              /1 not added: already listed/.test(editor().textContent),
          );
          part("task-subtask-remove-2")?.click();
          await settle();
          part("task-subtask-remove-1")?.click();
          await settle();
          const headed = new DataTransfer();
          headed.setData("text/plain", "Subtasks:\n• Gamma\n• Delta");
          part("task-subtask-add-input").dispatchEvent(
            new ClipboardEvent("paste", { clipboardData: headed, bubbles: true, cancelable: true }),
          );
          await settle();
          check(
            `a pasted list keeps its items and drops the heading over them (criteria: ${JSON.stringify(part("task-criteria").value)})`,
            part("task-criteria").value === "Ship it\nGamma\nDelta",
          );
          part("task-subtask-remove-2")?.click();
          await settle();
          part("task-subtask-remove-1")?.click();
          await settle();
          // Lines pasted over a row become that row and rows under it, not one
          // long criterion.
          await typed("Omega");
          part("task-subtask-add-input").dispatchEvent(
            new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }),
          );
          await settle();
          const over = new DataTransfer();
          over.setData("text/plain", "- Gamma\n- Delta");
          row(0).focus();
          row(0).setSelectionRange(0, row(0).value.length);
          row(0).dispatchEvent(
            new ClipboardEvent("paste", { clipboardData: over, bubbles: true, cancelable: true }),
          );
          await settle();
          check(
            `lines pasted over a row replace it with one row each, in place (criteria: ${JSON.stringify(part("task-criteria").value)})`,
            part("task-criteria").value === "Gamma\nDelta\nOmega",
          );
          await change(row(0), "Ship it");
          part("task-subtask-remove-2")?.click();
          await settle();
          part("task-subtask-remove-1")?.click();
          await settle();
        }
        {
          // Extract reads the description only: a checklist in the notes is the
          // notes preview's to fill, and two buttons moving it counted it twice.
          const notesBox = () =>
            editor().querySelector('[aria-label="Manvi task assist"] textarea');
          if (assistToggle()?.getAttribute("aria-expanded") === "false") {
            assistToggle().click();
            await settle();
          }
          await change(notesBox(), "- [ ] Noted step");
          check(
            "a checklist in the notes alone does not offer Extract",
            !part("task-extract-subtasks") && Boolean(part("task-notes-preview")),
          );
          await change(notesBox(), "");
        }
        await change(field("Description"), "Plan:\n- [ ] Alpha step\n- [ ] Beta step");
        check(
          "Extract appears once the description holds a checklist, and counts it",
          part("task-extract-subtasks")?.textContent.trim() === "Extract 2 from text",
        );
        part("task-extract-subtasks").click();
        await settle();
        check(
          "Extract subtasks moves the checklist out of the description into the criteria, keeping what was there",
          part("task-criteria").value === "Ship it\nAlpha step\nBeta step" &&
            !field("Description").value.includes("Alpha step") &&
            /Moved 2 into acceptance criteria/.test(editor().textContent) &&
            !part("task-extract-subtasks"),
        );
        // Cmd+S from inside the repository popover, which is portaled out of the sheet.
        await openRepoPicker();
        const savesBefore = writes.length;
        repoPopup().dispatchEvent(
          new KeyboardEvent("keydown", {
            key: "s",
            metaKey: true,
            ctrlKey: true,
            bubbles: true,
            cancelable: true,
          }),
        );
        await wait(() => writes.length > savesBefore);
        await settle(200);
        check(
          "Command-S saves from inside the repository popover, with the criteria as stored lines",
          JSON.stringify(writes.at(-1).acceptance_criteria) ===
            JSON.stringify(["Ship it", "Alpha step", "Beta step"]),
        );
        await closeRepoPicker();
        {
          // A row cleared and still focused has not lost focus, so its removal
          // has not run yet: Cmd+S used to save the text the reader deleted.
          const cmdS = (target) =>
            target.dispatchEvent(
              new KeyboardEvent("keydown", {
                key: "s",
                metaKey: true,
                ctrlKey: true,
                bubbles: true,
                cancelable: true,
              }),
            );
          await change(row(2), "");
          row(2).focus();
          let before = writes.length;
          cmdS(row(2));
          await wait(() => writes.length > before).catch(() => {});
          await settle(100);
          check(
            `Command-S with a cleared row still focused saves without that row (saved: ${JSON.stringify(writes.at(-1)?.acceptance_criteria)})`,
            writes.length > before &&
              JSON.stringify(writes.at(-1).acceptance_criteria) ===
                JSON.stringify(["Ship it", "Alpha step"]),
          );
          // A criterion typed and not yet added is saved with the rest, not dropped.
          await typed("Beta step");
          before = writes.length;
          cmdS(part("task-subtask-add-input"));
          await wait(() => writes.length > before).catch(() => {});
          await settle(100);
          check(
            `Save adds a criterion that was typed but not yet added (saved: ${JSON.stringify(writes.at(-1)?.acceptance_criteria)})`,
            JSON.stringify(writes.at(-1).acceptance_criteria) ===
              JSON.stringify(["Ship it", "Alpha step", "Beta step"]) &&
              part("task-subtask-add-input").value === "" &&
              !unsaved(),
          );
        }
        // A criterion typed and not yet added is not an edit (the sheet stays
        // clean), but it is work: Save keeps it, so Close must ask, not drop it.
        {
          await typed("Typed but not added");
          const asked = confirmations;
          confirmAnswer = false;
          await click("Close task details");
          confirmAnswer = true;
          check(
            "closing with a typed, unadded criterion asks first instead of dropping it",
            confirmations === asked + 1 && Boolean(editor()) && !unsaved(),
          );
          await typed("");
        }
        // Notes say what they will write before anything is written, from the
        // same function the save calls — and the checklist in them becomes
        // criteria rather than a second copy inside the description.
        {
          const notesBox = () =>
            editor().querySelector('[aria-label="Manvi task assist"] textarea');
          if (assistToggle()?.getAttribute("aria-expanded") === "false") {
            assistToggle().click();
            await settle();
          }
          const descriptionBefore = field("Description").value;
          await change(
            notesBox(),
            "Seen on Safari only.\n\nSubtasks:\n- [ ] Reproduce on Safari\n- [ ] Ship it",
          );
          const preview = () => part("task-notes-preview");
          // Folded notes are still written by Save, so the fold says so.
          assistToggle().click();
          await settle();
          check(
            "folding the assist with notes in it says Save will add them",
            assistToggle().getAttribute("aria-expanded") === "false" &&
              /Notes not applied yet/.test(part("task-assist-status")?.textContent ?? ""),
          );
          assistToggle().click();
          await settle();
          check(
            "notes draw a live preview of what saving them adds",
            onScreen(preview()) &&
              /Saving adds your notes/.test(preview()?.textContent ?? "") &&
              part("task-notes-preview-criteria")?.textContent.includes("+1") &&
              part("task-notes-preview-criteria")?.textContent.includes("Reproduce on Safari"),
          );
          part("task-notes-apply").click();
          await settle();
          check(
            "Fill the fields now moves the checklist into the criteria and the prose into the description, once",
            part("task-criteria").value === "Ship it\nAlpha step\nBeta step\nReproduce on Safari" &&
              field("Description").value === `${descriptionBefore}\n\nSeen on Safari only.` &&
              notesBox().value === "" &&
              !preview(),
          );
          // Undo is offered only while the fields still read what the fill left;
          // after another edit it would overwrite that edit.
          const titleNow = field("Title").value;
          await change(field("Title"), `${titleNow} (edited)`);
          check(
            "Undo disappears once the filled fields are edited again",
            !part("task-notes-undo"),
          );
          await change(field("Title"), titleNow);
          part("task-notes-undo")?.click();
          await settle();
          check(
            "Undo puts the notes back and the fields as they were",
            part("task-criteria").value === "Ship it\nAlpha step\nBeta step" &&
              field("Description").value === descriptionBefore &&
              notesBox().value.startsWith("Seen on Safari only.") &&
              Boolean(preview()),
          );
        }
        await click("Close task details");
        await wait(() => !editor());
      }

      guardStep = "claims: membership retry";
      failWorkspaceGet = true;
      workspaceTab("Developer tools").click();
      await wait(() => root.querySelector(".banner.error"));
      check(
        "a failed workspace membership read is reported with Try again",
        /membership offline/.test(root.querySelector(".banner.error").textContent) &&
          Boolean(button("Try again", root.querySelector(".banner.error"))),
      );
      failWorkspaceGet = false;
      const getsBeforeRetry = workspaceGets;
      button("Try again", root.querySelector(".banner.error")).click();
      await wait(() => !root.querySelector(".banner.error"));
      check(
        "Try again reads the workspace membership again, not just the board",
        workspaceGets > getsBeforeRetry,
      );
      button("All", scopes).click();
      await settle(400);
    } catch (error) {
      check(`the board claim checks ran to the end (${error.message} at ${guardStep})`, false);
    }

    // ---- Suggest next, the severity filter, key e, scope labels, the sheet's controls
    {
      let step = "start";
      const scopesNav = () => root.querySelector('nav[aria-label="Task scopes"]');
      const toAll = async () => {
        button("All", scopesNav()).click();
        await settle(300);
      };
      const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
      const toRepo = async (id) => {
        root.querySelector(`[data-repository-row="${id}"] button`).click();
        await settle(300);
      };
      try {
        step = "suggest next";
        const toggle = () => root.querySelector('[data-testid="task-suggest-toggle"]');
        const panel = () => root.querySelector('[data-testid="task-suggest"]');
        const listed = () =>
          [...(panel()?.querySelectorAll('[data-testid="task-suggest-item"]') ?? [])].map(
            (el) => el.dataset.taskId,
          );
        const idle = () => panel()?.getAttribute("aria-busy") === "false";
        const ids = (input) => suggestRanking(input).map((task) => task.id);
        await toAll();
        suggestCalls.length = 0;
        suggestMode = "ok";
        check(
          "Suggest next asks nothing until it is pressed",
          suggestCalls.length === 0 &&
            !panel() &&
            toggle().getAttribute("aria-pressed") === "false",
        );
        toggle().click();
        await wait(() => idle() && listed().length > 0);
        check(
          "pressing it asks once, for the whole board, and lists the ranking with each reason",
          suggestCalls.length === 1 &&
            suggestCalls[0].limit === 5 &&
            !("repository_id" in suggestCalls[0]) &&
            !("max_priority" in suggestCalls[0]) &&
            toggle().getAttribute("aria-pressed") === "true" &&
            same(listed(), ids({ limit: 5 })) &&
            panel().textContent.includes("fixture rank 1"),
        );
        const globalIds = listed();
        await toRepo("repo-1");
        await wait(() => suggestCalls.length === 2 && idle());
        check(
          "moving to a repository's board asks again, for that repository only",
          suggestCalls.at(-1).repository_id === "repo-1" &&
            same(listed(), ids({ repository_id: "repo-1", limit: 5 })) &&
            !same(listed(), globalIds),
        );
        await change(
          panel().querySelector('[aria-label="Suggest tasks at or above this priority"]'),
          "1",
          "change",
        );
        await wait(() => suggestCalls.length === 3 && idle());
        check(
          "the priority picker asks again with that ceiling, as a number",
          suggestCalls.at(-1).max_priority === 1 &&
            suggestCalls.at(-1).repository_id === "repo-1" &&
            same(listed(), ids({ repository_id: "repo-1", max_priority: 1, limit: 5 })),
        );
        // Run in waves asks for its tasks the way Suggest next does, so the ceiling chosen
        // here is the one a wave is launched with: its note names it, and says "any" once cleared.
        // (A wave itself needs an open checkout and worktree commands this fixture does not serve.)
        const waveNote = () =>
          root.querySelector('[data-testid="wave-priority"]')?.textContent ?? "";
        check(
          "Run in waves is bounded by the priority Suggest next was set to",
          waveNote().includes("priority") &&
            waveNote().includes("or higher") &&
            !waveNote().includes("any priority"),
        );
        await change(
          panel().querySelector('[aria-label="Suggest tasks at or above this priority"]'),
          "all",
          "change",
        );
        await wait(() => suggestCalls.length === 4 && idle());
        // Companion to the check above, not a discriminator: the note says "any" before the ceiling is wired too.
        check(
          "Run in waves asks for any priority again once Suggest next is cleared (companion)",
          waveNote().includes("any priority"),
        );
        check("Any priority asks with no ceiling at all", !("max_priority" in suggestCalls.at(-1)));
        // Two asks in flight: the board's own scope change makes the second. The answers
        // arrive newest first, and the older one must not replace what is on screen.
        suggestMode = "hold";
        heldSuggest.length = 0;
        button("All", scopesNav()).click();
        await wait(() => heldSuggest.length === 1);
        root.querySelector('[data-repository-row="repo-1"] button').click();
        await wait(() => heldSuggest.length === 2);
        heldSuggest[1]();
        await settle(100);
        heldSuggest[0]();
        await settle(150);
        check(
          "an older answer that arrives after a newer one is dropped",
          idle() &&
            same(listed(), ids({ repository_id: "repo-1", limit: 5 })) &&
            !same(listed(), globalIds),
        );
        suggestMode = "fail";
        button("Refresh", panel()).click();
        await wait(() => panel().querySelector('[data-testid="task-suggest-error"]'));
        check(
          "a failed ask shows its reason and clears the list instead of leaving the old one",
          panel()
            .querySelector('[data-testid="task-suggest-error"]')
            .textContent.includes("Fixture suggestions offline") && listed().length === 0,
        );
        suggestMode = "ok";
        // The failure dropped the old answer, so closing and reopening asks again
        // instead of putting the list from before the failure back on screen.
        const beforeReopen = suggestCalls.length;
        button("Close suggestions", panel()).click();
        await settle();
        toggle().click();
        await wait(() => idle() && listed().length > 0);
        check(
          "after a failure, reopening the panel asks again rather than showing the old list",
          suggestCalls.length === beforeReopen + 1,
        );
        button("Refresh", panel()).click();
        await wait(() => idle() && listed().length > 0);
        check(
          "Refresh asks again and the list comes back",
          !panel().querySelector('[data-testid="task-suggest-error"]') &&
            same(listed(), ids({ repository_id: "repo-1", limit: 5 })),
        );
        button("Close suggestions", panel()).click();
        await settle();
        check(
          "Close puts the panel away",
          !panel() && toggle().getAttribute("aria-pressed") === "false",
        );
        await toAll();
      } catch (error) {
        check(`the Suggest next checks ran to the end (${error.message} at ${step})`, false);
      } finally {
        suggestMode = "ok";
        for (const release of heldSuggest.splice(0)) release();
        if (root.querySelector('[data-testid="task-suggest"]')) {
          button("Close suggestions", root)?.click();
          await settle();
        }
      }

      let organizeSnapshot = null;
      try {
        step = "organise";
        const toggle = () => root.querySelector('[data-testid="task-organize-toggle"]');
        const panel = () => root.querySelector('[data-testid="task-organize"]');
        const row = () => panel()?.querySelector('[data-testid="task-organize-change"]');
        const idle = () => panel()?.getAttribute("aria-busy") === "false";
        const subject = () => tasks.find((task) => task.id === "task-3");
        organizeSnapshot = structuredClone(subject());
        const snapshot = organizeSnapshot;
        const labels = ["Urgent", "High", "Normal", "Low"];
        if (subject().priority === 0) subject().priority = 2;
        const fromLabel = labels[subject().priority] ?? "Normal";
        await toAll();
        organizeCalls.length = 0;
        organizeMode = "ok";
        check(
          "Organize asks nothing until it is pressed",
          organizeCalls.length === 0 &&
            !panel() &&
            toggle().getAttribute("aria-pressed") === "false",
        );
        toggle().click();
        await wait(() => idle() && row());
        check(
          "pressing it asks once and shows the change, its reason, and that nothing is written yet",
          organizeCalls.length === 1 &&
            !("repository_id" in organizeCalls[0]) &&
            row().dataset.taskId === "task-3" &&
            row().dataset.rule === "severity_critical" &&
            row().textContent.includes("critical severity") &&
            row().textContent.includes(fromLabel) &&
            row().textContent.includes("Urgent") &&
            panel().textContent.includes("Nothing on the board changes until you accept a row"),
        );
        const held = subject();
        held.revision = snapshot.revision + 5;
        const writesBeforeRefusal = writes.length;
        button("Accept", row()).click();
        await wait(() =>
          panel()
            .querySelector('[data-testid="task-organize-outcome"]')
            ?.textContent.includes("edited since the proposal"),
        );
        check(
          "a task edited since the proposal is shown and not written",
          writes.length === writesBeforeRefusal &&
            panel()
              .querySelector('[data-testid="task-organize-outcome"]')
              .textContent.includes("not changed"),
        );
        held.revision = snapshot.revision;
        button("Refresh", panel()).click();
        await wait(
          () => idle() && row() && !panel().querySelector('[data-testid="task-organize-outcome"]'),
        );
        const writesBeforeAccept = writes.length;
        button("Accept", row()).click();
        await wait(
          () =>
            writes.length > writesBeforeAccept &&
            panel()
              .querySelector('[data-testid="task-organize-outcome"]')
              ?.textContent.includes("Accepted"),
        );
        const put = writes.at(-1);
        check(
          "Accept writes only the proposed priority, at the proposal's revision",
          put.id === "task-3" &&
            put.expected_revision === snapshot.revision &&
            put.priority === 0 &&
            put.title === snapshot.title &&
            JSON.stringify(put.acceptance_criteria) ===
              JSON.stringify(snapshot.acceptance_criteria) &&
            panel()
              .querySelector('[data-testid="task-organize-outcome"]')
              .textContent.includes(fromLabel) &&
            panel()
              .querySelector('[data-testid="task-organize-outcome"]')
              .textContent.includes("Urgent"),
        );
        button("Close the priority proposal", panel()).click();
        await settle();
        check(
          "Close puts the priority proposal away",
          !panel() && toggle().getAttribute("aria-pressed") === "false",
        );
        const boardRefresh = () => root.querySelector('button[aria-label="Refresh"]');
        await wait(() => boardRefresh() && boardRefresh().disabled === false);
        tasks = tasks.map((task) => (task.id === "task-3" ? snapshot : task));
        await click("Refresh");
        await wait(() => boardRefresh() && boardRefresh().disabled === false && card("task-3"));
      } catch (error) {
        check(`the Organize checks ran to the end (${error.message} at ${step})`, false);
      } finally {
        organizeMode = "ok";
        const panel = root.querySelector('[data-testid="task-organize"]');
        if (panel) button("Close the priority proposal", panel)?.click();
        const current = tasks.find((task) => task.id === "task-3");
        if (
          organizeSnapshot &&
          current &&
          (current.priority !== organizeSnapshot.priority ||
            current.revision !== organizeSnapshot.revision ||
            current.title !== organizeSnapshot.title ||
            JSON.stringify(current.acceptance_criteria) !==
              JSON.stringify(organizeSnapshot.acceptance_criteria))
        ) {
          tasks = tasks.map((task) => (task.id === "task-3" ? organizeSnapshot : task));
        }
      }

      try {
        step = "severity filter";
        const original = tasks;
        const plain = [...root.querySelectorAll('[data-task-column="ready"] [data-task-card]')]
          .map((el) => el.dataset.cardId)
          .find((id) => !["task-1", "task-2", "task-3"].includes(id));
        tasks = tasks.map((task) =>
          task.id === "task-1"
            ? { ...task, severity: "High" }
            : task.id === "task-3"
              ? { ...task, severity: "high" }
              : task.id === "task-2"
                ? { ...task, severity: "low" }
                : task,
        );
        await click("Refresh");
        await wait(() => card("task-1") && card("task-2") && card("task-3") && card(plain));
        const pick = () => root.querySelector('[aria-label="Filter by severity"]');
        if (!pick()) await click("Filters");
        const names = () =>
          [card("task-1"), card("task-2"), card("task-3"), card(plain)].map(Boolean);
        check(
          "the severity filter offers each spelling once, case aside, after Any and No severity",
          same(
            [...pick().options].map((option) => option.textContent.trim().toLowerCase()),
            ["any severity", "no severity", "high", "low"],
          ),
        );
        await change(pick(), "high", "change");
        await settle(300);
        check(
          "choosing High keeps every High card, however it is spelled, and takes the rest off the board",
          same(names(), [true, false, true, false]),
        );
        await change(pick(), "low", "change");
        await settle(300);
        check("choosing Low keeps only the Low card", same(names(), [false, true, false, false]));
        await change(pick(), "", "change");
        await settle(300);
        check(
          "No severity keeps only the cards with none",
          same(names(), [false, false, false, true]),
        );
        await change(pick(), "all", "change");
        await settle(300);
        check("Any severity brings every card back", same(names(), [true, true, true, true]));
        tasks = original;
        await click("Filters");
        await click("Refresh");
        await wait(() => card("task-1"));
      } catch (error) {
        check(`the severity filter checks ran to the end (${error.message} at ${step})`, false);
      }

      try {
        step = "status and due range";
        const original = tasks;
        const plain = [...root.querySelectorAll('[data-task-column="ready"] [data-task-card]')]
          .map((el) => el.dataset.cardId)
          .find((id) => !["task-1", "task-2", "task-3"].includes(id));
        // Local noon, the zone the range's days are read in.
        const noon = (y, m, d) => Math.floor(new Date(y, m - 1, d, 12).getTime() / 1000);
        tasks = tasks.map((task) =>
          task.id === "task-1"
            ? { ...task, due_at: noon(2026, 11, 10) }
            : task.id === "task-2"
              ? { ...task, due_at: noon(2026, 12, 15) }
              : task,
        );
        await click("Refresh");
        await wait(() => card("task-1") && card("task-2") && card("task-3") && card(plain));
        if (!root.querySelector('[aria-label="Filter by status"]')) await click("Filters");
        const statusPick = () => root.querySelector('[aria-label="Filter by status"]');
        const fromInput = () => root.querySelector('[data-testid="task-filter-due-from"]'),
          toInput = () => root.querySelector('[data-testid="task-filter-due-to"]');
        const searchText = () => root.querySelector("input#task-search")?.value ?? "";
        const names = () =>
          [card("task-1"), card("task-2"), card("task-3"), card(plain)].map(Boolean);
        check(
          "the status select offers Any, Not done and every column",
          same(
            [...statusPick().options].map((option) => option.value),
            ["", "open", "backlog", "ready", "in_progress", "review", "done"],
          ) && statusPick().value === "",
        );
        // The first filter switches the board to the candidate set, which is read before it can draw.
        // Earlier checks have moved cards between columns: pick the column task-2 is in now.
        const column = tasks.find((task) => task.id === "task-2").status;
        const inColumn = ["task-1", "task-2", "task-3", plain].map(
          (id) => tasks.find((task) => task.id === id).status === column,
        );
        check(
          "the fixture leaves at least one of the four cards out of that column",
          inColumn[1] && inColumn.includes(false),
        );
        await change(statusPick(), column, "change");
        await wait(() => card("task-2"));
        await settle(300);
        check(
          "choosing a column keeps only the cards in it and writes it into the search",
          same(names(), inColumn) && searchText().includes(`status:${column}`),
        );
        await change(statusPick(), "", "change");
        await settle(300);
        check(
          "Any status brings every card back and takes the filter out of the search",
          same(names(), [true, true, true, true]) && !searchText().includes("status:"),
        );
        await change(fromInput(), "2026-11-01", "change");
        await settle(300);
        check(
          "a from day alone keeps every card due on or after it, and none without a due date",
          same(names(), [true, true, false, false]) && searchText().includes("due:2026-11-01.."),
        );
        await change(toInput(), "2026-11-30", "change");
        await settle(300);
        check(
          "a from and to day keep only the card due between them, both days written into the search",
          same(names(), [true, false, false, false]) &&
            searchText().includes("due:2026-11-01..2026-11-30"),
        );
        check(
          "each date input bounds the other, so a range cannot end before it starts",
          fromInput().max === "2026-11-30" && toInput().min === "2026-11-01",
        );
        await change(fromInput(), "", "change");
        await change(toInput(), "", "change");
        await settle(300);
        check(
          "clearing both days brings every card back and takes the range out of the search",
          same(names(), [true, true, true, true]) && !searchText().includes("due:"),
        );
        // A day typed before the other end is swapped, so the search never holds a range the parser refuses.
        await change(fromInput(), "2026-11-20", "change");
        await change(toInput(), "2026-11-05", "change");
        await settle(300);
        check(
          "an end typed before the other end swaps them, leaving one accepted range in the search",
          searchText().includes("due:2026-11-05..2026-11-20") &&
            !searchText().includes("due:2026-11-20") &&
            fromInput().value === "2026-11-05" &&
            toInput().value === "2026-11-20",
        );
        // A range inside a list with a named value is the search's to keep: the inputs do not claim half of it.
        const searchBox = root.querySelector('[aria-label="Search tasks"]');
        await change(searchBox, "due:overdue,2026-11-01..");
        await settle(300);
        check(
          "a due list that mixes a named value with a range disables both date inputs and leaves the search as typed",
          fromInput().disabled && toInput().disabled && searchText() === "due:overdue,2026-11-01..",
        );
        // The same list written as separate tokens widens to OR as well: the inputs do not show the range alone.
        await change(searchBox, "due:overdue due:2026-11-01..");
        await settle(300);
        check(
          "a due list written as separate tokens disables both date inputs and leaves the search as typed",
          fromInput().disabled &&
            toInput().disabled &&
            searchText() === "due:overdue due:2026-11-01..",
        );
        // A select that cannot say what the search holds is read-only, so choosing a value cannot replace an exclusion or a list.
        for (const text of ["-status:done", "status:ready,review", "status:ready status:review"]) {
          await change(searchBox, text);
          await settle(300);
          check(
            `a search holding ${text} disables the status select, which says several, and leaves the search as typed`,
            statusPick().disabled && statusPick().value === "several" && searchText() === text,
          );
        }
        await change(searchBox, "status:review");
        await settle(300);
        check(
          "a single status leaves the status select enabled and showing it",
          !statusPick().disabled && statusPick().value === "review",
        );
        await change(searchBox, "");
        await settle(300);
        tasks = original;
        await click("Filters");
        await click("Refresh");
        await wait(() => card("task-1"));
      } catch (error) {
        check(
          `the status and due range checks ran to the end (${error.message} at ${step})`,
          false,
        );
      }

      try {
        step = "key e";
        const enhanceSheet = () =>
          document.querySelector('[aria-labelledby="quick-enhance-title"]');
        card("task-3").focus();
        card("task-3").dispatchEvent(
          new KeyboardEvent("keydown", {
            key: "e",
            metaKey: true,
            bubbles: true,
            cancelable: true,
          }),
        );
        await settle(200);
        check("Command-E on a card does not open Quick Enhance", !enhanceSheet());
        card("task-3").dispatchEvent(
          new KeyboardEvent("keydown", { key: "e", bubbles: true, cancelable: true }),
        );
        await wait(enhanceSheet);
        check(
          "e on a focused card opens Quick Enhance on that task",
          [...enhanceSheet().querySelectorAll("input,textarea")].some((el) =>
            el.value.includes("Review the agent handoff"),
          ) || enhanceSheet().textContent.includes("Review the agent handoff"),
        );
        button("Close Quick Enhance", enhanceSheet()).click();
        await wait(() => !enhanceSheet());
      } catch (error) {
        check(`the key e checks ran to the end (${error.message} at ${step})`, false);
      }

      try {
        step = "scope labels";
        const navButtons = [...scopesNav().querySelectorAll("button.nav-scope")];
        const label = (btn) => btn.querySelector(":scope > span:not(.gp-liquid-selection)");
        check(
          "every scope button keeps its name in a label span, with no loose text beside it",
          navButtons.length >= 3 &&
            navButtons.every(
              (btn) =>
                label(btn)?.textContent.trim() &&
                [...btn.childNodes]
                  .filter((node) => node.nodeType === 3)
                  .every((node) => !node.textContent.trim()),
            ),
        );
        if (document.documentElement.classList.contains("macos")) {
          const picked = navButtons.find((btn) => btn.dataset.active === "true");
          check(
            "on macOS the selected scope has its liquid pill and its label is lifted above it",
            Boolean(picked?.querySelector(".gp-liquid-selection")) &&
              getComputedStyle(label(picked)).position === "relative",
          );
        }
      } catch (error) {
        check(`the scope label checks ran to the end (${error.message} at ${step})`, false);
      }

      // The navigator is a floating card beside the board (a hairline, the pane radius, no
      // band fill, no glass), moves by keyboard,
      // and gives the board its width back — collapsed or narrow — as an overlay opened from the toolbar.
      const appBox = document.getElementById("app");
      try {
        step = "navigator rail";
        const nav = scopesNav();
        const style = getComputedStyle(nav);
        check(
          "the docked navigator is a floating card: a hairline, the pane radius, no band fill, no glass",
          style.borderTopWidth === "1px" &&
            parseFloat(style.borderTopLeftRadius) >= 8 &&
            style.backgroundColor === "rgba(0, 0, 0, 0)" &&
            !nav.classList.contains("gp-glass"),
        );
        const toggle = () => root.querySelector('[data-testid="task-nav-toggle"]');
        const settled = async (predicate) => {
          try {
            await wait(predicate);
            return true;
          } catch {
            return false;
          }
        };
        const press = (el, key, init = {}) =>
          el.dispatchEvent(
            new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...init }),
          );
        const rows = () => [...scopesNav().querySelectorAll(".nav-scope")];
        rows()[0].focus();
        press(document.activeElement, "ArrowDown");
        check("ArrowDown moves focus to the next scope row", document.activeElement === rows()[1]);
        press(document.activeElement, "End");
        check("End jumps to the last scope row", document.activeElement === rows().at(-1));
        press(document.activeElement, "ArrowDown");
        check("ArrowDown stays on the last row", document.activeElement === rows().at(-1));
        press(document.activeElement, "Home");
        check("Home jumps to the first scope row", document.activeElement === rows()[0]);
        const firstSpace = scopesNav().querySelector("[data-workspace-row] > .nav-scope");
        firstSpace.focus();
        press(firstSpace, "ArrowUp", { altKey: true });
        await settle(100);
        check(
          "Alt+ArrowUp on the first workspace is the reorder shortcut, not row navigation: focus stays put",
          document.activeElement === firstSpace,
        );

        step = "repository sort";
        {
          const sortTrigger = () =>
            scopesNav()?.querySelector('[data-testid="task-repo-sort-trigger"]');
          const sortMenu = () => document.querySelector('[data-testid="task-repo-sort-menu"]');
          const sortOption = (key) =>
            document.querySelector(`[data-testid="task-repo-sort-${key}"]`);
          const rowIds = () =>
            [...(scopesNav()?.querySelectorAll("[data-repository-row]") ?? [])].map(
              (el) => el.dataset.repositoryRow,
            );
          const openSortMenu = async () => {
            if (!sortMenu()) sortTrigger()?.click();
            await wait(
              () =>
                Boolean(sortMenu()) && Boolean(sortMenu()?.querySelector('[role="menuitemradio"]')),
            );
            await settle(50);
          };
          const savedRepos = repos.splice(
            0,
            repos.length,
            {
              id: "repo-sort-zeta",
              name: "Zeta",
              revision: 1,
              updated_at: 20,
              identity_key: "local:/fixture/SortZeta/.git",
              remote_url: null,
            },
            {
              id: "repo-sort-two",
              name: "Manvi",
              revision: 1,
              updated_at: 10,
              identity_key: "local:/fixture/SortOpenTwo/.git",
              remote_url: null,
            },
            {
              id: "repo-sort-alpha",
              name: "Alpha",
              revision: 1,
              updated_at: 99,
              identity_key: "local:/fixture/SortAlpha/.git",
              remote_url: null,
            },
            {
              id: "repo-sort-one",
              name: "GitPulse",
              revision: 1,
              updated_at: 10,
              identity_key: "local:/fixture/SortOpenOne/.git",
              remote_url: null,
            },
          );
          try {
            await repoStore.openRepo("/fixture/SortOpenTwo", { activate: false });
            await repoStore.openRepo("/fixture/SortOpenOne", { activate: false });
            await wait(() => !root.querySelector('[aria-label="Refresh"]')?.disabled);
            await click("Refresh");
            await wait(() => rowIds().includes("repo-sort-alpha"));

            check(
              "repositories default to Name, A to Z in the scope navigator",
              JSON.stringify(rowIds()) ===
                JSON.stringify([
                  "repo-sort-alpha",
                  "repo-sort-one",
                  "repo-sort-two",
                  "repo-sort-zeta",
                ]),
            );

            await openSortMenu();
            check(
              "the sort menu portals to body outside the navigator and marks the active sort",
              Boolean(sortMenu()) &&
                !scopesNav().contains(sortMenu()) &&
                sortOption("name-asc")?.getAttribute("aria-checked") === "true",
            );
            await wait(() => document.activeElement === sortOption("name-asc"));
            press(document.activeElement, "ArrowDown");
            check(
              "ArrowDown moves focus through repository sort options",
              document.activeElement === sortOption("name-desc"),
            );
            press(document.activeElement, "Escape");
            await untilGone(sortMenu);
            check(
              "Escape closes the sort menu and returns focus to its trigger",
              !sortMenu() && (await settled(() => document.activeElement === sortTrigger())),
            );

            await openSortMenu();
            sortOption("name-desc").click();
            await untilGone(sortMenu);
            check(
              "Name, Z to A reorders repositories descending and persists",
              JSON.stringify(rowIds()) ===
                JSON.stringify([
                  "repo-sort-zeta",
                  "repo-sort-two",
                  "repo-sort-one",
                  "repo-sort-alpha",
                ]) && get(interfaceStore).taskRepositorySort === "name-desc",
            );

            await openSortMenu();
            sortOption("open").click();
            await untilGone(sortMenu);
            check(
              "Open first puts open tabs before closed repositories in Name, A to Z order",
              JSON.stringify(rowIds()) ===
                JSON.stringify([
                  "repo-sort-two",
                  "repo-sort-one",
                  "repo-sort-alpha",
                  "repo-sort-zeta",
                ]) && get(interfaceStore).taskRepositorySort === "open",
            );

            await openSortMenu();
            sortOption("recent").click();
            await untilGone(sortMenu);
            check(
              "Recently added orders by newest updated_at first and ties A to Z",
              JSON.stringify(rowIds()) ===
                JSON.stringify([
                  "repo-sort-alpha",
                  "repo-sort-zeta",
                  "repo-sort-one",
                  "repo-sort-two",
                ]) && get(interfaceStore).taskRepositorySort === "recent",
            );

            toggle().click();
            await wait(() => !scopesNav());
            toggle().click();
            await wait(() => scopesNav());
            await openSortMenu();
            await wait(() => document.activeElement === sortOption("recent"));
            press(document.activeElement, "Escape");
            await untilGone(sortMenu);
            check(
              "Escape in the overlay sort menu closes only the menu and keeps the rail open",
              !sortMenu() && Boolean(scopesNav()),
            );

            await openSortMenu();
            sortOption("name-asc").click();
            await untilGone(sortMenu);
            check(
              "choosing a sort inside the overlay updates order without dismissing the rail",
              Boolean(scopesNav()) &&
                JSON.stringify(rowIds()) ===
                  JSON.stringify([
                    "repo-sort-alpha",
                    "repo-sort-one",
                    "repo-sort-two",
                    "repo-sort-zeta",
                  ]) &&
                get(interfaceStore).taskRepositorySort === "name-asc",
            );
            button("Dock the task scopes beside the board", scopesNav()).click();
            await wait(() => scopesNav() && !scopesNav().classList.contains("is-overlay"));
          } finally {
            if (sortMenu()) {
              document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
              await untilGone(sortMenu);
            }
            repos.splice(0, repos.length, ...savedRepos);
            await repoStore.removeRepo("/fixture/SortOpenTwo");
            await repoStore.removeRepo("/fixture/SortOpenOne");
            interfaceStore.setTaskRepositorySort("name-asc");
            interfaceStore.setTaskNavigatorCollapsed(false);
            await wait(() => !root.querySelector('[aria-label="Refresh"]')?.disabled);
            await click("Refresh");
            await wait(
              () =>
                Boolean(scopesNav()) &&
                !rowIds().includes("repo-sort-alpha") &&
                rowIds().includes("repo-0"),
            );
          }
        }

        step = "navigator collapse";
        check(
          "the toolbar offers to hide the navigator while it is docked",
          toggle()?.getAttribute("aria-label") === "Hide task scopes" &&
            toggle().getAttribute("aria-expanded") === "true",
        );
        toggle().click();
        await wait(() => !scopesNav());
        check(
          "hiding it removes the rail and remembers the choice",
          !scopesNav() &&
            get(interfaceStore).taskNavigatorCollapsed === true &&
            toggle().getAttribute("aria-label") === "Show task scopes",
        );
        toggle().click();
        await wait(() => scopesNav());
        check(
          "Show opens the navigator as a floating overlay over the board",
          scopesNav().classList.contains("gp-glass") &&
            scopesNav().classList.contains("is-overlay") &&
            toggle().getAttribute("aria-expanded") === "true",
        );
        press(document.activeElement ?? document.body, "Escape");
        await wait(() => !scopesNav());
        check(
          "Escape closes the overlay and returns focus to the toggle",
          !scopesNav() && (await settled(() => document.activeElement === toggle())),
        );
        toggle().click();
        await wait(() => scopesNav());
        document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
        await wait(() => !scopesNav());
        check("a pointer press outside the overlay closes it", !scopesNav());
        toggle().click();
        await wait(() => scopesNav());
        button("Dock the task scopes beside the board", scopesNav()).click();
        await wait(() => scopesNav() && !scopesNav().classList.contains("is-overlay"));
        check(
          "Dock puts the navigator back beside the board and forgets the collapse",
          !scopesNav().classList.contains("gp-glass") &&
            get(interfaceStore).taskNavigatorCollapsed === false,
        );

        step = "narrow board";
        appBox.style.width = "700px";
        await wait(() => !scopesNav());
        const board = root.querySelector('[data-testid="task-board"]');
        check(
          "a board too narrow for a rail and three columns hides the rail",
          !scopesNav() &&
            toggle()?.getAttribute("aria-label") === "Show task scopes" &&
            board.getBoundingClientRect().width <= 700,
        );
        toggle().click();
        await wait(() => scopesNav());
        const overlayRows = [...scopesNav().querySelectorAll(".nav-scope")];
        check(
          "the overlay starts under the toolbar, so the toggle stays reachable",
          scopesNav().getBoundingClientRect().top >=
            root.querySelector(".board-main header").getBoundingClientRect().bottom - 1 &&
            !button("Dock the task scopes beside the board", scopesNav()),
        );
        overlayRows.find((row) => row.textContent.trim().startsWith("Fresh space")).click();
        await wait(() => !scopesNav());
        check(
          "choosing a scope in the overlay closes it and returns focus to the toggle",
          !scopesNav() && (await settled(() => document.activeElement === toggle())),
        );
        toggle().click();
        await wait(() => scopesNav());
        button("All", scopesNav()).click();
        await wait(() => !scopesNav());
        appBox.style.width = "";
        await wait(() => scopesNav());
        check(
          "widening the window docks the rail again",
          Boolean(scopesNav()) && !scopesNav().classList.contains("is-overlay"),
        );
      } catch (error) {
        check(`the navigator rail checks ran to the end (${error.message} at ${step})`, false);
      } finally {
        appBox.style.width = "";
        interfaceStore.setTaskNavigatorCollapsed(false);
        await settle(200);
      }

      try {
        step = "sheet controls";
        const originalTasks = tasks;
        tasks = tasks.map((task) =>
          task.id === "task-3" ? { ...task, kind: "custom-category" } : task,
        );
        card("task-3").dispatchEvent(new MouseEvent("click", { bubbles: true }));
        await wait(editor);
        const severity = () => field("Severity");
        check(
          "Severity offers None and the four levels, and a task without one shows None",
          same(
            [...severity().options].map((option) => option.textContent.trim()),
            ["None", "Low", "Medium", "High", "Critical"],
          ) && severity().selectedOptions[0].textContent.trim() === "None",
        );
        // Owner is a labelled field under Details now, not a section of its own.
        const owner = field("Owner");
        check(
          "the text controls carry the store's length limits",
          field("Title").maxLength === 300 &&
            field("Description").maxLength === 65536 &&
            editor().querySelector('[data-testid="task-criteria"]').maxLength === 65536 &&
            editor().querySelector('[data-testid="task-subtask-add-input"]').maxLength === 4096 &&
            owner.maxLength === 300 &&
            field("Custom type")?.maxLength === 64,
        );
        const notifications = editor().querySelector(".notifications-row");
        check(
          "a saved task offers its mute control under the profile-wide Notifications heading",
          notifications?.querySelector(".notifications-label")?.textContent.trim() ===
            "Notifications (profile-wide; mute this task)" &&
            notifications.querySelectorAll("button").length > 0,
        );
        await change(severity(), "critical", "change");
        const savesBefore = writes.length;
        await click("Save task");
        await wait(() => writes.length > savesBefore);
        check("a chosen severity is what Save writes", writes.at(-1).severity === "critical");
        severity().selectedIndex = 0;
        severity().dispatchEvent(new Event("change", { bubbles: true }));
        await settle();
        const savesAfter = writes.length;
        await click("Save task");
        await wait(() => writes.length > savesAfter);
        check("choosing None writes no severity at all", writes.at(-1).severity === null);
        await click("Close task details");
        await wait(() => !editor());
        tasks = originalTasks.map((task) =>
          task.id === "task-3"
            ? {
                ...task,
                revision: tasks.find((item) => item.id === "task-3").revision,
                severity: null,
              }
            : task,
        );
        await click("New task");
        await wait(editor);
        check(
          "a task not yet saved has no mute control to offer",
          !editor().querySelector(".notifications-row") && Boolean(field("Severity")),
        );
        await click("Close task details");
        await wait(() => !editor());
      } catch (error) {
        check(`the sheet control checks ran to the end (${error.message} at ${step})`, false);
        if (editor()) {
          await click("Close task details").catch(() => {});
        }
      }
    }

    // ---- A repository's board reaches the global board -------------------
    try {
      guardStep = "global nav";
      await click("GitPulse fixture");
      await wait(() => root.querySelector('[data-testid="task-board-all"]'));
      interfaceStore.setGlobalSurface("repository");
      root.querySelector('[data-testid="task-board-all"]').click();
      await settle();
      check(
        "a repository's board opens the Tasks board for everything",
        get(interfaceStore).globalSurface === "tasks",
      );
      await click("Global fixture");
      await wait(() => !root.querySelector('[data-testid="task-board-all"]'));
      check(
        "the global board does not offer a link to itself",
        !root.querySelector('[data-testid="task-board-all"]'),
      );
    } catch (error) {
      check(
        `the global navigation checks ran to the end (${error.message} at ${guardStep})`,
        false,
      );
    }

    // ---- Refinement: Manvi proposes, and proposals.apply writes what was accepted
    // Refinement only proposes; what a person accepts is written by the host's
    // `proposals.apply`, whose related-task protection pages 25 at a time. The
    // fixture answers as the host does, so these checks read the protocol.
    let proposalStep = "start";
    try {
      await click("GitPulse fixture");
      await wait(() => card("task-1"));
      const rq = (id) => editor()?.querySelector(`[data-testid="${id}"]`);
      const applyCalls = () => proposalCalls.filter((call) => call.method === "proposals.apply");
      const taskNow = (id) => tasks.find((item) => item.id === id);
      const ask = async () => {
        rq("task-refine-ask").click();
        await wait(() => rq("task-refine-result"));
      };
      const closeSheet = async () => {
        if (editor()) {
          await click("Close task details");
          await wait(() => !editor());
        }
      };
      const rowsOf = () =>
        [...rq("task-refine-result").querySelectorAll("ins")].map((el) => el.textContent.trim());

      // -- Apply replaces the sheet's draft, so it waits for the edits to be saved.
      proposalStep = "dirty apply";
      refineCriteria = [
        "Exports CSV with a header row",
        "  Exports CSV with a header row  ",
        "   ",
      ];
      card("task-1").click();
      await wait(editor);
      await ask();
      check(
        "whitespace variants and blank criteria are one criterion in the proposal's diff",
        rowsOf().length === 1 && rowsOf()[0] === "+ Exports CSV with a header row",
      );
      await change(field("Title"), "Typed but not saved");
      check(
        "Apply selected is disabled while the sheet has unsaved edits",
        rq("task-refine-apply").disabled && Boolean(rq("task-refine-ask").disabled),
      );
      const applyBefore = applyCalls().length;
      rq("task-refine-apply").click();
      await settle(100);
      check(
        "a click on a disabled Apply writes nothing and the typed title is still there",
        applyCalls().length === applyBefore && field("Title").value === "Typed but not saved",
      );
      await click("Refresh saved");
      await wait(() => !rq("task-refine-apply").disabled);
      check(
        "once the edits are discarded Apply is available again",
        !rq("task-refine-apply").disabled,
      );

      // -- More than 25 related tasks: the review accumulates, so 'anyway' succeeds.
      proposalStep = "apply anyway";
      relatedCount = 60;
      rq("task-refine-part-split_into").click();
      await settle();
      await wait(() => !rq("task-refine-apply").disabled);
      const callsBefore = applyCalls().length;
      proposalStep = `apply anyway (apply disabled=${rq("task-refine-apply").disabled}, hint=${Boolean(editor().querySelector(".refine .hint"))}, stale=${Boolean(rq("task-refine-stale"))}, applying=${rq("task-refine-apply").textContent.trim()}, split ticked=${rq("task-refine-part-split_into").checked}, criteria ticked=${rq("task-refine-part-acceptance_criteria")?.checked})`;
      rq("task-refine-apply").click();
      await wait(() => rq("task-refine-apply-anyway"));
      for (let round = 0; round < 6 && rq("task-refine-apply-anyway"); round++) {
        rq("task-refine-apply-anyway").click();
        await settle(100);
      }
      await wait(() => rq("task-refine-message"));
      const sentSizes = applyCalls()
        .slice(callsBefore)
        .map((call) => call.reviewed_related.length);
      check(
        "Apply anyway with 60 related tasks accumulates the reviewed set and succeeds",
        JSON.stringify(sentSizes) === "[0,25,50,60]" &&
          /^Applied/.test(rq("task-refine-message").textContent) &&
          !rq("task-refine-error"),
      );
      check(
        "the applied criterion was added once, trimmed",
        JSON.stringify(
          taskNow("task-1").acceptance_criteria.filter((text) => text.includes("CSV")),
        ) === '["Exports CSV with a header row"]',
      );
      relatedCount = 0;

      // -- An apply that succeeded is reported as applied even when the re-read fails.
      proposalStep = "reread";
      refineCriteria = ["Rejects files over the size cap"];
      refineSplits = [];
      await ask();
      failGetTaskId = "task-1";
      rq("task-refine-apply").click();
      await wait(() => rq("task-refine-message"));
      failGetTaskId = "";
      check(
        "an apply whose re-read fails is reported as applied, not as an error",
        /^Applied/.test(rq("task-refine-message").textContent) &&
          /Couldn't re-read the task/.test(rq("task-refine-message").textContent) &&
          !rq("task-refine-error"),
      );
      check(
        "that apply wrote exactly once",
        applyCalls().length === callsBefore + sentSizes.length + 1,
      );
      await closeSheet();

      // -- A refusal names the side that moved.
      proposalStep = "conflicts";
      refineCriteria = ["Documents the export format"];
      card("task-1").click();
      await wait(editor);
      await ask();
      const proposalId = [...refinements.keys()].at(-1);
      refinements.set(proposalId, {
        ...refinements.get(proposalId),
        revision: 3,
        state: "dismissed",
      });
      rq("task-refine-apply").click();
      await wait(() => rq("task-refine-error"));
      check(
        "a proposal dismissed elsewhere says so, not that the task changed",
        /dismissed elsewhere/.test(rq("task-refine-error").textContent) &&
          !/The task changed/.test(rq("task-refine-error").textContent),
      );
      await ask();
      const moved = taskNow("task-1");
      tasks = tasks.map((item) =>
        item.id === "task-1" ? { ...item, revision: item.revision + 1 } : item,
      );
      rq("task-refine-apply").click();
      await wait(() => rq("task-refine-error"));
      check(
        "a task edited elsewhere says the task changed",
        /The task changed/.test(rq("task-refine-error").textContent) &&
          taskNow("task-1").revision === moved.revision + 1,
      );
      await closeSheet();

      // -- A locked part is never pre-ticked, and cannot be applied.
      proposalStep = "locked";
      tasks = tasks.map((item) =>
        item.id === "task-3" ? { ...item, locked_fields: ["acceptance_criteria"] } : item,
      );
      refineCriteria = ["A criterion on a locked list"];
      card("task-3").click();
      await wait(editor);
      await ask();
      check(
        "a locked acceptance_criteria part is disabled and not pre-ticked",
        rq("task-refine-part-acceptance_criteria").disabled &&
          !rq("task-refine-part-acceptance_criteria").checked,
      );
      check(
        "with every part locked or unchosen there is nothing to apply",
        rq("task-refine-apply").disabled,
      );
      tasks = tasks.map((item) => (item.id === "task-3" ? { ...item, locked_fields: [] } : item));
      await closeSheet();

      // -- A pending suggestion past its expiry no longer blocks Ask.
      proposalStep = "expired pending";
      const nowSeconds = Math.floor(Date.now() / 1000);
      const pendingFor = (id, expiresAt) => ({
        id,
        revision: 1,
        updated_at: 1,
        task_id: "task-3",
        source_revision: taskNow("task-3").revision,
        source: structuredClone(taskNow("task-3")),
        fields: ["title", "description"],
        state: "pending",
        provider: "local",
        model: "quick-fixture",
        automatic: false,
        created_at: nowSeconds - 120,
        expires_at: expiresAt,
      });
      const askState = async (id) => {
        proposals.set(id.id, id);
        card("task-3").click();
        await wait(editor);
        await settle(300);
        const disabled = Boolean(enhanceButton()?.disabled);
        proposals.delete(id.id);
        await closeSheet();
        return disabled;
      };
      check(
        "Ask is available on a task with no suggestion in flight",
        (await askState({ ...pendingFor("none-1", 0), state: "dismissed" })) === false,
      );
      check(
        "a pending suggestion that has not expired still blocks Ask",
        (await askState(pendingFor("live-1", nowSeconds + 600))) === true,
      );
      check(
        "an expired pending suggestion does not block Ask",
        (await askState(pendingFor("expired-1", nowSeconds - 60))) === false,
      );
    } catch (error) {
      check(
        `the proposals checks ran to the end (${error.message} at ${proposalStep}; refine error: ${editor()?.querySelector('[data-testid="task-refine-error"]')?.textContent ?? "none"}; refine message: ${editor()?.querySelector('[data-testid="task-refine-message"]')?.textContent ?? "none"}; apply calls: ${JSON.stringify(proposalCalls.filter((call) => call.method === "proposals.apply").map((call) => call.reviewed_related.length))})`,
        false,
      );
      if (editor()) {
        await click("Close task details").catch(() => {});
      }
    }
    relatedCount = 0;
    failGetTaskId = "";

    check(
      `no runtime errors or unconfigured fixture requests occurred${crashes.length || unknown.length ? ` (${[...crashes, ...unknown].join("; ")})` : ""}`,
      crashes.length === 0 && unknown.length === 0,
    );
  } catch (error) {
    results.push({ name: error.message, stack: error.stack, pass: false });
  }
  document.getElementById("verdict").textContent = JSON.stringify({ results }, null, 2);
  document.documentElement.setAttribute(
    "data-gp-result",
    encodeURIComponent(JSON.stringify({ results })),
  );
  if (params.has("report"))
    await fetch(params.get("report"), { method: "POST", body: document.documentElement.outerHTML });
}
