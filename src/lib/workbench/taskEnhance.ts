import {
  changeEnhancement,
  completeEnhancement,
  getTask,
  LIVE_ENHANCEMENT_STATES,
  newID,
  WorkbenchError,
  type Enhancement,
  type EnhancementConfiguration,
  type EnhancementField,
  type EnhancementMutation,
  type EnhancementState,
  type EnhancementSummary,
  type ModelSelection,
  type Page,
  type Task,
} from "./client";
import { canQuickEnhance, enhanceableFields } from "./taskOrganize";
import { bounded } from "./taskActions";
import { selectionWire } from "./taskModel";
import {
  APPLE_ENGINE,
  APPLE_MODEL,
  appleErrorCode,
  draftWithApple,
  explainAppleError,
} from "../ai/appleIntelligence";

/**
 * The engines a task sheet can draft with, and the one name each is called by.
 *
 * This module already owns both paths — `startQuickEnhance` reaches Manvi and
 * `runAppleEnhancement` runs on-device — so it owns what they are called too.
 * The sheet writes about the engine in placeholders and in the message that
 * refuses a shortcut mid-generation; the assist section draws the picker. A
 * name spelled in either of those would be a second source of truth that drifts
 * the moment an engine is added or renamed.
 */
export type AssistEngine = "manvi" | "apple";

const ASSIST_ENGINE_NAMES: Readonly<Record<AssistEngine, string>> = Object.freeze(
  Object.assign(Object.create(null) as Record<AssistEngine, string>, {
    manvi: "Manvi",
    apple: "Apple Intelligence",
  }),
);

/** Every engine, in the order the picker offers them. */
export const ASSIST_ENGINE_LIST: readonly AssistEngine[] = Object.freeze([
  "manvi",
  "apple",
] as const);

/** The engine used until the reader picks otherwise, or Apple is not reachable. */
export const DEFAULT_ASSIST_ENGINE: AssistEngine = "manvi";

export const assistEngineName = (engine: AssistEngine): string => ASSIST_ENGINE_NAMES[engine];

/**
 * What the model is being asked to do, as the request names it.
 *
 * Accepted by `validate` in `src-tauri/src/ai/apple.rs` and cased by
 * `instructions(for:)` in the Swift bridge; a value that is not one of these
 * is refused before any model runs.
 */
export type DraftingKind = "draft" | "improve" | "extract";

/**
 * The one decision, made once.
 *
 * The sheet used to derive this twice from the same three fields — an inline
 * expression at the request site chose the kind, and a separate expression
 * chose the button's verb — and the two disagreed. With notes present the
 * button read "Draft" while the request carried `extract`, and on an empty
 * task it read "Improve" while the request carried `draft`. Nothing caught it
 * because neither expression was reachable from a test: both lived inside the
 * component.
 *
 * The verb is now a function of the kind rather than a second reading of the
 * state, so the button cannot name an operation other than the one that runs.
 */
export function draftingKind(source: {
  notes?: string;
  title?: string;
  description?: string;
}): DraftingKind {
  if (source.notes?.trim()) return "extract";
  if (source.title?.trim() || source.description?.trim()) return "improve";
  return "draft";
}

/**
 * The button's verb for a kind.
 *
 * `extract` reads as "Draft" on purpose: from the reader's side, turning notes
 * into a task *is* drafting one, and `extract` is the model-side name for the
 * same operation. That is a rendering of one value, not a second opinion about
 * which operation to run. A quick enhancement says "Enhance" instead, except
 * when there are notes to consume — that is the one case where the button is
 * about the notes rather than about the saved task.
 */
export function draftingVerb(kind: DraftingKind, quick: boolean): string {
  if (kind === "extract") return "Draft";
  if (quick) return "Enhance";
  return kind === "improve" ? "Improve" : "Draft";
}

/**
 * Whether a proposal still has a worker on it, as of `now` (Unix seconds).
 *
 * The store counts a `pending` proposal as live only until its `expires_at`
 * (`state='pending' AND expires_at>now`, dc-store `enhancements.rs`): a generate
 * that was lost leaves one behind, and it stops blocking the next ask on its
 * own. `running` and `cancel_requested` stay live past their expiry, because
 * only the recovery that resolves the uncertain attempt ends them.
 */
export const liveEnhancement = (
  proposal: Pick<Enhancement, "state" | "expires_at"> | null,
  now: number = Date.now() / 1000,
): boolean =>
  proposal !== null &&
  (LIVE_ENHANCEMENT_STATES as readonly string[]).includes(proposal.state) &&
  !(proposal.state === "pending" && now >= proposal.expires_at);

/**
 * Whether a re-read of a proposal says anything the last read did not.
 *
 * A live suggestion is polled every second, and each poll used to re-read the
 * history as well (two more requests) whether or not anything had moved —
 * about three requests a second for the length of a run. Every write to a
 * proposal advances its revision and `updated_at`; the state is compared too,
 * so a store that ever changed state without a write still counts as moved.
 */
export function enhancementMoved(
  previous: Pick<EnhancementSummary, "id" | "revision" | "updated_at" | "state"> | null,
  next: Pick<EnhancementSummary, "id" | "revision" | "updated_at" | "state">,
): boolean {
  return (
    previous === null ||
    previous.id !== next.id ||
    previous.revision !== next.revision ||
    previous.updated_at !== next.updated_at ||
    previous.state !== next.state
  );
}

export interface LoadedHistory {
  entries: EnhancementSummary[];
  cursor: string | null;
  /** Whether the reader loaded past the first page. */
  extended: boolean;
}

/**
 * The history after re-reading its first page.
 *
 * A refresh runs every second while a suggestion is live, so replacing the
 * list with the first page threw away every page the reader had loaded — the
 * picker shrank back to thirty and an older selection vanished from it. The
 * first page is replaced (states change), and older entries already loaded
 * are kept behind it with the cursor that continues past them. The cursor is
 * keyset-based (`created_at`, `id`), so a newer attempt arriving at the head
 * does not move where the older pages begin.
 */
export function refreshedHistory(
  previous: LoadedHistory,
  head: Pick<Page<EnhancementSummary>, "items" | "next_cursor">,
): LoadedHistory {
  if (!previous.extended)
    return { entries: [...head.items], cursor: head.next_cursor, extended: false };
  const fresh = new Set(head.items.map((entry) => entry.id));
  return {
    entries: [...head.items, ...previous.entries.filter((entry) => !fresh.has(entry.id))],
    cursor: previous.cursor,
    extended: true,
  };
}

/** The history with one more page appended, keeping the first copy of any entry seen twice. */
export function appendedHistory(
  previous: LoadedHistory,
  next: Pick<Page<EnhancementSummary>, "items" | "next_cursor">,
): LoadedHistory {
  const seen = new Set(previous.entries.map((entry) => entry.id));
  return {
    entries: [...previous.entries, ...next.items.filter((entry) => !seen.has(entry.id))],
    cursor: next.next_cursor,
    extended: true,
  };
}

/**
 * How each proposal state reads.
 *
 * One map, read by the history picker's option text and by the heading of the
 * review that option selects. They used to be the same literal table written
 * once inside the component, which was fine while there was one reader; a
 * picker whose row says "Ready for review" above a heading that says something
 * else is the drift this prevents.
 */
export const ENHANCEMENT_STATE_LABELS: Readonly<Record<EnhancementState, string>> = Object.freeze(
  Object.assign(Object.create(null) as Record<EnhancementState, string>, {
    pending: "Waiting to start",
    running: "Generating",
    cancel_requested: "Cancellation requested",
    ready: "Ready for review",
    failed: "Generation failed",
    cancelled: "Canceled",
    interrupted: "Outcome uncertain",
    dismissed: "Dismissed",
    accepted: "Accepted",
    undone: "Undone",
  }),
);

/**
 * One line naming a past suggestion, built from the list payload alone.
 *
 * `enhancements.list` returns summaries — the proposed *text* only arrives with
 * `enhancements.get` — so a picker that needed the wording to label its rows
 * would have to fetch every entry to draw itself. Everything here is on the
 * summary.
 *
 * The old rows read `state · model` plus `Task revision N`, which could not
 * tell two attempts apart at all: same model, same revision, same string. The
 * two additions that fix that are the time and the ordinal, and they fix
 * different halves of it — the time separates attempts made minutes apart, the
 * ordinal separates attempts made in the same second.
 *
 * `ordinal` is a reading aid, not an identity: it is derived from the store's
 * total at the moment the page was read, so a proposal landing between pages
 * shifts every one of them. Identity is the id, which is what the option
 * carries as its value. Do not promote this to a stored field.
 */
export function enhancementOptionLabel(
  entry: Pick<
    EnhancementSummary,
    "state" | "model" | "source_revision" | "automatic" | "edited_fields" | "outcome_uncertain"
  >,
  context: { ordinal: number; when: string },
): string {
  const parts = [
    `#${context.ordinal}`,
    ENHANCEMENT_STATE_LABELS[entry.state] ?? entry.state,
    entry.model || "unnamed model",
  ];
  // Put identity first and the qualifiers last: `gp-select` truncates, and
  // what must survive the ellipsis is what tells two rows apart.
  if (context.when) parts.push(context.when);
  parts.push(`rev ${entry.source_revision}`);
  if (entry.automatic) parts.push("Automatic");
  if (entry.edited_fields.length) parts.push("Edited");
  if (entry.outcome_uncertain) parts.push("Uncertain");
  return parts.join(" · ");
}

/**
 * Why a selected proposal cannot be applied to the task in front of the reader,
 * or "" when it can.
 *
 * Picking an older entry and finding no Apply button was the history drawer's
 * quietest dead end. The refusal is not the picker's opinion — `enhancements.
 * accept` carries `expected_task_revision` and the store checks it — so the
 * honest thing is to name the reason rather than to render nothing.
 */
export function enhancementApplyBlock(
  proposal: Pick<Enhancement, "state" | "source_revision"> | null,
  task: Pick<Task, "revision" | "locked_fields"> | null,
): string {
  if (!proposal || !task) return "";
  if (proposal.state !== "ready") {
    return `This suggestion is ${(ENHANCEMENT_STATE_LABELS[proposal.state] ?? proposal.state).toLowerCase()}, so there is nothing left to apply.`;
  }
  if (proposal.source_revision !== task.revision) {
    return `Written against revision ${proposal.source_revision}; this task is at revision ${task.revision}. Ask for a fresh suggestion.`;
  }
  if (enhanceableFields(task).length === 0)
    return "Title and description are locked against enhancement.";
  return "";
}

type PendingEnhancement = {
  method: EnhancementMutation;
  input: Record<string, unknown>;
  taskID: string;
  result: Enhancement | null;
};

/** One receipt per action, including retries after a committed but lost reply. */
export class EnhancementAction {
  pending: PendingEnhancement | null = null;
  private running = false;
  constructor(
    private io = { change: changeEnhancement, read: getTask },
    private selection: () => ModelSelection | null = () => null,
  ) {}

  async run(
    method: EnhancementMutation,
    input: Record<string, unknown>,
    taskID: string,
  ): Promise<{ proposal: Enhancement; task: Task | null }> {
    if (this.running)
      throw new WorkbenchError("busy", "An enhancement action is already in progress.");
    if (
      this.pending &&
      (method !== this.pending.method ||
        input.request_id !== this.pending.input.request_id ||
        taskID !== this.pending.taskID)
    ) {
      throw new WorkbenchError("busy", "Try the pending enhancement action again first.");
    }
    this.pending ??= { method, input: structuredClone(input), taskID, result: null };
    this.running = true;
    try {
      // Creation can advance once to generation. Neither retries nor reads can
      // start another inference or recreate a proposal under another identity.
      for (let step = 0; step < 2; step++) {
        const action: PendingEnhancement | null = this.pending;
        if (!action) throw new WorkbenchError("protocol_error", "Missing enhancement action.");
        const proposal: Enhancement =
          action.result ?? (await bounded(this.io.change(action.method, action.input)));
        if (
          proposal.id !== action.input.id ||
          proposal.task_id !== action.taskID ||
          (action.method === "enhancements.create" &&
            (proposal.task_id !== action.input.task_id ||
              proposal.source_revision !== action.input.source_revision)) ||
          proposal.revision <= Number(action.input.expected_revision)
        ) {
          throw new WorkbenchError(
            "protocol_error",
            "Enhancement confirmation does not match the request.",
          );
        }
        if (
          (action.method === "enhancements.accept" &&
            (proposal.state !== "accepted" ||
              proposal.source_revision !== action.input.expected_task_revision)) ||
          (action.method === "enhancements.undo" && proposal.state !== "undone")
        ) {
          throw new WorkbenchError(
            "protocol_error",
            "Enhancement receipt did not confirm the requested action.",
          );
        }
        action.result = proposal;
        let task: Task | null = null;
        if (action.method === "enhancements.accept" || action.method === "enhancements.undo") {
          task = await bounded(this.io.read(proposal.task_id));
          if (
            task.id !== proposal.task_id ||
            task.revision <= Number(action.input.expected_task_revision)
          ) {
            throw new WorkbenchError(
              "protocol_error",
              "Task confirmation does not match the enhancement.",
            );
          }
        }
        if (action.method === "enhancements.create" && proposal.state === "pending") {
          this.pending = {
            method: "enhancements.generate",
            input: {
              id: proposal.id,
              request_id: newID(),
              expected_revision: proposal.revision,
              ...selectionWire(this.selection()),
            },
            taskID: action.taskID,
            result: null,
          };
          continue;
        }
        this.pending = null;
        return { proposal, task };
      }
      throw new WorkbenchError("protocol_error", "Enhancement did not finish its start sequence.");
    } catch (cause) {
      if (
        cause instanceof WorkbenchError &&
        !["transport_error", "worker_error", "store_error", "protocol_error"].includes(
          cause.code,
        ) &&
        !(cause.code === "busy" && this.pending?.method === "enhancements.generate")
      )
        this.pending = null;
      throw cause;
    } finally {
      this.running = false;
    }
  }
}

export interface QuickEnhanceStart {
  task: Task;
  proposal: Enhancement;
}

export function createEnhancementInput(
  task: Task,
  fields: readonly EnhancementField[],
  provider: string,
  model: string,
  ids: { id: string; requestId: string },
): Record<string, unknown> | null {
  const allowed = enhanceableFields(task);
  const requested = [...new Set(fields)].filter((field) => allowed.includes(field));
  if (!requested.length) return null;
  const p = provider.trim();
  const m = model.trim();
  // biome-ignore lint/suspicious/noControlCharactersInRegex: intentional control-character/ANSI pattern
  if (!p || p.length > 128 || !m || m.length > 512 || /[\u0000-\u001f\u007f]/.test(p + m))
    return null;
  if (!ids.id || !ids.requestId) return null;
  return {
    id: ids.id,
    request_id: ids.requestId,
    expected_revision: 0,
    task_id: task.id,
    source_revision: task.revision,
    fields: requested,
    provider: p,
    model: m,
  };
}

export async function startQuickEnhance(
  task: Task,
  fields: readonly EnhancementField[],
  configuration: EnhancementConfiguration,
  action = new EnhancementAction(),
): Promise<QuickEnhanceStart> {
  const gate = canQuickEnhance(task, configuration, null);
  if (!gate.ok) throw new Error(gate.reason);
  const requested = fields.filter((field) => gate.fields.includes(field));
  const input = createEnhancementInput(
    task,
    requested,
    configuration.provider,
    configuration.model,
    {
      id: newID(),
      requestId: newID(),
    },
  );
  if (!input) throw new Error("Nothing is available to enhance.");
  const { proposal } = await action.run("enhancements.create", input, task.id);
  return { task, proposal };
}

/**
 * One Apple Intelligence enhancement, start to finish.
 *
 * The reason this is not a branch inside `startQuickEnhance` is the shape of
 * the lifecycle, not the shape of the code. A Manvi enhancement is *handed
 * off*: `create` then `generate`, and the sidecar completes it minutes later
 * while the UI polls. An Apple Intelligence enhancement is *run here*: create,
 * generate on this thread, complete. Sharing the entry point would mean one
 * function whose second half is dead for one of its callers.
 *
 * What is shared is everything that matters — the proposal is a real record in
 * the local store with an id, a revision and a source revision, so accepting,
 * undoing, the history drawer and the field locks all work without knowing
 * which engine wrote the text.
 *
 * A failure is written back as a failed proposal before it is rethrown. A
 * generation that vanished without a trace would leave a `pending` record
 * holding the "one live attempt" lock until its lease expired.
 */
export async function runAppleEnhancement(
  task: Task,
  fields: readonly EnhancementField[],
  source: {
    kind: "draft" | "improve" | "extract";
    notes: string;
    title: string;
    description: string;
    context: string;
  },
  io = { create: changeEnhancement, complete: completeEnhancement, draft: draftWithApple },
): Promise<Enhancement> {
  const requested = [...new Set(fields)].filter((field) => enhanceableFields(task).includes(field));
  const input = createEnhancementInput(task, requested, APPLE_ENGINE, APPLE_MODEL, {
    id: newID(),
    requestId: newID(),
  });
  if (!input) throw new WorkbenchError("invalid_input", "Nothing is available to enhance.");
  const proposal = await bounded(io.create("enhancements.create", input));
  if (
    proposal.id !== input.id ||
    proposal.task_id !== task.id ||
    proposal.source_revision !== task.revision
  ) {
    throw new WorkbenchError(
      "protocol_error",
      "Enhancement confirmation does not match the request.",
    );
  }
  const identity = { id: proposal.id, request_id: newID(), expected_revision: proposal.revision };
  try {
    const draft = await io.draft({
      kind: source.kind,
      fields: [...requested],
      notes: source.notes,
      title: source.title,
      description: source.description,
      context: source.context,
    });
    const completed = await bounded(
      io.complete({
        ...identity,
        ...(draft.title !== null && requested.includes("title") ? { title: draft.title } : {}),
        ...(draft.description !== null && requested.includes("description")
          ? { description: draft.description }
          : {}),
        ...(draft.rationale ? { rationale: draft.rationale } : {}),
      }),
    );
    if (completed.id !== proposal.id || completed.revision <= proposal.revision) {
      throw new WorkbenchError(
        "protocol_error",
        "Enhancement completion does not match the request.",
      );
    }
    return completed;
  } catch (cause) {
    const message = explainAppleError(cause);
    // Best effort: the record has a 180-second lease and will expire on its
    // own, so a failed cleanup must not replace the real error with its own.
    try {
      await bounded(
        io.complete({ ...identity, request_id: newID(), failure: message.slice(0, 2048) }),
      );
    } catch {
      /* the original failure is the one worth reporting */
    }
    throw cause instanceof WorkbenchError
      ? cause
      : new WorkbenchError(appleErrorCode(cause), message);
  }
}

export function acceptEnhancementInput(
  proposal: Enhancement,
  task: Task,
  fields: readonly EnhancementField[],
  requestId: string,
): Record<string, unknown> | null {
  if (
    proposal.state !== "ready" ||
    proposal.task_id !== task.id ||
    proposal.source_revision !== task.revision
  )
    return null;
  if (typeof requestId !== "string" || !requestId || requestId.length > 128) return null;
  const allowed = enhanceableFields(task);
  const requested = [...new Set(fields)].filter(
    (field) => proposal.fields.includes(field) && allowed.includes(field),
  );
  if (!requested.length) return null;
  return {
    id: proposal.id,
    request_id: requestId,
    expected_revision: proposal.revision,
    expected_task_revision: task.revision,
    fields: requested,
  };
}
