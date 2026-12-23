// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Turning a `ProvenanceFreshness` into the one thing a row can show.
 *
 * Pure, so the classification is testable without a repository, a component,
 * or a git binary. The rendering lives in `FreshnessBadge.svelte`; every
 * decision about *what* is being claimed lives here.
 */

import type { ProvenanceFreshness } from "./types";

/**
 * What a badge is claiming, in the order the classifier tests for it.
 *
 * The order is the contract, exactly as it is for policy verdicts: each arm
 * below is only reached because every arm above it did not apply. Reordering
 * them changes what the badge means. In particular `unknown` must stay first —
 * every other kind is a statement about the commit, and when the notes could
 * not be read there is no statement to make.
 */
export type FreshnessKind =
  | "unknown"
  | "failed"
  | "narrowed"
  | "unrecognised"
  | "unmeasured"
  | "fresh"
  | "stale"
  | "agent"
  | "unverified";

/** How a kind should read at a glance. Never derived from the kind's name. */
export type FreshnessTone = "good" | "warn" | "bad" | "muted";

export interface FreshnessBadge {
  kind: FreshnessKind;
  tone: FreshnessTone;
  /** Short enough for a table cell. */
  label: string;
  /** The full sentence, for a tooltip or `title`. */
  detail: string;
}

/** Normalized provenance attribution source for an agent session. */
export type SessionAttribution = "recorded" | "recorded_trailer" | "inferred" | "unrecognised";

/**
 * Reads the backend's `attribution`. Absent means recorded: notes written
 * before the field existed carry none. A word this build does not know is not
 * promoted to a record.
 */
export function sessionAttribution(raw: string | null | undefined): SessionAttribution {
  switch (raw?.trim() ?? "") {
    case "":
    case "recorded":
      return "recorded";
    case "recorded_trailer":
      return "recorded_trailer";
    case "inferred":
      return "inferred";
    default:
      return "unrecognised";
  }
}

/** How a session was tied to the commit, in words. Never the raw value. */
export function sessionAttributionLabel(raw: string | null | undefined): string {
  switch (sessionAttribution(raw)) {
    case "recorded":
      return "recorded";
    case "recorded_trailer":
      return "claimed in the commit message";
    case "inferred":
      return "inferred";
    case "unrecognised":
      return "source not known";
  }
}

/**
 * Orthogonal agent attribution badge derived from `ProvenanceFreshness.session`
 * independently of `verification`.
 */
export interface SessionBadge {
  /** Short enough for a chip beside the verification badge, e.g. `agent · claude-code`. */
  label: string;
  /** Full sentence for a tooltip, `title`, or `aria-label`. */
  detail: string;
  /** How the session was tied to the commit. */
  attribution: SessionAttribution;
  /** Normalized actor kind (e.g. `claude-code`, `gemini`, `agent`). */
  actorKind: string;
  /** Session identifier recorded on the commit or inferred from transcripts. */
  sessionId: string;
}

/**
 * Verdict strings this build understands as a pass.
 *
 * A closed set on purpose. The alternative — treating everything that is not a
 * known failure as a pass — means the first writer to invent a new verdict
 * gets a green badge for it. `provenance-verdict-contract` holds this in step
 * with what GitPulse's own writer emits.
 */
export const PASS_VERDICTS: readonly string[] = ["passed", "pass", "ok", "green", "success"];

/**
 * Verdict strings for a run that passed only part of the suite: every step
 * passed, but the tests were narrowed to the files the change reaches. A third
 * set, deliberately in neither of the others — it is not a pass of the whole
 * suite and not a failure, and a badge that read it as either would be wrong in
 * one direction or the other.
 */
export const NARROWED_VERDICTS: readonly string[] = ["passed-affected"];

/** Verdict strings this build understands as a recorded failure. */
export const FAIL_VERDICTS: readonly string[] = [
  "failed",
  "fail",
  "error",
  "red",
  "failure",
  "blocked",
];

/** Confidence as a whole percentage, or null when it was never measured. */
export function confidencePercent(f: ProvenanceFreshness): number | null {
  if (f.confidence === null) return null;
  return Math.round(f.confidence * 100);
}

function plural(n: number, one: string, many: string): string {
  return n === 1 ? `1 ${one}` : `${n} ${many}`;
}

function verifiedBy(f: ProvenanceFreshness): string {
  const by = f.verification?.checked_by?.trim();
  return by ? ` by ${by}` : "";
}

/** Why no session is named, as a sentence tail; empty when the backend gave no reason. */
function sessionNote(f: ProvenanceFreshness): string {
  // An answer from a build that predates these fields carries neither: read
  // that as "no reason given", never as a failure to render.
  const basis = f.session_basis ?? "";
  if (f.session_ambiguous) {
    return "; more than one agent session ran git here at that time, so none is named";
  }
  switch (basis) {
    case "":
      return "";
    case "no_ingested_session_command":
      // Not "no agent was involved": a session this machine does not ingest
      // (another Claude config directory, another tool) leaves no command row.
      return "; no ingested agent session's git command matches it (sessions Waylode does not ingest are not seen)";
    default:
      return `; which session made it couldn't be determined (${basis.replace(/_/g, " ")})`;
  }
}

/**
 * Classifies one commit's provenance.
 *
 * @param f the freshness record as the backend measured it
 */
export function freshnessBadge(f: ProvenanceFreshness): FreshnessBadge {
  // 1. Nothing could be established. This has to come first: every kind below
  //    is a claim about the commit, and here we have none to make. Letting it
  //    fall through to `unverified` would render a check that could not run
  //    identically to one that ran and found nothing recorded.
  if (!f.notes_readable) {
    return {
      kind: "unknown",
      tone: "muted",
      label: "unknown",
      detail:
        f.unmeasured_reason ||
        "this commit's provenance notes couldn't be read, so nothing is known about it",
    };
  }

  const verdict = f.verification?.verdict?.trim().toLowerCase() ?? "";

  if (f.verification) {
    // 2. A recorded failure outranks every question about freshness: how stale
    //    a failure is does not make it less of a failure.
    if (FAIL_VERDICTS.includes(verdict)) {
      return {
        kind: "failed",
        tone: "bad",
        label: "failed",
        detail: `verification recorded${verifiedBy(f)} as ${f.verification.verdict}`,
      };
    }

    // 2b. A pass of the affected tests only. Warn, never good: it says nothing
    //     about the rest of the suite, however fresh the commit is.
    if (NARROWED_VERDICTS.includes(verdict)) {
      return {
        kind: "narrowed",
        tone: "warn",
        label: "verified · affected tests only",
        detail:
          `affected tests passed${verifiedBy(f)}; the rest of the suite was not run` +
          (f.distance === null
            ? ""
            : f.distance === 0
              ? ""
              : `, and the base has gained ${plural(f.distance, "commit", "commits")} since`),
      };
    }

    // 3. A verdict this build has never heard of. Not a pass — a badge that
    //    goes green for an unrecognised word is a badge that goes green for
    //    the next word anyone invents.
    if (!PASS_VERDICTS.includes(verdict)) {
      return {
        kind: "unrecognised",
        tone: "warn",
        label: "unrecognised",
        detail:
          `this build does not recognize the verdict ${JSON.stringify(f.verification.verdict)}, ` +
          "so it is not read as a pass",
      };
    }

    // 4. Verified, but we cannot say how much has moved since. Distinct from
    //    fresh, which is the strongest claim available.
    if (f.distance === null) {
      return {
        kind: "unmeasured",
        tone: "warn",
        label: "verified · age unknown",
        detail:
          `verified${verifiedBy(f)}, but how far the base has moved since couldn't be ` +
          `measured: ${f.unmeasured_reason || "no reason was given"}`,
      };
    }

    // 5. Verified against exactly this tree.
    if (f.distance === 0) {
      return {
        kind: "fresh",
        tone: "good",
        label: "verified",
        detail: `verified${verifiedBy(f)}, and the base has not moved since`,
      };
    }

    // 6. Verified, decaying.
    const pct = confidencePercent(f);
    return {
      kind: "stale",
      tone: "warn",
      label: `verified · ${f.distance} behind`,
      detail:
        `verified${verifiedBy(f)}, but the base has gained ` +
        `${plural(f.distance, "commit", "commits")} since` +
        (pct === null ? "" : ` — confidence ${pct}%`),
    };
  }

  // 7. A session is tied to it and nobody checked it. Worth saying out loud:
  //    it is not the same as a commit nothing has ever touched. The tie is
  //    either a note someone recorded or an inference from a transcript's git
  //    command and the reflog entry after it; the detail says which, because
  //    an inference from time is weaker than a record.
  if (f.session) {
    const attribution = sessionAttribution(f.session.attribution);
    const inferred = attribution === "inferred";
    const windowSeconds = f.session.window_ms === null ? null : Math.round(f.session.window_ms / 1000);
    return {
      kind: "agent",
      tone: "warn",
      label: inferred ? "unverified · agent (inferred)" : "unverified · agent",
      detail:
        (inferred
          ? `inferred to be from agent session ${f.session.session_id}: its git command ran ` +
            `${windowSeconds === null ? "shortly" : `within ${windowSeconds}s`} before this commit was made`
          : attribution === "recorded_trailer"
            ? `its commit message says it is from agent session ${f.session.session_id}`
            : attribution === "unrecognised"
              ? `tied to agent session ${f.session.session_id} in a way this build does not recognize`
              : `written in agent session ${f.session.session_id}`) +
        `${f.session.summary ? ` (${f.session.summary})` : ""}, with no verification recorded`,
    };
  }

  // 8. Nothing recorded, and we know that for a fact. No session is named, and
  //    the detail says why rather than leaving "no session" to read as "no
  //    agent": only `no_ingested_session_command` means no transcript shows a git
  //    command for it.
  return {
    kind: "unverified",
    tone: "muted",
    label: "unverified",
    detail: `no verification has been recorded for this commit${sessionNote(f)}`,
  };
}

/**
 * Formats orthogonal agent attribution from `ProvenanceFreshness.session`
 * independently of `verification`.
 *
 * Returns `null` when provenance notes could not be read or no session is
 * attached to the commit. Never mutates or replaces `freshnessBadge(f)`.
 */
export function sessionBadge(f: ProvenanceFreshness): SessionBadge | null {
  if (!f.notes_readable || !f.session) {
    return null;
  }

  const rawActor = f.session.actor_kind?.trim() ?? "";
  const actorKind = rawActor || "agent";
  const sessionId = f.session.session_id?.trim() || "unknown";
  const attribution = sessionAttribution(f.session.attribution);

  const baseLabel =
    actorKind.toLowerCase() === "agent" ? "agent" : `agent · ${actorKind}`;
  const label =
    attribution === "inferred" ? `${baseLabel} (inferred)` : baseLabel;

  const summary = f.session.summary?.trim();
  const summaryTail = summary ? ` (${summary})` : "";
  const windowSeconds =
    f.session.window_ms === null ? null : Math.round(f.session.window_ms / 1000);

  let detail: string;
  if (attribution === "inferred") {
    detail =
      `inferred from agent session ${sessionId} (${actorKind}): its git command ran ` +
      `${windowSeconds === null ? "shortly" : `within ${windowSeconds}s`} before this commit was made${summaryTail}`;
  } else if (attribution === "recorded_trailer") {
    detail = `the commit message says it is from agent session ${sessionId} (${actorKind}); anyone can write that${summaryTail}`;
  } else if (attribution === "unrecognised") {
    detail = `tied to agent session ${sessionId} (${actorKind}) in a way this build does not recognize${summaryTail}`;
  } else {
    detail = `written in agent session ${sessionId} (${actorKind})${summaryTail}`;
  }

  return {
    label,
    detail,
    attribution,
    actorKind,
    sessionId,
  };
}

/**
 * True when a badge is worth drawing attention to in a dense list.
 *
 * `unverified` is the overwhelming majority of rows in any repository that has
 * only just started recording, so treating it as noteworthy would mean every
 * row shouts. Everything else is a state someone chose or a state we could not
 * establish, and both are worth seeing.
 */
export function isNoteworthy(badge: FreshnessBadge): boolean {
  return badge.kind !== "unverified";
}
