/**
 * Wire types for git-native provenance notes.
 *
 * A verification note is a claim about a tree at a moment; freshness says how
 * far the world has moved since. These live in their own module because
 * `wire-type-locality-contract` forbids snake_case payload shapes inside
 * `.svelte` files, where `check:types` cannot reach them.
 *
 * Mirrors `src-tauri/src/engine/provenance.rs`.
 */

/** A recorded verification of one commit. */
export interface VerificationNote {
  verdict: string;
  verified_at: number;
  checked_by: string;
  task_id: string | null;
  details: string | null;
  tree_oid?: string;
}

/** One agent session episode, attached to the commit it produced. */
export interface SessionEpisodeNote {
  session_id: string;
  actor_kind: string;
  transcript_path: string | null;
  created_at: number;
  summary: string | null;
  /**
   * How the session was tied to the commit: `recorded` (a git note says so) or
   * `inferred` (a transcript command and the reflog entry after it, within
   * `window_ms`). `null` on a note written before the field existed, which is
   * a recorded one.
   */
  attribution: string | null;
  /** The window an `inferred` link was made in; `null` when recorded. */
  window_ms: number | null;
}

/** How far the base has moved since a commit was noted. */
export interface ProvenanceFreshness {
  commit_sha: string;
  /**
   * How many commits the base has that this one does not
   * (`rev-list --count <commit>..<base>`), or `null` when it could not be
   * measured. It is 0 for a commit *ahead of* the base as well as for the base
   * tip, so it says how far the base moved, not whether the commit is on it:
   * read `landed_on_base` and `ahead` for that.
   *
   * `null` is not zero. Zero is the strongest claim this type can make —
   * "nothing has moved since this was verified" — so a failed measurement
   * must never arrive as one.
   */
  distance: number | null;
  /**
   * How much a recorded pass still counts; decays with distance. `null` when
   * `verified` is false (no note, or a note recording a failure, a narrowed
   * run or an unrecognised verdict) or the distance could not be measured.
   */
  confidence: number | null;
  /** True only when the distance was measured *and* is zero. */
  is_fresh: boolean;
  /** Empty when the distance was measured; otherwise why it was not. */
  unmeasured_reason: string;
  /**
   * Whether the note refs could be read at all.
   *
   * False means we do not know whether this commit is verified — which is a
   * different thing from knowing that it is not. Without it, "this repository
   * has never recorded a verification" and "its notes could not be read"
   * arrive as the same empty answer, and the badge would have to render an
   * unexamined commit as an unverified one.
   */
  notes_readable: boolean;
  /**
   * Whether a verification note is attached *and* records a pass of the whole
   * suite (a verdict in `PASS_VERDICTS`). A failed, narrowed or unrecognised
   * note is `false` here; `verification` still carries it, and the badge
   * classifies it from `verification.verdict`. `confidence` is `null`
   * whenever this is `false`.
   */
  verified: boolean;
  verification: VerificationNote | null;
  session: SessionEpisodeNote | null;
  /**
   * Why `session` is what it is: `recorded_note`, `inferred_from_command`, or,
   * when `session` is `null`, the reason (`no_ingested_session_command`,
   * `ambiguous_sessions`, `command_outside_window`, `no_reflog_entry`, ...).
   * A `null` session is never "no agent was involved": even
   * `no_ingested_session_command` says only that no *ingested* transcript shows a
   * git command for it (sessions GitPulse does not ingest leave none). Empty when
   * the commit was not examined at all.
   */
  session_basis: string;
  /**
   * More than one session had a git command that could have made the commit, so
   * `session` is `null` rather than a guess.
   */
  session_ambiguous: boolean;
  /**
   * Whether the commit is reachable from the base (landed there by fast-forward
   * or merge). `false` is a measured "not reachable": a commit *ahead of* the
   * base has `distance` 0 and is still `false` here. `null` when it could not
   * be measured (unresolvable base, shallow clone, a badge row) — never `false`.
   */
  landed_on_base: boolean | null;
  /** The same reachability, under the name the freshness fields are read against. */
  on_base: boolean | null;
  /** The commit the base resolved to. */
  base_oid: string | null;
  /** The common ancestor of the commit and the base. */
  merge_base: string | null;
  /** Commits on this one and not on the base. */
  ahead: number | null;
  /** Commits on the base and not on this one; equals `distance` when both were measured. */
  behind: number | null;
  /** Empty when the relation was measured; otherwise why it was not. */
  base_relation_reason: string;
}

/**
 * Verified green-ref watermark for a target branch (`refs/gitpulse/green/<branch>`).
 * Mirrors `GreenRefStatus` in `src-tauri/src/engine/provenance.rs`.
 */
export interface GreenRefStatus {
  branch: string;
  full_ref: string;
  verified_oid: string;
  commit_timestamp: number | null;
  branch_tip_oid: string | null;
  commits_ahead: number | null;
}

/**
 * Persisted landing record from `.devcouncil/ledger.sqlite` `land_identities`,
 * enriched with live reachability and revert detection.
 * Mirrors `LandIdentityRecord` in `src-tauri/src/ledger/land_identity.rs`.
 */
export interface LandIdentityRecord {
  id: number;
  target_ref: string;
  source_oid: string;
  landed_oid: string;
  status: string;
  recorded_at: string;
  reverted_by: string | null;
  reachable: boolean;
}
