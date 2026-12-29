// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { formatRelativeTime } from "../../format";
import { readIpcError } from "../../ipc/invoke";
import type { RunnerView } from "../../runners/client";
import { formatError } from "../../ui/formatError";

/** Each probe is its own ssh connection and a few commands on the host. */
export const MAX_PARALLEL_CHECKS = 4;

/** A check that did not get through to the host. The stored `last_probe` does not change on one. */
export interface ReachFailure {
  code: string | null;
  message: string;
  /** Epoch milliseconds. */
  at: number;
}

/** The refusal's code, which `RunnerError::into_command_error` (runner/error.rs) puts first in `[brackets]`. */
export function runnerErrorCode(rejection: unknown): string | null {
  const refusal = readIpcError(rejection);
  if (!refusal) return null;
  return /^\[([a-z_]+)\] /.exec(refusal.message)?.[1] ?? null;
}

export function reachFailure(rejection: unknown, at: number = Date.now()): ReachFailure {
  return { code: runnerErrorCode(rejection), message: formatError(rejection), at };
}

/** The words of the chip shown in place of "Ready". */
export function reachLabel(code: string | null): string {
  switch (code) {
    case "runner_unreachable": return "Unreachable";
    case "ssh_auth_failed": return "Sign-in failed";
    case "host_key_changed": return "Host key changed";
    case "host_key_unknown": return "Host key unknown";
    default: return "Check failed";
  }
}

/** Whether to offer a sign-in: ssh turned the last login down, or the runner was never checked. */
export function offersSignin(runner: Pick<RunnerView, "last_probe">, failure: ReachFailure | undefined): boolean {
  return failure?.code === "ssh_auth_failed" || (!runner.last_probe && !failure);
}

/** "tried 5m ago", from a failed check. */
export function triedAgo(atMs: number, nowMs: number = Date.now()): string {
  return `tried ${formatRelativeTime(Math.floor(atMs / 1000), Math.floor(nowMs / 1000))}`;
}

/**
 * What a slow refresh read about the runners, unless a row changed meanwhile:
 * then the local list is read again, so an older snapshot never undoes the change.
 */
export async function settledRunners<T>(read: T, changed: boolean, reread: () => Promise<T>): Promise<T> {
  return changed ? reread() : read;
}

/** "checked 3d ago", from a probe's timestamp; empty when it cannot be read. */
export function checkedAgo(at: string, nowMs: number = Date.now()): string {
  const ms = Date.parse(at);
  if (!Number.isFinite(ms)) return "";
  return `checked ${formatRelativeTime(Math.floor(ms / 1000), Math.floor(nowMs / 1000))}`;
}

/** Runs `run` over `items`, at most `limit` at once. `run` reports its own failures. */
export async function runLimited<T>(items: readonly T[], limit: number, run: (item: T) => Promise<void>): Promise<void> {
  const queue = [...items];
  const worker = async () => {
    for (let item = queue.shift(); item !== undefined; item = queue.shift()) await run(item);
  };
  await Promise.all(Array.from({ length: Math.min(limit, queue.length) }, worker));
}

/** The host aliases to suggest: those known to ssh that are not a runner yet. */
export function suggestedHosts(hosts: readonly string[], runners: readonly Pick<RunnerView, "alias">[]): string[] {
  const taken = new Set(runners.map((runner) => runner.alias));
  return hosts.filter((host) => !taken.has(host));
}

/** Why the add form's pins cannot be sent, or null. Both blank is fine: ssh's known_hosts or the native dialog decides. */
export function pinInputError(hostKey: string, hostCa: string, validKey: (raw: string) => boolean): string | null {
  if (hostKey.trim() && hostCa.trim()) return "Enter a host public key or a host CA line, not both.";
  if (hostKey.trim() && !validKey(hostKey)) return "The SSH host public key must be <type> <base64>. Leave it blank to use your known hosts.";
  return null;
}
