// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Whether `draft` is `template` as it was put in the message box. Git refuses a
 * commit whose template nobody edited, and such a draft is nobody's work.
 */
export function isUneditedTemplate(template: string | null, draft: string): boolean {
  return template !== null && draft.trim() !== "" && draft.trim() === template.trim();
}

/** The templates read in this window, for a reader of the draft that has none at hand. */
const readTemplates = new Set<string>();

export function noteTemplate(template: string | null): void {
  if (template !== null) readTemplates.add(template);
}

/** `draft`, or nothing when it is a template nobody edited. */
export function writtenDraft(draft: string): string {
  return [...readTemplates].some((template) => isUneditedTemplate(template, draft)) ? "" : draft;
}

/**
 * What the message box should hold instead of `draft`, or null to leave it.
 *
 * A template starts the message of a new commit. An amend, a fixup and a squash
 * have a message of their own, which an empty box keeps, so there an unedited
 * template is taken out again. Anything a person wrote stays.
 */
export function templateDraft(
  template: string | null,
  draft: string,
  startsNewMessage: boolean,
): string | null {
  if (template === null) return null;
  if (startsNewMessage) return draft.trim() ? null : template;
  return isUneditedTemplate(template, draft) ? "" : null;
}
