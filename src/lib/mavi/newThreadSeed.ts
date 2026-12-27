// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What the new-thread form opens with when somebody hands it text ("Discuss in
 * Mavi", a review queue, a hand-off) while an unsent draft may be waiting.
 *
 * The form saves whatever it holds over the one draft its repository has, so
 * opening with the handed text alone destroyed the draft. The draft stays, and
 * the text goes below it. A caller that asks to hear when its text is sent
 * looks for it inside the message, so it still finds it there.
 */

import type { MaviNewThreadDraft } from "../stores/composerDraftStore";
import { mergeAttachments } from "./attachments";
import type { MaviAttachmentDraft } from "./types";

export interface NewThreadSeed {
  readonly message: string;
  readonly attachments: MaviAttachmentDraft[];
  /** The draft whose other choices (target, agent, model, mode) the form keeps. */
  readonly draft: MaviNewThreadDraft | undefined;
  /** Whether handed text was added to a draft, which the form says. */
  readonly joined: boolean;
  /** Files past the attachment limit that were left out. */
  readonly dropped: number;
}

export function seedNewThread(
  prefill: string,
  handed: readonly MaviAttachmentDraft[] | undefined,
  saved: MaviNewThreadDraft | undefined,
): NewThreadSeed {
  const incoming = handed ?? [];
  if (!prefill && incoming.length === 0) {
    return {
      message: saved?.message ?? "",
      attachments: [...(saved?.attachments ?? [])],
      draft: saved,
      joined: false,
      dropped: 0,
    };
  }
  // A draft of settings alone holds nothing the person wrote: the request
  // starts clean, in the repository it was made from.
  if (!saved || (!saved.message.trim() && saved.attachments.length === 0)) {
    return { message: prefill, attachments: [...incoming], draft: undefined, joined: false, dropped: 0 };
  }
  const { items, dropped } = mergeAttachments(saved.attachments, incoming);
  const kept = saved.message.trimEnd();
  // Asking twice for the same thing is not two messages. Only at the end, where
  // the first asking put it: a short text also occurs inside other words.
  const wanted = prefill.trim();
  const repeated = !wanted || kept === wanted || kept.slice(-wanted.length - 2) === `\n\n${wanted}`;
  return {
    message: repeated ? saved.message : kept ? `${kept}\n\n${prefill}` : prefill,
    attachments: items,
    draft: saved,
    joined: !repeated || items.length > saved.attachments.length,
    dropped,
  };
}
