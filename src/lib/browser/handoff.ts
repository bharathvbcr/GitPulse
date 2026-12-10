/**
 * Unified browser element handoff router for Mavi threads and terminal agents.
 *
 * Routes a typed `ElementHandoffPayload` through the single recipient model in
 * `src/lib/terminal/recipient.ts`:
 * - Active / live Mavi thread: stages the cropped or annotated PNG as a
 *   `MaviAttachmentDraft` (respecting `MAX_MAVI_ATTACHMENTS` and
 *   `MAX_MAVI_IMAGE_BYTES`), appends framed DOM context + user note to the
 *   thread's draft, and focuses the thread without auto-submitting.
 * - Live terminal agent tab: formats a strictly single-line framed prompt with
 *   all C0/DEL/C1 controls stripped and inserts it unsubmitted via
 *   `insertChecked`.
 * - Only raw shell tabs (or no live agent/thread): never silently dumps
 *   untrusted DOM text into a shell PTY; offers to open a prefilled new Mavi
 *   thread or lets the user explicitly confirm sending to the shell tab.
 */

import {
  formatBytes,
  MAX_MAVI_ATTACHMENTS,
  MAX_MAVI_IMAGE_BYTES,
  mergeAttachments,
} from "../mavi/attachments";
import { relativeTo } from "../mavi/rows";
import type { ThreadRecord } from "../mavi/threads";
import type { MaviAttachmentDraft, MaviSummary } from "../mavi/types";
import {
  eligibleRecipients,
  isRawShellRecipient,
  pickRecipient,
  recipientKindOf,
  type RecipientCandidate,
} from "../terminal/recipient";
import { sanitizePathInline } from "./domSanitize";
import {
  formatElementHandoffForMavi,
  formatRichElementPrompt,
  type ElementHandoffPayload,
} from "./elementPicker";

export interface MaviRecipientSource {
  readonly records: readonly ThreadRecord[];
  readonly summaries: Readonly<Record<string, MaviSummary | undefined>>;
  readonly openKey: string | null;
  readonly panes: readonly { readonly key: string | null }[];
  readonly viewing: boolean;
}

/**
 * Builds unified `RecipientCandidate` rows for live local Mavi threads so they
 * can be ranked alongside live terminal tabs by `pickRecipient`.
 */
export function maviRecipientCandidates(source: MaviRecipientSource): RecipientCandidate[] {
  const out: RecipientCandidate[] = [];
  for (const record of source.records) {
    if (record.target.kind !== "local") continue;
    if (record.movedToTerminalAt !== null) continue;
    const summary = record.sessionId ? source.summaries[record.sessionId] : undefined;
    const live = Boolean(summary && summary.phase !== "ended");
    if (!live) continue;
    const shownInPane = source.panes.some((p) => p.key === record.key);
    out.push({
      id: `mavi:${record.key}`,
      kind: "mavi",
      launcher: "mavi",
      checkout: record.target.root,
      live: true,
      visible: source.viewing && shownInPane,
      active: source.openKey === record.key,
      threadKey: record.key,
      name: record.title,
    });
  }
  return out;
}

/** Estimates the decoded byte length of a base64 payload without allocating. */
export function estimateBase64DecodedBytes(base64: string): number {
  const clean = base64.replace(/\s+/g, "");
  if (!clean) return 0;
  let padding = 0;
  if (clean.endsWith("==")) padding = 2;
  else if (clean.endsWith("=")) padding = 1;
  return Math.max(0, Math.floor((clean.length * 3) / 4) - padding);
}

let fallbackDraftId = 0;

function nextHandoffAttachmentId(): string {
  fallbackDraftId += 1;
  try {
    if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
      return crypto.randomUUID();
    }
  } catch {
    /* fallback below */
  }
  return `browser-att-${Date.now()}-${fallbackDraftId}`;
}

function basenameOf(path: string): string {
  const cleaned = path.replace(/[\\/]+$/, "");
  const slash = Math.max(cleaned.lastIndexOf("/"), cleaned.lastIndexOf("\\"));
  return slash >= 0 ? cleaned.slice(slash + 1) : cleaned;
}

/**
 * Converts a browser element capture (saved PNG path and/or base64 PNG) into a
 * `MaviAttachmentDraft`, enforcing `MAX_MAVI_IMAGE_BYTES` (5 MiB) and returning
 * a clear warning if the image exceeds the inline limit.
 */
export function buildElementAttachmentDraft(
  payload: Pick<ElementHandoffPayload, "captureMode" | "imagePath" | "imageBase64">,
  checkout: string | null,
): { draft: MaviAttachmentDraft | null; warning: string | null } {
  if (payload.captureMode === "none") {
    return { draft: null, warning: null };
  }
  const cleanPath = payload.imagePath ? sanitizePathInline(payload.imagePath) : null;
  const cleanBase64 = payload.imageBase64?.trim() || null;
  if (!cleanPath && !cleanBase64) {
    return { draft: null, warning: null };
  }

  const sizeBytes = cleanBase64 ? estimateBase64DecodedBytes(cleanBase64) : null;
  const name = cleanPath
    ? basenameOf(cleanPath) || "element-snapshot.png"
    : payload.captureMode === "annotated"
      ? "element-annotated.png"
      : "element-crop.png";
  const relativePath = cleanPath && checkout ? relativeTo(cleanPath, checkout) : null;

  if (sizeBytes !== null && sizeBytes > MAX_MAVI_IMAGE_BYTES) {
    const warning = `Element screenshot exceeds ${formatBytes(MAX_MAVI_IMAGE_BYTES)} inline limit (${formatBytes(sizeBytes)}).`;
    if (!cleanPath) {
      return {
        draft: {
          id: nextHandoffAttachmentId(),
          path: null,
          relativePath: null,
          name,
          kind: "image",
          mimeType: "image/png",
          sizeBytes,
          warning,
        },
        warning,
      };
    }
    return {
      draft: {
        id: nextHandoffAttachmentId(),
        path: cleanPath,
        relativePath,
        name,
        kind: "image",
        mimeType: "image/png",
        sizeBytes,
        warning,
      },
      warning,
    };
  }

  const previewDataUrl = cleanBase64 ? `data:image/png;base64,${cleanBase64}` : undefined;
  return {
    draft: {
      id: nextHandoffAttachmentId(),
      path: cleanPath,
      relativePath,
      name,
      kind: "image",
      mimeType: "image/png",
      sizeBytes,
      ...(previewDataUrl ? { previewDataUrl } : {}),
      ...(!cleanPath && cleanBase64 ? { dataBase64: cleanBase64 } : {}),
    },
    warning: null,
  };
}

export interface MaviDraftTarget {
  readonly drafts: Readonly<Record<string, string | undefined>>;
  readonly draftAttachments: Readonly<Record<string, readonly MaviAttachmentDraft[] | undefined>>;
  setDraft(key: string, text: string): void;
  setDraftAttachments(key: string, attachments: readonly MaviAttachmentDraft[]): void;
}

/**
 * Stages a browser element handoff into an existing Mavi thread's composer
 * draft (attachments + framed text) without submitting.
 */
export function stageElementHandoffInMavi(
  threadKey: string,
  payload: ElementHandoffPayload,
  store: MaviDraftTarget,
  checkout: string | null,
): { staged: boolean; warning: string | null } {
  const warnings: string[] = [];

  const { draft: attDraft, warning: sizeWarning } = buildElementAttachmentDraft(payload, checkout);
  if (sizeWarning) warnings.push(sizeWarning);

  if (attDraft) {
    const existing = store.draftAttachments[threadKey] ?? [];
    const merged = mergeAttachments(existing, [attDraft], MAX_MAVI_ATTACHMENTS);
    if (merged.dropped > 0) {
      warnings.push(
        `Could not attach element screenshot: this thread already has the maximum of ${MAX_MAVI_ATTACHMENTS} attachments.`,
      );
    }
    store.setDraftAttachments(threadKey, merged.items);
  }

  const formatted = formatElementHandoffForMavi(payload);
  if (formatted) {
    const existingDraft = store.drafts[threadKey]?.trim() ?? "";
    const nextDraft = existingDraft ? `${existingDraft}\n\n${formatted}` : formatted;
    store.setDraft(threadKey, nextDraft);
  }

  return {
    staged: Boolean(attDraft || formatted),
    warning: warnings.length > 0 ? warnings.join(" ") : null,
  };
}

export type ShellFallbackChoice = "mavi" | "shell" | "cancel";

export interface ElementHandoffDeps {
  readonly candidates: readonly RecipientCandidate[];
  readonly checkout: string | null;
  readonly stickyId?: string | null;
  readonly maviStore: MaviDraftTarget;
  showMaviThread(key: string): Promise<void> | void;
  composeMaviThread(
    message: string,
    options?: { newWorktree?: boolean; attachments?: readonly MaviAttachmentDraft[] },
  ): void;
  insertTerminal(tabId: string, prompt: string): string | null | undefined;
  promptShellFallback(shell: RecipientCandidate): Promise<ShellFallbackChoice>;
  onWarning?(message: string): void;
  onError?(message: string): void;
}

export type ElementHandoffResult =
  | { readonly kind: "mavi-thread"; readonly threadKey: string; readonly warning: string | null }
  | { readonly kind: "mavi-compose"; readonly warning: string | null }
  | { readonly kind: "terminal"; readonly tabId: string }
  | { readonly kind: "cancelled" }
  | { readonly kind: "error"; readonly message: string };

/**
 * Routes a typed browser element handoff to the highest-ranked eligible
 * recipient without auto-submitting or silently injecting into a raw shell PTY.
 */
export async function routeElementHandoff(
  payload: ElementHandoffPayload,
  deps: ElementHandoffDeps,
): Promise<ElementHandoffResult> {
  if (payload.picks.length === 0) {
    return { kind: "cancelled" };
  }

  const checkout = payload.checkout ?? deps.checkout;
  const chosen = pickRecipient(deps.candidates, {
    checkout,
    stickyId: deps.stickyId ?? null,
    excludeShellFallback: true,
  });

  if (chosen) {
    if (recipientKindOf(chosen) === "mavi") {
      const threadKey = chosen.threadKey ?? chosen.id.replace(/^mavi:/, "");
      const { warning } = stageElementHandoffInMavi(threadKey, payload, deps.maviStore, chosen.checkout || checkout);
      if (warning) deps.onWarning?.(warning);
      await deps.showMaviThread(threadKey);
      return { kind: "mavi-thread", threadKey, warning };
    }

    const prompt = formatRichElementPrompt(payload.imagePath, payload.picks, {
      note: payload.note,
      includeStyles: payload.includeStyles,
      includeAncestors: payload.includeAncestors,
    });
    if (!prompt) return { kind: "cancelled" };
    const outcome = deps.insertTerminal(chosen.id, prompt);
    const refusal = outcome === undefined ? "That session is not ready for input yet." : outcome;
    if (refusal !== null) {
      deps.onError?.(refusal);
      return { kind: "error", message: refusal };
    }
    return { kind: "terminal", tabId: chosen.id };
  }

  // No active Mavi thread and no live terminal agent tab.
  // Never silently dump untrusted DOM text into a raw shell PTY.
  const shellCandidate = eligibleRecipients(deps.candidates).find((c) => isRawShellRecipient(c));
  if (shellCandidate) {
    const choice = await deps.promptShellFallback(shellCandidate);
    if (choice === "cancel") {
      return { kind: "cancelled" };
    }
    if (choice === "shell") {
      const prompt = formatRichElementPrompt(payload.imagePath, payload.picks, {
        note: payload.note,
        includeStyles: payload.includeStyles,
        includeAncestors: payload.includeAncestors,
      });
      if (!prompt) return { kind: "cancelled" };
      const outcome = deps.insertTerminal(shellCandidate.id, prompt);
      const refusal = outcome === undefined ? "That session is not ready for input yet." : outcome;
      if (refusal !== null) {
        deps.onError?.(refusal);
        return { kind: "error", message: refusal };
      }
      return { kind: "terminal", tabId: shellCandidate.id };
    }
  }

  // Open a prefilled new Mavi thread compose view (unsubmitted).
  const { draft: attDraft, warning } = buildElementAttachmentDraft(payload, checkout);
  if (warning) deps.onWarning?.(warning);
  const message = formatElementHandoffForMavi(payload);
  deps.composeMaviThread(message, {
    ...(attDraft ? { attachments: [attDraft] } : {}),
  });
  return { kind: "mavi-compose", warning };
}
