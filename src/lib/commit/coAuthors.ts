// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Validated `Co-authored-by:` trailer helpers for the commit composer.
 *
 * Validation rules mirror `CoAuthorTrailer::format_checked` so trailers
 * inserted from the UI can never inject control characters, extra headers,
 * or malformed angle-bracket delimiters into a commit message.
 */

export interface CoAuthor {
  name: string;
  email: string;
}

export type CoAuthorValidation =
  | { ok: true; author: CoAuthor; trailer: string }
  | { ok: false; error: string };

/** Maximum length for either the display name or email field. */
export const MAX_CO_AUTHOR_FIELD_LEN = 200;

/** Default cap on recent repository authors surfaced in the composer picker. */
export const DEFAULT_RECENT_CO_AUTHORS_LIMIT = 20;

const CONTROL_CHAR_RE = /[\u0000-\u001f\u007f]/;
const WHITESPACE_RE = /\s/;
const TRAILER_LINE_RE = /^[A-Za-z][A-Za-z0-9-]*:\s+.+$/;
const CO_AUTHOR_PREFIX_RE = /^co-authored-by:/i;

function hasForbiddenDelimOrControl(value: string): boolean {
  return (
    CONTROL_CHAR_RE.test(value) ||
    value.includes("<") ||
    value.includes(">")
  );
}

/**
 * Validate a co-author's name and email and return a formatted
 * `Co-authored-by: Name <email>` trailer.
 */
export function formatCoAuthorTrailer(name: string, email: string): CoAuthorValidation {
  if (CONTROL_CHAR_RE.test(name) || CONTROL_CHAR_RE.test(email)) {
    return { ok: false, error: "Co-author name and email cannot contain control characters or newlines." };
  }
  const cleanName = name.trim();
  const cleanEmail = email.trim();

  if (!cleanName) {
    return { ok: false, error: "Co-author name cannot be empty." };
  }
  if (cleanName.length > MAX_CO_AUTHOR_FIELD_LEN) {
    return {
      ok: false,
      error: `Co-author name must be ${MAX_CO_AUTHOR_FIELD_LEN} characters or fewer.`,
    };
  }
  if (hasForbiddenDelimOrControl(cleanName)) {
    return { ok: false, error: "Co-author name cannot contain '<', '>', or control characters." };
  }

  if (!cleanEmail) {
    return { ok: false, error: "Co-author email cannot be empty." };
  }
  if (cleanEmail.length > MAX_CO_AUTHOR_FIELD_LEN) {
    return {
      ok: false,
      error: `Co-author email must be ${MAX_CO_AUTHOR_FIELD_LEN} characters or fewer.`,
    };
  }
  if (hasForbiddenDelimOrControl(cleanEmail) || WHITESPACE_RE.test(cleanEmail)) {
    return {
      ok: false,
      error: "Co-author email cannot contain whitespace, '<', '>', or control characters.",
    };
  }

  const parts = cleanEmail.split("@");
  if (parts.length !== 2 || parts[0].length === 0 || parts[1].length === 0) {
    return { ok: false, error: "Co-author email must be a valid local@domain address." };
  }

  return {
    ok: true,
    author: { name: cleanName, email: cleanEmail },
    trailer: `Co-authored-by: ${cleanName} <${cleanEmail}>`,
  };
}

/**
 * Parse a free-form `Name <email>` input string from the custom co-author form.
 */
export function parseCoAuthorInput(raw: string): CoAuthorValidation {
  if (CONTROL_CHAR_RE.test(raw)) {
    return { ok: false, error: "Co-author input cannot contain control characters or newlines." };
  }
  const trimmed = raw.trim();
  if (!trimmed) {
    return { ok: false, error: "Enter a co-author as Name <email>." };
  }
  const openIdx = trimmed.indexOf("<");
  const closeIdx = trimmed.lastIndexOf(">");
  if (openIdx <= 0 || closeIdx !== trimmed.length - 1 || closeIdx <= openIdx + 1) {
    return { ok: false, error: "Use the format Name <email@domain>." };
  }
  const name = trimmed.slice(0, openIdx);
  const email = trimmed.slice(openIdx + 1, closeIdx);
  return formatCoAuthorTrailer(name, email);
}

/**
 * Extract deduplicated recent authors from loaded graph commits, preserving
 * most-recent-first order and discarding entries that fail trailer validation.
 */
export function extractRecentCoAuthors(
  commits: ReadonlyArray<{ author_name: string; author_email: string }>,
  limit: number = DEFAULT_RECENT_CO_AUTHORS_LIMIT,
): CoAuthor[] {
  const seen = new Set<string>();
  const authors: CoAuthor[] = [];
  for (const commit of commits) {
    if (authors.length >= limit) break;
    const validated = formatCoAuthorTrailer(commit.author_name ?? "", commit.author_email ?? "");
    if (!validated.ok) continue;
    const key = validated.author.email.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    authors.push(validated.author);
  }
  return authors;
}

/**
 * Check whether a commit message already contains the given trailer line
 * (case-insensitive, ignoring leading/trailing whitespace per line).
 */
export function hasCoAuthorTrailer(message: string, trailer: string): boolean {
  const target = trailer.trim().toLowerCase();
  if (!target) return false;
  return message
    .split(/\r?\n/)
    .some((line) => line.trim().toLowerCase() === target);
}

function endsWithTrailerBlock(lines: string[]): boolean {
  let idx = lines.length - 1;
  if (idx < 2) return false;
  let sawTrailer = false;
  while (idx >= 0 && lines[idx].trim().length > 0) {
    if (!TRAILER_LINE_RE.test(lines[idx].trim())) return false;
    sawTrailer = true;
    idx -= 1;
  }
  return sawTrailer && idx >= 1 && lines[idx].trim().length === 0;
}

/**
 * Append a `Co-authored-by:` trailer to a commit message without duplicating
 * an existing identical trailer. Inserts a blank line before the first trailer
 * block, and places subsequent trailers on adjacent lines.
 */
export function appendCoAuthorTrailer(message: string, trailer: string): string {
  const cleanTrailer = trailer.trim();
  if (!cleanTrailer) return message;
  if (hasCoAuthorTrailer(message, cleanTrailer)) return message;

  const trimmedEnd = message.replace(/\s+$/, "");
  if (!trimmedEnd) {
    return cleanTrailer;
  }

  const lines = trimmedEnd.split(/\r?\n/);
  if (endsWithTrailerBlock(lines) || isCoAuthorTrailerOnly(trimmedEnd)) {
    return `${trimmedEnd}\n${cleanTrailer}`;
  }
  return `${trimmedEnd}\n\n${cleanTrailer}`;
}

/**
 * True when the message is non-empty and consists solely of `Co-authored-by:`
 * trailer lines with no subject. Used to prevent `--amend` from overwriting
 * the previous commit's subject with a trailer-only draft.
 */
export function isCoAuthorTrailerOnly(message: string): boolean {
  const nonEmpty = message
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0);
  if (nonEmpty.length === 0) return false;
  return nonEmpty.every((line) => CO_AUTHOR_PREFIX_RE.test(line));
}
