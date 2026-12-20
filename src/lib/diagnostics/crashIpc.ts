// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The crash dialog's real effects: the backend commands, the clipboard and the
 * external opener. The command names are module constants so `check:ipc` can
 * resolve them statically.
 */
import { copyText } from "../desktop/clipboard";
import { openExternal } from "../desktop/openExternal";
import { invoke } from "../ipc/invoke";
import type {
  CrashBundle,
  CrashDeps,
  CrashReportView,
  PostOutcome,
  Preflight,
  SafeModeStatus,
} from "./crashReport";

export const CRASH_PENDING_COMMAND = "cmd_crash_report_pending";
export const CRASH_RESOLVE_COMMAND = "cmd_crash_report_resolve";
export const CRASH_PREFLIGHT_COMMAND = "cmd_crash_report_preflight";
export const CRASH_POST_COMMAND = "cmd_crash_report_post";
export const CRASH_COMMENT_COMMAND = "cmd_crash_report_comment";
export const CRASH_BUNDLE_COMMAND = "cmd_crash_report_bundle";
export const CRASH_SAFE_MODE_COMMAND = "cmd_crash_safe_mode_status";
export const CRASH_SAFE_MODE_CLEAR_COMMAND = "cmd_crash_safe_mode_clear";

export const crashDeps: CrashDeps = {
  pending: () => invoke<CrashReportView | null>(CRASH_PENDING_COMMAND),
  resolve: (args) => invoke<void>(CRASH_RESOLVE_COMMAND, args),
  preflight: (args) => invoke<Preflight>(CRASH_PREFLIGHT_COMMAND, args),
  post: (args) => invoke<PostOutcome>(CRASH_POST_COMMAND, args),
  comment: (args) => invoke<string>(CRASH_COMMENT_COMMAND, args),
  bundle: (args) => invoke<CrashBundle>(CRASH_BUNDLE_COMMAND, args),
  safeMode: () => invoke<SafeModeStatus>(CRASH_SAFE_MODE_COMMAND),
  clearSafeMode: () => invoke<SafeModeStatus>(CRASH_SAFE_MODE_CLEAR_COMMAND),
  copy: copyText,
  open: openExternal,
};
