// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What rendered Markdown may do when it is clicked, and the DOM pass that
 * makes a rendered body safe to embed in the app's own document.
 *
 * Rendered Markdown is untrusted repository content placed in the app shell.
 * Two things follow. A plain `<a href>` must never be followed by the
 * webview — it would navigate GitPulse itself away (an `https:` link) or into
 * a dead route (`./docs/a.md`). And the ids the renderer gives headings and
 * footnotes share the document with the app's own ids: a README heading
 * "GitPulse fleet filter" slugs to an id the fleet view looks up.
 *
 * So every click is judged here — the URL rules are the terminal's
 * ({@link isOpenableUrl}, {@link resolveRepoFile}) rather than a second set —
 * and {@link prepareRenderedMarkdown} namespaces the ids before insertion.
 */

import { tipPullRequestOf } from "../dom/tipText";
import type { KnownPullRequests } from "../github/pullRequestRefs";
import { isOpenableUrl, MAX_URL_LENGTH, resolveRepoFile } from "../terminal/links";
import { describeError } from "../ui/copy/describeFailure";
import { decoratePullRequests } from "./markdownPullRequests";

/** Prefix every rendered id carries in the app's document. */
export const MARKDOWN_ID_PREFIX = "gp-md-";

export type MarkdownLinkAction =
  | { kind: "fragment"; id: string }
  | { kind: "external"; url: string }
  | { kind: "file"; path: string; fragment: string | null; line?: number; column?: number | null }
  | { kind: "refused"; reason: string };

/** Where the rendered note lives; `null` for bodies that are not files. */
export interface MarkdownNote {
  /** Absolute repository root. */
  repoPath: string;
  /** Repository-relative POSIX path of the note. */
  path: string;
}

const SCHEME = /^[A-Za-z][A-Za-z0-9+.-]*:/;

const REFUSED_SCHEME =
  "Waylode opens http, https and mailto links, and files inside this repository.";

/**
 * Decides what activating `href` in a rendered note may do.
 *
 * `#` alone is what the renderer leaves where it refused a destination
 * (`javascript:`, `data:`, an unknown scheme), so it reads as refused rather
 * than as a jump to the top. Relative paths resolve against the note's own
 * folder, `/path` against the repository root — GitHub's reading of both —
 * and either is refused if it climbs out of the repository.
 */
export function resolveMarkdownLink(href: string, note: MarkdownNote | null): MarkdownLinkAction {
  const raw = href.trim();
  if (!raw || raw === "#") return { kind: "refused", reason: "This link has no destination Waylode can open." };
  if (raw.length > MAX_URL_LENGTH) return { kind: "refused", reason: "This link is too long to open." };
  if (raw.startsWith("#")) {
    const id = decode(raw.slice(1));
    return id ? { kind: "fragment", id } : { kind: "refused", reason: "This link names no section." };
  }
  if (isOpenableUrl(raw) || isMailto(raw)) return { kind: "external", url: raw };
  if (SCHEME.test(raw) || raw.startsWith("//") || raw.startsWith("\\")) {
    return { kind: "refused", reason: REFUSED_SCHEME };
  }
  if (!note) return { kind: "refused", reason: "A relative link has nothing to resolve against here." };

  const hash = raw.indexOf("#");
  const beforeHash = hash < 0 ? raw : raw.slice(0, hash);
  const fragment = hash < 0 ? null : decode(raw.slice(hash + 1)) || null;
  const pathPart = beforeHash.split("?")[0];
  const decoded = decode(pathPart);
  if (decoded === null) return { kind: "refused", reason: "This link is not a valid path." };
  if (!decoded) {
    // `?query` or `?q#frag` on the note itself.
    return fragment ? { kind: "fragment", id: fragment } : { kind: "refused", reason: "This link names no file." };
  }
  if (decoded.endsWith("/")) return { kind: "refused", reason: `${decoded} is a folder; Waylode opens files.` };

  const folder = note.path.includes("/") ? note.path.slice(0, note.path.lastIndexOf("/")) : "";
  const target = decoded.startsWith("/") ? decoded.slice(1) : folder ? `${folder}/${decoded}` : decoded;
  const resolved = resolveRepoFile(note.repoPath, { path: target, line: null, column: null });
  if (!resolved) {
    return { kind: "refused", reason: `${decoded} is outside this repository — Waylode only opens files inside it.` };
  }
  // `file.rs#L10` names a line, as it does on GitHub, not a section.
  const at = fragment ? parseLineFragment(fragment) : null;
  if (at) return { kind: "file", path: resolved.path, fragment: null, line: at.line, column: at.column };
  return { kind: "file", path: resolved.path, fragment };
}

/** Largest line a link may name; `revealRequests` holds the same bound. */
const MAX_LINK_LINE = 10_000_000;

/**
 * The line a GitHub-style fragment names: `L10`, `L10C3`, and the start of a
 * range (`L10-L20`, `L10C3-L12C5`). The `L` is upper case only, which is
 * what keeps a heading from being read as a line: heading slugs are lower
 * case, so a section called "L10" is `#l10`.
 */
export function parseLineFragment(fragment: string): { line: number; column: number | null } | null {
  const match = /^L(\d{1,8})(?:C(\d{1,8}))?(?:-L?\d{1,8}(?:C\d{1,8})?)?$/.exec(fragment);
  if (!match) return null;
  const line = Number(match[1]);
  if (line < 1 || line > MAX_LINK_LINE) return null;
  const column = match[2] ? Number(match[2]) : null;
  return { line, column: column !== null && column >= 1 ? column : null };
}

function isMailto(url: string): boolean {
  try {
    return new URL(url).protocol === "mailto:";
  } catch {
    return false;
  }
}

/** Percent-decodes, or `null` for a malformed sequence or a NUL. */
function decode(value: string): string | null {
  let decoded: string;
  try {
    decoded = decodeURIComponent(value);
  } catch {
    return null;
  }
  return decoded.includes("\0") ? null : decoded;
}

/** The element a fragment names inside `container`, by its unprefixed id. */
export function findFragmentTarget(container: ParentNode, id: string): Element | null {
  const wanted = `${MARKDOWN_ID_PREFIX}${id}`;
  // A scan rather than `querySelector("#…")`: an id may start with a digit
  // (footnote `1`) or hold characters a selector would have to escape.
  for (const element of container.querySelectorAll("[id]")) {
    if (element.id === wanted) return element;
  }
  return null;
}

export interface MarkdownCheckboxToggleEvent {
  /** 0-based index of the task checkbox in document order. */
  index: number;
  /** Whether the checkbox was checked before this click. */
  checked: boolean;
  /** Trimmed single-line label of the task item, for confirmation prompts. */
  label: string;
}

export interface MarkdownClickContext {
  container: ParentNode;
  note: MarkdownNote | null;
  openExternal: (url: string) => Promise<void>;
  /** `at` is set when the link named a line; `fragment` is then null. */
  openFile: (path: string, fragment: string | null, at?: { line: number; column: number | null }) => void;
  /**
   * Opens a pull request in the app, for a link the prepare step marked as
   * one. Omitted, it opens in the browser like any other link.
   */
  openPullRequest?: (number: number, target: { repoPath: string; url: string }) => void;
  copy: (text: string) => Promise<boolean>;
  /** Says why a click did nothing — silence reads as a click that missed. */
  report: (message: string) => void;
  /** Optional opt-in handler for interactive GFM task checkboxes. */
  onToggleCheckbox?: (event: MarkdownCheckboxToggleEvent) => void;
}

/** Duck-typed so it also runs where `Element` is not a global (unit tests). */
function closest(target: EventTarget | null, selector: string): Element | null {
  const candidate = target as { closest?: (s: string) => Element | null } | null;
  return typeof candidate?.closest === "function" ? candidate.closest(selector) : null;
}

/** Withheld pictures: the renderer leaves `src="#"` and the address as data. */
const WITHHELD_IMAGE = "img[data-withheld-src]";
const INTERACTIVE_CHECKBOX = 'input[type="checkbox"][data-task-index]';
const TASK_CHECKBOX_CLASS = "gp-md-task-checkbox";

function taskItemLabel(checkbox: Element): string {
  const item = checkbox.closest?.("li");
  if (!item) return "";
  const parts: string[] = [];
  for (const child of Array.from(item.childNodes ?? [])) {
    const node = child as { nodeType?: number; tagName?: string; textContent?: string | null };
    if (node.nodeType === 1) {
      const tag = (node.tagName ?? "").toUpperCase();
      if (tag === "UL" || tag === "OL" || tag === "INPUT") continue;
    }
    const text = node.textContent ?? "";
    if (text) parts.push(text);
  }
  const singleLine = parts.join(" ").replace(/\s+/g, " ").trim();
  return singleLine.length > 120 ? `${singleLine.slice(0, 117)}…` : singleLine;
}

/**
 * Lets the reader click the task checkboxes under `root`, which every other
 * Markdown surface shows disabled. Each is numbered in document order, the
 * index {@link handleMarkdownClick} reports. Returns what undoes it.
 */
export function enableTaskCheckboxes(root: ParentNode): () => void {
  const boxes = Array.from(root.querySelectorAll('input[type="checkbox"]'));
  boxes.forEach((box, index) => {
    box.removeAttribute("disabled");
    box.classList.add(TASK_CHECKBOX_CLASS);
    box.setAttribute("data-task-index", String(index));
    box.setAttribute("data-task-checked", String(box.hasAttribute("checked")));
    box.setAttribute("aria-label", taskItemLabel(box) || `Checklist item ${index + 1}`);
  });
  return () => {
    for (const box of boxes) {
      box.setAttribute("disabled", "");
      box.classList.remove(TASK_CHECKBOX_CLASS);
      for (const name of ["data-task-index", "data-task-checked", "aria-label"]) box.removeAttribute(name);
    }
  };
}

/**
 * Repository Markdown is untrusted, and a remote picture is a request the
 * reader never made (a beacon with their IP). The renderer withholds them;
 * a click is the reader asking for this one. Only network addresses load.
 */
function loadWithheldImage(image: Element): void {
  const address = withheldAddress(image.getAttribute("data-withheld-src") ?? "");
  if (!address) return;
  image.setAttribute("referrerpolicy", "no-referrer");
  image.setAttribute("src", address);
  image.removeAttribute("data-withheld-src");
  image.removeAttribute("role");
  image.removeAttribute("tabindex");
}

/**
 * The address a withheld picture may load from, or null. Only https reaches
 * the network. A scheme-relative address would resolve against the app's own
 * scheme, so it is read as https; plain http is not loaded, as the renderer
 * never lets an http picture through either. What reaches `src` is the
 * parsed URL, never the attribute's text: text that does not parse is not an
 * address, whatever it starts with.
 */
function withheldAddress(raw: string): string | null {
  const trimmed = raw.trim();
  const address = trimmed.startsWith("//") ? `https:${trimmed}` : trimmed;
  if (!/^https:\/\/[^/]/i.test(address)) return null;
  try {
    const url = new URL(address);
    return url.protocol === "https:" ? url.href : null;
  } catch {
    return null;
  }
}

/** Enter or Space on a withheld picture loads it, as a click does. */
export function handleMarkdownKeydown(event: KeyboardEvent): void {
  if (event.key !== "Enter" && event.key !== " ") return;
  const withheld = closest(event.target, WITHHELD_IMAGE);
  if (!withheld) return;
  event.preventDefault();
  loadWithheldImage(withheld);
}

/**
 * Handles a click (or middle click) inside rendered Markdown. Every link is
 * claimed — the webview never follows one — and resolved by
 * {@link resolveMarkdownLink}.
 */
export function handleMarkdownClick(event: MouseEvent, context: MarkdownClickContext): void {
  if (context.onToggleCheckbox) {
    const checkbox = closest(event.target, INTERACTIVE_CHECKBOX);
    if (checkbox) {
      event.preventDefault();
      const rawIndex = checkbox.getAttribute("data-task-index");
      const index = rawIndex === null ? Number.NaN : Number.parseInt(rawIndex, 10);
      if (Number.isInteger(index) && index >= 0) {
        const checked = checkbox.getAttribute("data-task-checked") === "true";
        context.onToggleCheckbox({
          index,
          checked,
          label: taskItemLabel(checkbox),
        });
      }
      return;
    }
  }
  const withheld = closest(event.target, WITHHELD_IMAGE);
  if (withheld) {
    event.preventDefault();
    loadWithheldImage(withheld);
    return;
  }
  const copyButton = closest(event.target, `.${COPY_CLASS}`);
  if (copyButton) {
    event.preventDefault();
    void copyCode(copyButton, context);
    return;
  }
  const anchor = closest(event.target, "a[href]");
  if (!anchor) return;
  event.preventDefault();
  // A modified or middle click asks for the browser, as it does in one.
  const plain = !event.button && !event.metaKey && !event.ctrlKey;
  const pullRequest = plain && context.openPullRequest ? tipPullRequestOf(anchor) : null;
  if (pullRequest) {
    context.openPullRequest?.(pullRequest.number, {
      repoPath: pullRequest.repoPath,
      url: anchor.getAttribute("href") ?? "",
    });
    return;
  }
  const action = resolveMarkdownLink(anchor.getAttribute("href") ?? "", context.note);
  switch (action.kind) {
    case "fragment": {
      const target = findFragmentTarget(context.container, action.id);
      if (target) target.scrollIntoView({ behavior: "smooth", block: "start" });
      else context.report(`This document has no section "${action.id}".`);
      return;
    }
    case "external":
      void context.openExternal(action.url).catch((error: unknown) => {
        context.report(`Couldn't open ${action.url}. ${describeError(error, "markdown")}`);
      });
      return;
    case "file":
      if (action.line !== undefined) {
        context.openFile(action.path, null, { line: action.line, column: action.column ?? null });
      } else {
        context.openFile(action.path, action.fragment);
      }
      return;
    case "refused":
      context.report(action.reason);
  }
}

const COPY_CLASS = "gp-md-copy";
const CODE_FRAME_CLASS = "gp-md-code";
const COPY_RESET_MS = 1800;

async function copyCode(button: Element, context: MarkdownClickContext): Promise<void> {
  const block = button.parentElement?.querySelector("pre");
  const text = block?.textContent ?? "";
  if (!text) return;
  if (!(await context.copy(text))) {
    context.report("Couldn't copy to clipboard");
    return;
  }
  if (!button.isConnected) return;
  button.textContent = "Copied";
  button.setAttribute("data-copied", "");
  setTimeout(() => {
    button.textContent = "Copy";
    button.removeAttribute("data-copied");
  }, COPY_RESET_MS);
}

/** Prefix of a footnote definition's id: heading slugs never contain a colon. */
const FOOTNOTE_ID_PREFIX = "fn:";

/**
 * Gives footnote definitions an id no heading can have. The renderer writes
 * a definition's id as its raw label while headings get slugs from one table
 * the footnotes bypass, so `[^note]` beside a heading "Note" produced two
 * elements with id `note` and a footnote link that jumped to the heading.
 * Links to a definition are rewritten with it. Idempotent: a definition
 * already namespaced (or already prefixed for the document) is left alone.
 */
function namespaceFootnotes(root: ParentNode): void {
  const renamed = new Set<string>();
  for (const definition of root.querySelectorAll(".footnote-definition[id]")) {
    if (definition.id.startsWith(MARKDOWN_ID_PREFIX) || definition.id.startsWith(FOOTNOTE_ID_PREFIX)) continue;
    renamed.add(definition.id);
    definition.id = `${FOOTNOTE_ID_PREFIX}${definition.id}`;
  }
  if (renamed.size === 0) return;
  for (const anchor of root.querySelectorAll('a[href^="#"]')) {
    let target: string;
    try {
      target = decodeURIComponent((anchor.getAttribute("href") ?? "").slice(1));
    } catch {
      continue;
    }
    if (renamed.has(target)) anchor.setAttribute("href", `#${encodeURIComponent(FOOTNOTE_ID_PREFIX + target)}`);
  }
}

/**
 * Prepares rendered Markdown HTML for the app's document, before it is
 * inserted — so an unprefixed id never exists there, not even for a frame:
 *  - namespaces every id with {@link MARKDOWN_ID_PREFIX};
 *  - gives each code block a copy button (the renderer emits plain `<pre>`);
 *  - replaces each picture that was neither embedded nor https with its alt
 *    text, so no path ever resolves against the app's own origin;
 *  - links the pull requests its text names, when the caller says which
 *    repository it speaks about (`markdownPullRequests.ts`);
 *  - titles each link with where it goes, since the status bar a browser
 *    would show does not exist here.
 *
 * The work happens in an inert `<template>`, where nothing loads or runs.
 * Idempotent: preparing prepared HTML changes nothing.
 */
export function prepareRenderedMarkdown(
  html: string,
  note: MarkdownNote | null,
  pullRequests: KnownPullRequests | null = null,
  doc: Document = document,
): string {
  if (!html) return "";
  const template = doc.createElement("template");
  template.innerHTML = html;
  const root = template.content;
  const owner = root.ownerDocument;
  namespaceFootnotes(root);
  for (const element of root.querySelectorAll("[id]")) {
    if (!element.id.startsWith(MARKDOWN_ID_PREFIX)) element.id = `${MARKDOWN_ID_PREFIX}${element.id}`;
  }
  for (const block of root.querySelectorAll("pre")) {
    const parent = block.parentNode;
    if (!parent || block.parentElement?.classList.contains(CODE_FRAME_CLASS)) continue;
    const frame = owner.createElement("div");
    frame.className = CODE_FRAME_CLASS;
    // The whole word: `\b` after it would read a `c++` or `c#` fence as `c`.
    const language = /\blanguage-([\w+#.-]{1,32})(?![\w+#.-])/.exec(block.querySelector("code")?.className ?? "")?.[1];
    if (language) frame.setAttribute("data-language", language);
    const button = owner.createElement("button");
    button.setAttribute("type", "button");
    button.className = COPY_CLASS;
    button.textContent = "Copy";
    button.setAttribute("aria-label", "Copy code");
    parent.insertBefore(frame, block);
    frame.append(button, block);
  }
  for (const picture of root.querySelectorAll("img")) {
    const held = picture.getAttribute("data-withheld-src");
    const heldAddress = held === null ? null : withheldAddress(held);
    if (heldAddress) {
      // A remote picture the renderer withheld stays in place as a control:
      // the reader loads it by clicking it (or Enter/Space).
      picture.classList.add("gp-md-withheld-picture");
      picture.setAttribute("role", "button");
      picture.setAttribute("tabindex", "0");
      picture.setAttribute("title", `Remote picture not loaded: ${heldAddress}. Click to load it.`);
      continue;
    }
    const src = held ?? picture.getAttribute("src") ?? "";
    if (held === null && /^(?:data:image\/|https:)/i.test(src)) continue;
    // The renderer leaves a picture it did not embed with its source path.
    // In the webview that path resolves against the APP's origin — a broken
    // icon at best, one of GitPulse's own assets at worst — so it is replaced
    // by its alt text and the reasons it may not have loaded. Which reason
    // applied is not reported by the renderer, so none is singled out.
    const stand = owner.createElement("span");
    stand.className = "gp-md-missing-picture";
    stand.textContent = picture.getAttribute("alt") || "Picture";
    stand.setAttribute(
      "title",
      /^http:/i.test(src)
        ? `Not loaded: ${src} is served over plain http.`
        : note
          ? `Not shown: ${src} is not a readable picture inside this repository, or is over the size limit.`
          : `Not shown: ${src} is a local picture, and this text is not a file in the repository.`,
    );
    picture.replaceWith(stand);
  }
  decoratePullRequests(root, pullRequests);
  for (const anchor of root.querySelectorAll("a[href]")) {
    // A pull request has its card, and a click on it does not leave the app.
    if (anchor.hasAttribute("title") || anchor.hasAttribute("data-tip-pr")) continue;
    const action = resolveMarkdownLink(anchor.getAttribute("href") ?? "", note);
    const title =
      action.kind === "external"
        ? `Open ${action.url} in your browser`
        : action.kind === "file"
          ? action.line !== undefined
            ? `Open ${action.path} at line ${action.line}`
            : `Open ${action.path}`
          : action.kind === "refused"
            ? action.reason
            : "";
    if (title) anchor.setAttribute("title", title);
  }
  return template.innerHTML;
}
