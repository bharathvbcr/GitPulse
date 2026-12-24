/**
 * The compiler cache agent terminals build through: its switch, its size and
 * the one way it is emptied (a person asking).
 */
import { invoke } from "../ipc/invoke";
import { formatBytes } from "../mavi/attachments";

export interface CompilerCacheStatus {
  enabled: boolean;
  path: string;
  bytes: number;
  cap_bytes: number;
  entries: number;
  hits: number;
  misses: number;
  full: boolean;
}

export const getCompilerCacheStatus = () => invoke<CompilerCacheStatus>("cmd_compiler_cache_status");

export const setCompilerCacheEnabled = (enabled: boolean) =>
  invoke<CompilerCacheStatus>("cmd_compiler_cache_set_enabled", { enabled });

export const clearCompilerCache = () => invoke<CompilerCacheStatus>("cmd_compiler_cache_clear");

export function sizeLine(status: CompilerCacheStatus): string {
  return `${formatBytes(status.bytes)} of ${formatBytes(status.cap_bytes)} used.`;
}

/** What is named before anything is deleted. */
export function clearQuestion(status: CompilerCacheStatus): string {
  return `This deletes ${formatBytes(status.bytes)} of compiled dependencies in ${status.path}. The next builds compile them again. Nothing else is touched.`;
}
