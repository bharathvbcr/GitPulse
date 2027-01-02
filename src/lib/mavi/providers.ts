// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The agents a Mavi thread can run, and what each can and cannot do there.
 *
 * Claude Code, Codex and any custom launcher profile in ACP mode run behind
 * the same host. They differ in ways a person has to be told about before
 * choosing (attachments, remote hosts, whether a conversation survives its
 * agent), so those differences live here once instead of in each form.
 */
import type { ThreadRecord } from "./threads";
import type { MaviBackend, MaviCapabilities } from "./types";

/** One agent to start a thread with. */
export interface ProviderChoice {
  readonly backend: MaviBackend;
  /** The custom launcher profile, for ACP only. */
  readonly launcherId: string | null;
}

export interface ProviderOption extends ProviderChoice {
  readonly label: string;
  readonly available: boolean;
  /** Why it cannot be chosen now, or null. */
  readonly reason: string | null;
}

/** What names a launcher profile, as the tools config lists them. */
export interface LauncherName {
  readonly id: string;
  readonly label: string;
  /** The command it runs, where that is shown. */
  readonly binary?: string;
}

export function providerId(choice: ProviderChoice): string {
  return choice.backend === "acp" ? `acp:${choice.launcherId ?? ""}` : choice.backend;
}

export function sameProvider(a: ProviderChoice, b: ProviderChoice): boolean {
  return providerId(a) === providerId(b);
}

export function providerLabel(
  backend: MaviBackend,
  launcherId: string | null | undefined,
  launchers: readonly LauncherName[] = [],
): string {
  if (backend === "claude") return "Claude Code";
  if (backend === "codex") return "Codex";
  if (backend === "manvi") return "Manvi";
  // The profile may have been renamed or removed since; its id still says which.
  return launchers.find((l) => l.id === launcherId)?.label || launcherId || "ACP agent";
}

export function providerOf(record: Pick<ThreadRecord, "backend" | "launcherId">): ProviderChoice {
  return { backend: record.backend ?? "claude", launcherId: record.launcherId ?? null };
}

/**
 * The agent chosen in an unsent new-thread form, and its model, by the form's
 * draft key. The draft store saves only the agents it already knew, so a Codex
 * or custom choice is remembered here while the app runs and falls back to the
 * default after.
 */
export const newThreadProviders = new Map<string, ProviderChoice & { readonly model: string }>();

/** Claude Code, Codex, and loadSession-capable ACP agents can resume conversations. */
export function canResumeConversation(backend: MaviBackend, capabilities?: MaviCapabilities | null): boolean {
  if (capabilities) return capabilities.resume;
  return backend === "claude" || backend === "codex";
}

/**
 * Which agents a thread can run on an ssh host. The host refuses Codex and
 * custom agents there until that is turned on in Settings.
 */
export function runsOverSsh(agent: MaviBackend | "agy"): boolean {
  return agent === "claude" || agent === "codex" || agent === "acp";
}

/** Claude Code, Codex, and ACP agents accept attachments; Manvi does not. */
export function takesAttachments(backend: MaviBackend, capabilities?: MaviCapabilities | null): boolean {
  if (capabilities) return capabilities.attachments;
  return backend === "claude" || backend === "codex" || backend === "acp";
}

/** Whether a running thread can switch permission mode live. */
export function canSwitchModeLive(backend: MaviBackend, capabilities?: MaviCapabilities | null): boolean {
  if (capabilities) return capabilities.live_mode;
  return backend === "claude" || backend === "codex";
}

/** Whether a running thread can switch model live. */
export function canSwitchModelLive(backend: MaviBackend, capabilities?: MaviCapabilities | null): boolean {
  if (capabilities) return capabilities.live_model;
  return backend === "claude" || backend === "codex";
}

/** Only Codex accepts mid-turn steering (`turn/steer`); other agents take input between turns. */
export function canSteerMidTurn(backend: MaviBackend): boolean {
  return backend === "codex";
}

export function noSteerNote(label: string): string {
  return `${label} accepts input only between turns; messages wait in the queue until this turn ends.`;
}

/** A turn takes files where `takesAttachments` says so; one that is already running does not. */
export function steerAttachmentsNote(label: string): string {
  return `A running ${label} turn can't take attached files. Queue the message to send them when this turn ends.`;
}

export function attachmentsNote(label: string): string {
  return `${label} threads can't take attached files. Mention a file with @ and the agent reads it itself.`;
}

export function noResumeNote(label: string): string {
  return `${label} can't pick up a conversation once its agent has ended. The messages stay readable here.`;
}

/** What keeps the conversation when a thread leaves the list, in a sentence for the confirmation. */
export function conversationKeptBy(record: Pick<ThreadRecord, "backend" | "conversationId" | "capabilities">): string {
  switch (record.backend ?? "claude") {
    case "claude":
      return (
        "Claude Code keeps the conversation's transcript" +
        (record.conversationId ? `, so it can still be resumed in a terminal with its id ${record.conversationId}.` : ".")
      );
    case "codex":
      return "Codex keeps its own record of the conversation" + (record.conversationId ? ` under the id ${record.conversationId}.` : ".");
    case "acp":
      if (record.capabilities?.resume) {
        return (
          "This ACP agent keeps its own record of the conversation" +
          (record.conversationId ? ` under the id ${record.conversationId}.` : ".")
        );
      }
      return "This agent keeps no conversation to come back to.";
    default:
      return "This agent keeps no conversation to come back to.";
  }
}
