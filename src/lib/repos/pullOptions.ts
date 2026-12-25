// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** What a pull is asked for beyond merge or rebase. Absent means git's own settings. */
export interface PullOptions {
  /** Move the branch forward or refuse; never merge or rebase. */
  ffOnly?: boolean;
  /** Set uncommitted changes aside for the pull and put them back after it. */
  autostash?: boolean;
}

/**
 * Ends the output of a pull that went through but could not put the changes it
 * set aside back. `AUTOSTASH_KEPT` in the backend's `git_writer.rs` is the same text.
 */
export const AUTOSTASH_KEPT =
  "Pulled, but your uncommitted changes conflict with what came in. They are kept in the Stash list.";
