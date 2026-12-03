/**
 * The crash dialog's real effects: the three backend commands, the clipboard
 * and the external opener. The command names are module constants so
 * `check:ipc` can resolve them statically.
 */
import { copyText } from "../desktop/clipboard";
import { openExternal } from "../desktop/openExternal";
import { invoke } from "../ipc/invoke";
import type { CrashDeps, CrashReportView } from "./crashReport";

export const CRASH_PENDING_COMMAND = "cmd_crash_report_pending";
export const CRASH_RESOLVE_COMMAND = "cmd_crash_report_resolve";
export const CRASH_POST_COMMAND = "cmd_crash_report_post";

export const crashDeps: CrashDeps = {
  pending: () => invoke<CrashReportView | null>(CRASH_PENDING_COMMAND),
  resolve: (args) => invoke<void>(CRASH_RESOLVE_COMMAND, args),
  post: (args) => invoke<string>(CRASH_POST_COMMAND, args),
  copy: copyText,
  open: openExternal,
};
