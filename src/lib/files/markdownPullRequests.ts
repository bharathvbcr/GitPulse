// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Pull-request references in rendered Markdown: `#12` becomes a link to the
 * pull request, and a link that already goes to one is marked as such, so both
 * show its card and open in the app.
 *
 * It runs on the inert template `prepareRenderedMarkdown` works in, after the
 * renderer has sanitized the document. The document's text only ever becomes
 * text again (`textContent`, strings given to `replaceWith`), never markup.
 */

import { findPullRequestRefs, MAX_REFS, pullRequestFromUrl, type KnownPullRequests } from "../github/pullRequestRefs";

/** Text that is a link or a control already, or that is quoted exactly. */
const SKIPPED_TAGS = new Set(["a", "button", "code", "kbd", "math", "pre", "samp", "summary", "svg"]);
/** Classes the renderer and the prepare step put on the same kinds of thing. */
const SKIPPED_CLASSES = ["anchor", "math", "gp-md-missing-picture"];

const ELEMENT = 1;
const TEXT = 3;

function isSkipped(element: Element): boolean {
  return (
    SKIPPED_TAGS.has(element.localName) || SKIPPED_CLASSES.some((name) => element.classList.contains(name))
  );
}

/** Marks a link as the pull request it goes to; the card and the in-app click read these. */
function mark(anchor: Element, number: number, known: KnownPullRequests): void {
  anchor.setAttribute("data-tip-pr", String(number));
  anchor.setAttribute("data-tip-pr-repo", known.repoPath);
  // The card needs the last read to list it. A merged one is not listed, and
  // still deserves to say what it is.
  if (!known.urls.has(number) && !anchor.hasAttribute("title")) {
    anchor.setAttribute("title", `Open pull request #${number}`);
  }
}

/**
 * Whether a reference at the edge of its text node runs on from the element
 * beside it: `<code>other/thing</code>#12` is that repository's number.
 */
function joinsNeighbour(node: Node, ref: { start: number; end: number }, length: number): boolean {
  const before = ref.start === 0 ? (node.previousSibling?.textContent ?? "") : "";
  const after = ref.end === length ? (node.nextSibling?.textContent ?? "") : "";
  return /[\w/&#.-]$/.test(before) || /^[\w-]/.test(after);
}

/** Decorates `root` in place. Running it again changes nothing: a reference made here is a link, and links' text is skipped. */
export function decoratePullRequests(root: ParentNode & Node, known: KnownPullRequests | null): void {
  if (!known) return;
  for (const anchor of root.querySelectorAll("a[href]")) {
    const number = pullRequestFromUrl(anchor.getAttribute("href") ?? "", known);
    if (number !== null) mark(anchor, number, known);
  }

  // Collected first: replacing a node while walking would walk the new ones.
  // An explicit stack, because the document chooses how deep it nests.
  const texts: Text[] = [];
  const pending: Node[] = [root];
  for (let node = pending.pop(); node; node = pending.pop()) {
    if (node.nodeType === TEXT) texts.push(node as Text);
    else if (node === root || (node.nodeType === ELEMENT && !isSkipped(node as Element))) {
      const children = node.childNodes;
      for (let index = children.length - 1; index >= 0; index -= 1) pending.push(children[index]);
    }
  }

  let budget = MAX_REFS;
  for (const node of texts) {
    if (budget <= 0) return;
    const text = node.textContent ?? "";
    const parts: (string | Element)[] = [];
    let at = 0;
    for (const ref of findPullRequestRefs(text, known)) {
      if (budget <= 0) break;
      if (!ref.url.startsWith("https://") || joinsNeighbour(node, ref, text.length)) continue;
      const anchor = root.ownerDocument!.createElement("a");
      anchor.className = "gp-pr-ref";
      anchor.setAttribute("href", ref.url);
      anchor.textContent = text.slice(ref.start, ref.end);
      mark(anchor, ref.number, known);
      if (ref.start > at) parts.push(text.slice(at, ref.start));
      parts.push(anchor);
      at = ref.end;
      budget -= 1;
    }
    if (parts.length === 0) continue;
    if (at < text.length) parts.push(text.slice(at));
    node.replaceWith(...parts);
  }
}
