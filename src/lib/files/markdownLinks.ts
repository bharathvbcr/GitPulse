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

import { isOfflineMode } from "../net/offlineMode";
import { fetchRemoteImageBlobUrl } from "../net/remoteImage";
import { isOpenableUrl, MAX_URL_LENGTH, resolveRepoFile } from "../terminal/links";
import { describeError } from "../ui/copy/describeFailure";

/** Prefix every rendered id carries in the app's document. */
export const MARKDOWN_ID_PREFIX = "gp-md-";

export type MarkdownLinkAction =
  | { kind: "fragment"; id: string }
  | { kind: "external"; url: string }
  | { kind: "file"; path: string; fragment: string | null }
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
  return { kind: "file", path: resolved.path, fragment };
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

export interface MarkdownClickContext {
  container: ParentNode;
  note: MarkdownNote | null;
  openExternal: (url: string) => Promise<void>;
  openFile: (path: string, fragment: string | null) => void;
  copy: (text: string) => Promise<boolean>;
  /** Says why a click did nothing — silence reads as a click that missed. */
  report: (message: string) => void;
  /** Loads a repository-local media file into a lifecycle-managed `blob:` URL. */
  loadLocalMedia?: (repoPath: string, filePath: string) => Promise<string>;
  /** Revokes a `blob:` URL if the card detached while loading. */
  revokeBlobUrl?: (url: string) => void;
}

/** Duck-typed so it also runs where `Element` is not a global (unit tests). */
function closest(target: EventTarget | null, selector: string): Element | null {
  const candidate = target as { closest?: (s: string) => Element | null } | null;
  return typeof candidate?.closest === "function" ? candidate.closest(selector) : null;
}

/** Withheld pictures: the renderer leaves `src="#"` and the address as data. */
const WITHHELD_IMAGE = "img[data-withheld-src]";
const WITHHELD_MEDIA_CLASS = "gp-md-withheld-media";
const LOCAL_MEDIA_CLASS = "gp-md-local-media";
const MISSING_MEDIA_CLASS = "gp-md-missing-media";
const SUPPORTED_MEDIA_EXTENSIONS = new Set([
  "mp3",
  "wav",
  "m4a",
  "ogg",
  "flac",
  "3gp",
  "webm",
  "mp4",
  "mov",
  "mkv",
  "ogv",
  "m4v",
]);

function mediaExtension(path: string): string | null {
  const clean = path.split(/[?#]/, 1)[0] ?? "";
  const name = clean.slice(clean.lastIndexOf("/") + 1);
  const dot = name.lastIndexOf(".");
  if (dot <= 0 || dot === name.length - 1) return null;
  return name.slice(dot + 1).toLowerCase();
}

function buildMediaPlayer(card: Element, src: string, options: { noReferrer: boolean }): Element | null {
  const owner = card.ownerDocument;
  if (!owner || typeof owner.createElement !== "function") return null;
  // Only a card's own audio/video kind builds a player; anything else
  // (a tampered or foreign card) is refused rather than defaulted.
  const kind = card.getAttribute("data-media-kind");
  if (kind !== "audio" && kind !== "video") return null;
  const player = owner.createElement(kind);
  player.className = "media-embed";
  player.setAttribute("controls", "");
  if (kind === "video") player.setAttribute("playsinline", "");
  if (options.noReferrer) {
    player.setAttribute("referrerpolicy", "no-referrer");
  }
  player.setAttribute("src", src);
  if (kind === "video") {
    const width = card.getAttribute("data-media-width");
    const height = card.getAttribute("data-media-height");
    if (width && /^\d{1,5}$/.test(width)) player.setAttribute("width", width);
    if (height && /^\d{1,5}$/.test(height)) player.setAttribute("height", height);
  }
  const title = card.getAttribute("data-media-title");
  if (title) player.setAttribute("title", title);
  return player;
}

function loadWithheldMedia(card: Element, context?: MarkdownClickContext): void {
  const address = withheldAddress(card.getAttribute("data-withheld-media-src") ?? "");
  if (!address) {
    context?.report("This remote media URL cannot be loaded.");
    return;
  }
  if (isOfflineMode()) {
    context?.report("Waylode is in offline mode — turn off Offline mode in Settings to load remote media.");
    return;
  }
  const player = buildMediaPlayer(card, address, { noReferrer: true });
  if (!player) return;
  card.replaceWith(player);
}

async function loadLocalMedia(card: Element, context: MarkdownClickContext): Promise<void> {
  if (card.getAttribute("data-loading") === "true") return;
  if (!context.note || !context.loadLocalMedia) {
    context.report("Local media can only be played from a repository note.");
    return;
  }
  const filePath = card.getAttribute("data-local-media-path") ?? "";
  if (!filePath) {
    context.report("This local media embed has no valid repository path.");
    return;
  }
  card.setAttribute("data-loading", "true");
  card.setAttribute("aria-busy", "true");
  card.setAttribute("disabled", "");
  try {
    const blobUrl = await context.loadLocalMedia(context.note.repoPath, filePath);
    if (!blobUrl) return;
    if (card.isConnected === false) {
      context.revokeBlobUrl?.(blobUrl);
      return;
    }
    const player = buildMediaPlayer(card, blobUrl, { noReferrer: false });
    if (!player) {
      context.revokeBlobUrl?.(blobUrl);
      return;
    }
    card.replaceWith(player);
  } catch (error: unknown) {
    card.removeAttribute("data-loading");
    card.removeAttribute("aria-busy");
    card.removeAttribute("disabled");
    context.report(`Couldn't load ${filePath}. ${describeError(error, "markdown")}`);
  }
}

/**
 * Repository Markdown is untrusted, and a remote picture is a request the
 * reader never made (a beacon with their IP). The renderer withholds them;
 * a click is the reader asking for this one. Images are fetched through Rust
 * into a local `blob:` URL so the webview CSP never admits `https:` images.
 */
function loadWithheldImage(image: Element, report?: (message: string) => void): void {
  const address = withheldAddress(image.getAttribute("data-withheld-src") ?? "");
  if (!address) return;
  if (isOfflineMode()) {
    report?.("Waylode is in offline mode — turn off Offline mode in Settings to load remote images.");
    return;
  }
  void fetchRemoteImageBlobUrl(address, "markdown")
    .then((blobUrl) => {
      image.setAttribute("referrerpolicy", "no-referrer");
      image.setAttribute("src", blobUrl);
      image.removeAttribute("data-withheld-src");
      image.removeAttribute("role");
      image.removeAttribute("tabindex");
    })
    .catch((error) => {
      report?.(describeError(error, "Couldn't load remote image."));
    });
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

/** Enter or Space on a withheld picture or media card loads it, as a click does. */
export function handleMarkdownKeydown(event: KeyboardEvent, context?: MarkdownClickContext): void {
  if (event.key !== "Enter" && event.key !== " ") return;
  const withheld = closest(event.target, WITHHELD_IMAGE);
  if (withheld) {
    event.preventDefault();
    loadWithheldImage(withheld);
    return;
  }
  const withheldMedia = closest(event.target, `.${WITHHELD_MEDIA_CLASS}`);
  if (withheldMedia) {
    event.preventDefault();
    loadWithheldMedia(withheldMedia, context);
    return;
  }
  const localMedia = closest(event.target, `.${LOCAL_MEDIA_CLASS}`);
  if (localMedia && context) {
    event.preventDefault();
    void loadLocalMedia(localMedia, context);
  }
}

/**
 * Handles a click (or middle click) inside rendered Markdown. Every link is
 * claimed — the webview never follows one — and resolved by
 * {@link resolveMarkdownLink}.
 */
export function handleMarkdownClick(event: MouseEvent, context: MarkdownClickContext): void {
  const withheld = closest(event.target, WITHHELD_IMAGE);
  if (withheld) {
    event.preventDefault();
    loadWithheldImage(withheld, context.report);
    return;
  }
  const withheldMedia = closest(event.target, `.${WITHHELD_MEDIA_CLASS}`);
  if (withheldMedia) {
    event.preventDefault();
    loadWithheldMedia(withheldMedia, context);
    return;
  }
  const localMedia = closest(event.target, `.${LOCAL_MEDIA_CLASS}`);
  if (localMedia) {
    event.preventDefault();
    void loadLocalMedia(localMedia, context);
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
      context.openFile(action.path, action.fragment);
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
 * Prepares rendered Markdown HTML into an inert `DocumentFragment` for direct
 * DOM mounting without serializing and re-parsing HTML:
 *  - namespaces every id with {@link MARKDOWN_ID_PREFIX};
 *  - gives each code block a copy button (the renderer emits plain `<pre>`);
 *  - replaces each picture that was neither embedded nor https with its alt
 *    text, so no path ever resolves against the app's own origin;
 *  - titles each link with where it goes, since the status bar a browser
 *    would show does not exist here.
 *
 * The work happens in an inert `<template>`, where nothing loads or runs.
 */
export function prepareRenderedMarkdownFragment(
  html: string,
  note: MarkdownNote | null,
  doc: Document = document,
): DocumentFragment {
  if (!html) return doc.createDocumentFragment();
  const template = doc.createElement("template");
  template.innerHTML = html;
  const root = template.content;
  const owner = root.ownerDocument;
  namespaceFootnotes(root);
  for (const element of root.querySelectorAll("[id]")) {
    if (!element.id.startsWith(MARKDOWN_ID_PREFIX)) element.id = `${MARKDOWN_ID_PREFIX}${element.id}`;
  }
  for (const element of root.querySelectorAll("[aria-labelledby]")) {
    const raw = element.getAttribute("aria-labelledby");
    if (!raw) continue;
    const prefixed = raw
      .trim()
      .split(/\s+/)
      .map((token) => (token.startsWith(MARKDOWN_ID_PREFIX) ? token : `${MARKDOWN_ID_PREFIX}${token}`))
      .join(" ");
    if (prefixed) element.setAttribute("aria-labelledby", prefixed);
  }
  for (const element of root.querySelectorAll("[for]")) {
    const targetId = element.getAttribute("for");
    if (targetId && !targetId.startsWith(MARKDOWN_ID_PREFIX)) {
      element.setAttribute("for", `${MARKDOWN_ID_PREFIX}${targetId}`);
    }
  }
  for (const block of root.querySelectorAll("pre")) {
    const parent = block.parentNode;
    if (
      !parent ||
      block.parentElement?.classList.contains(CODE_FRAME_CLASS) ||
      block.closest("figure.mermaid-diagram")
    ) {
      continue;
    }
    const frame = owner.createElement("div");
    frame.className = CODE_FRAME_CLASS;
    const language = /\blanguage-([\w+#.-]{1,32})\b/.exec(block.querySelector("code")?.className ?? "")?.[1];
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
  for (const media of root.querySelectorAll("audio, video")) {
    const kind = media.tagName.toLowerCase() === "video" ? "video" : "audio";
    const title = media.getAttribute("title") ?? "";
    const width = media.getAttribute("width") ?? "";
    const height = media.getAttribute("height") ?? "";
    const held = media.getAttribute("data-withheld-src");
    const localAttr = media.getAttribute("data-local-media-src");
    const rawSrc = media.getAttribute("src") ?? "";

    const makeMissing = (label: string, reason: string) => {
      const stand = owner.createElement("span");
      stand.className = MISSING_MEDIA_CLASS;
      stand.setAttribute("role", "note");
      stand.textContent = label;
      stand.setAttribute("title", reason);
      media.replaceWith(stand);
    };

    const makeCard = (
      className: string,
      attrs: Record<string, string>,
      primaryText: string,
      secondaryText: string,
      actionText: string,
      tooltip: string,
      ariaLabel: string,
    ) => {
      const button = owner.createElement("button");
      button.setAttribute("type", "button");
      button.className = className;
      button.setAttribute("data-media-kind", kind);
      for (const [k, v] of Object.entries(attrs)) {
        button.setAttribute(k, v);
      }
      if (kind === "video") {
        if (width && /^\d{1,5}$/.test(width)) button.setAttribute("data-media-width", width);
        if (height && /^\d{1,5}$/.test(height)) button.setAttribute("data-media-height", height);
      }
      if (title) button.setAttribute("data-media-title", title);
      button.setAttribute("title", tooltip);
      button.setAttribute("aria-label", ariaLabel);

      const meta = owner.createElement("span");
      meta.className = "gp-md-media-meta";
      const name = owner.createElement("span");
      name.className = "gp-md-media-name";
      name.textContent = primaryText;
      meta.append(name);
      if (secondaryText) {
        const sub = owner.createElement("span");
        sub.className = "gp-md-media-path";
        sub.textContent = secondaryText;
        meta.append(sub);
      }
      const action = owner.createElement("span");
      action.className = "gp-md-media-action";
      action.textContent = actionText;
      button.append(meta, action);
      media.replaceWith(button);
    };

    const remoteCandidate = held ?? (rawSrc && rawSrc !== "#" ? rawSrc : null);
    const remoteUrl = remoteCandidate === null ? null : withheldAddress(remoteCandidate);
    if (remoteUrl) {
      const host = new URL(remoteUrl).host;
      makeCard(
        WITHHELD_MEDIA_CLASS,
        { "data-withheld-media-src": remoteUrl },
        title || host,
        title ? host : "",
        `Load remote ${kind}`,
        `Remote ${kind} not loaded: ${remoteUrl}. Click to load it.`,
        `Load remote ${kind} from ${host}`,
      );
      continue;
    }

    if (held !== null) {
      makeMissing(
        `Remote ${kind} not loaded`,
        /^http:/i.test(held.trim())
          ? `Not loaded: ${held} is served over plain http.`
          : `Not loaded: ${held} is not a supported https media URL.`,
      );
      continue;
    }

    const localCandidate = (localAttr ?? (rawSrc !== "#" ? rawSrc : "")).trim();
    if (!localCandidate || localCandidate === "#") {
      makeMissing(`Unavailable ${kind}`, `Not loaded: this ${kind} embed has no allowed source.`);
      continue;
    }
    if (SCHEME.test(localCandidate) || localCandidate.startsWith("//") || localCandidate.startsWith("\\")) {
      makeMissing(
        `Unavailable ${kind}`,
        /^http:/i.test(localCandidate)
          ? `Not loaded: ${localCandidate} is served over plain http.`
          : `Not loaded: ${localCandidate} uses an unsupported media source scheme.`,
      );
      continue;
    }
    if (!note) {
      makeMissing(
        `Local ${kind} unavailable`,
        `Not shown: ${localCandidate} is a local ${kind} file, and this text is not a file in the repository.`,
      );
      continue;
    }

    const pathPart = localCandidate.split("#")[0].split("?")[0];
    const decoded = decode(pathPart);
    if (!decoded || decoded.endsWith("/")) {
      makeMissing(`Unavailable ${kind}`, `Not shown: ${localCandidate} is not a valid repository media file path.`);
      continue;
    }
    const folder = note.path.includes("/") ? note.path.slice(0, note.path.lastIndexOf("/")) : "";
    const target = decoded.startsWith("/") ? decoded.slice(1) : folder ? `${folder}/${decoded}` : decoded;
    const resolved = resolveRepoFile(note.repoPath, { path: target, line: null, column: null });
    if (!resolved) {
      makeMissing(
        `Local ${kind} outside repository`,
        `Not shown: ${decoded} is outside this repository — Waylode only loads media inside it.`,
      );
      continue;
    }
    const ext = mediaExtension(resolved.path);
    if (!ext || !SUPPORTED_MEDIA_EXTENSIONS.has(ext)) {
      makeMissing(
        `Unsupported ${kind} format`,
        `Not shown: ${resolved.path} is not a supported audio or video format.`,
      );
      continue;
    }

    const fileName = resolved.path.slice(resolved.path.lastIndexOf("/") + 1) || resolved.path;
    makeCard(
      LOCAL_MEDIA_CLASS,
      { "data-local-media-path": resolved.path },
      fileName,
      resolved.path,
      `Play local ${kind}`,
      `Local ${kind}: ${resolved.path}. Click to play.`,
      `Play local ${kind} ${fileName}`,
    );
  }
  for (const anchor of root.querySelectorAll("a[href]")) {
    if (anchor.hasAttribute("title")) continue;
    const action = resolveMarkdownLink(anchor.getAttribute("href") ?? "", note);
    const title =
      action.kind === "external"
        ? `Open ${action.url} in your browser`
        : action.kind === "file"
          ? `Open ${action.path}`
          : action.kind === "refused"
            ? action.reason
            : "";
    if (title) anchor.setAttribute("title", title);
  }
  return root;
}

/**
 * Prepares rendered Markdown HTML and returns the serialized string.
 * Prefer {@link prepareRenderedMarkdownFragment} when mounting directly into
 * the DOM so the browser only parses the HTML once.
 * Idempotent: preparing prepared HTML changes nothing.
 */
export function prepareRenderedMarkdown(html: string, note: MarkdownNote | null, doc: Document = document): string {
  if (!html) return "";
  const template = doc.createElement("template");
  template.content.append(prepareRenderedMarkdownFragment(html, note, doc));
  return template.innerHTML;
}
