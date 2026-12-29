// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * A thread whose agent is Manvi. Experimental and off until the setting is
 * turned on. Manvi picks the model, and a cloud model bills the person, so
 * every start names it first; the host refuses any other.
 */
import type { ManviReviewTarget } from "../github/manviReview";
import { askConfirm } from "../stores/modalStore";
import { maviClient, type MaviModeId } from "./client";

/** The modes a Manvi thread may have (`WATCHED_MODES` in mavi/manvi.rs). */
export const MANVI_MODES: readonly MaviModeId[] = ["inspect", "ask", "edit"];

export const MANVI_MODE_NOTE =
  "Manvi-run threads offer Plan only, Ask first and Edit files: Waylode has no check inside Manvi that could stand in for you.";

export function isManviMode(mode: string): mode is MaviModeId {
  return (MANVI_MODES as readonly string[]).includes(mode);
}

export function describeManviTarget(target: ManviReviewTarget): string {
  return target.provider === "loopback" ? `${target.model} on this computer` : `${target.model} through the Anthropic API`;
}

export function manviThreadQuestion(target: ManviReviewTarget) {
  return {
    title: "Start a Manvi-run thread?",
    message: `Manvi will run this thread on ${describeManviTarget(target)}. ${
      target.provider === "loopback" ? "" : "It is billed to your account. "
    }This is experimental and has not been tested against a real Manvi.`,
    confirmLabel: "Start",
  };
}

/**
 * Asks before a Manvi agent starts. Answers the model agreed to, or null when
 * the person said no; throws with the reason when Manvi can't run one.
 */
export async function confirmManviStart(confirm: typeof askConfirm = askConfirm): Promise<ManviReviewTarget | null> {
  const status = await maviClient.manviStatus();
  if (!status.enabled) throw new Error("Manvi-run threads are off. Turn them on in Settings → Agents.");
  if (!status.ready || !status.target) throw new Error(status.reason ?? "Manvi can't run a thread now.");
  return (await confirm(manviThreadQuestion(status.target))) ? status.target : null;
}
