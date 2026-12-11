/**
 * Wire types for the file-content IPC payloads.
 *
 * These were declared inside BlameViewer and DiffViewer, which put them out of
 * reach of `check:types` — it needs a module to point at, not a component. A
 * Rust field rename would have surfaced as a silently `undefined` property in
 * whichever viewer had not been updated, the same failure TerminalRunResult
 * had before it was moved out of its components.
 */

/** Options for `cmd_get_file_blame` (Rust `git_reader::BlameOptions`). */
export interface BlameOptions {
  ignore_whitespace?: boolean;
  detect_moves?: boolean;
  detect_copies?: boolean;
  ignore_revs_file?: string;
}

/** One line of `git blame --porcelain` output. */
export interface BlameLine {
  line_no: number;
  commit_id: string;
  author_name: string;
  author_email: string;
  timestamp: number;
  content: string;
  /** The parent of `commit_id` git blamed through; absent for root or uncommitted lines. */
  previous_commit?: string;
  /** The file's path in `previous_commit` (differs across a rename). */
  previous_path?: string;
  /** Origin filename when copied or renamed from another path (`-C` / rename). */
  origin_path?: string;
  /** True when porcelain marked the line ignored/unblamable under `--ignore-revs-file`. */
  ignored?: boolean;
}

/** One commit in a file's `--follow` history (Rust `git_reader::FileHistoryEntry`). */
export interface FileHistoryEntry {
  id: string;
  author_name: string;
  author_email: string;
  timestamp: number;
  summary: string;
  path: string;
  renamed_from?: string;
}

/** One page of `cmd_get_file_history` (Rust `git_reader::FileHistoryPage`). */
export interface FileHistoryPage {
  entries: FileHistoryEntry[];
  has_more: boolean;
  truncated?: boolean;
  truncation_reason?: string;
}

/** One commit hunk from `cmd_get_line_history` (Rust `git_reader::LineHistoryEntry`). */
export interface LineHistoryEntry {
  commit_id: string;
  author_name: string;
  author_email: string;
  timestamp: number;
  summary: string;
  path: string;
  patch: string;
}

/** Bounded output of `cmd_get_line_history` (Rust `git_reader::LineHistoryReport`). */
export interface LineHistoryReport {
  entries: LineHistoryEntry[];
  truncated?: boolean;
  truncation_reason?: string;
}

/** What a file-tree delete removed (Rust `git_writer::DeleteOutcome`). */
export interface DeleteOutcome {
  path: string;
  /** Removed with `git rm` — restorable from HEAD until committed. */
  tracked_removed: number;
  /** Removed with `git clean` — not recoverable from git. */
  untracked_removed: number;
  /** Ignored files or a nested repository are still on disk at `path`. */
  left_behind: boolean;
}

/**
 * A text file's line-ending style (Rust `text_shape::LineEnding`). `mixed`
 * includes any lone CR: the editor's textarea turns all of them into LF, so
 * a mixed file cannot be saved without rewriting its endings.
 */
export type LineEnding = "lf" | "crlf" | "mixed";

/** A single file's contents, as text or base64 depending on `is_binary`. */
export interface FileBlob {
  path: string;
  is_binary: boolean;
  is_image: boolean;
  mime: string;
  text?: string | null;
  base64?: string | null;
  /** Bytes `text` shows as U+FFFD; non-zero means `text` is not faithful. */
  invalid_utf8_bytes: number;
  /** Absent for binary files. */
  eol?: LineEnding | null;
  /**
   * The version of the working-tree file these bytes are, handed back to
   * `cmd_write_file_content` as `expected_base`. `"absent"` when the working
   * tree has no file (the index supplied the content); null for a commit read.
   */
  disk_base?: string | null;
}

/** `engine::git_cli::SavedFile`: the base a draft carries after a save. */
export interface SavedFile {
  disk_base: string;
}

/**
 * `engine::git_cli::FileWriteError`: why a create or save did not happen, as
 * `{code, message, ...}`. Every variant carries a `message` to show.
 */
export type FileWriteError =
  /** A create found something at the path; nothing was written. */
  | { code: "already_exists"; message: string; path: string }
  /** The save's base is not what is on disk; `actual` is the disk's token now. */
  | { code: "changed_on_disk"; message: string; path: string; expected: string; actual: string }
  /** Refused or failed before anything was written. */
  | { code: "refused"; message: string };

/**
 * Single-file language detection. Consumed as an anonymous
 * `{ name; color_hex; category }` at the invoke call until it was named here —
 * the shape TerminalRunResult was in before a rename could silently blank a
 * field in one caller and not another.
 */
export interface LanguageInfo {
  name: string;
  color_hex: string;
  category: string;
}
