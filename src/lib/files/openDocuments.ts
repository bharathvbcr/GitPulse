// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * One owner of an open file's state.
 *
 * The Code page and a terminal file split both show files, and both used to
 * load them, keep drafts for them and save them on their own. A file open in
 * both held two drafts that could diverge and be saved over each other. A
 * document is keyed by (checkout root, path); it holds the text last read from
 * disk and at most one draft, and every host reads and writes through here.
 * The hosts keep only what is theirs: which file is on screen, tabs, layout.
 *
 * Lifetime: a document exists while some host holds (shows) it or it carries a
 * draft; a host that merely has it open claims it (see `claimDocuments`).
 * A draft is process-lifetime on purpose (it survives a view remount, never a
 * quit: `editorTabPersist` keeps only which files were open); a document with
 * neither a holder nor a draft is dropped, so closing a file frees its text.
 *
 * The save lifecycle is the one `editorFileSaveQueue` already serialises per
 * (checkout, path): the host call, the draft's completion, and the conflict a
 * refusal raises all happen here, once.
 */

import { writable, type Readable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { identityKey, isCaseInsensitiveFs } from "../repos/paths";
import { formatError } from "../ui/formatError";
import type { Guarded } from "../stores/harnessStore";
import { recordEditorDrafts } from "./editorDraftRegistry";
import { getFolderFileBlob, isExplorerBrowseFolder, isWritableBrowseFolder } from "./explorerFolder";
import { readFileWriteError, saveBase, UnbasedDraft } from "./fileWrite";
import { editorFileSaveQueue, fileSaveKey } from "./serialSave";
import type { ChangeKind, RepoChange } from "../repos/events";
import type { FileBlob, SavedFile } from "./types";

/** Unsaved editor content for one document. */
export interface DocumentDraft {
  content: string;
  /**
   * File content against which this draft first became dirty. Kept for the
   * life of the draft: a file that changes on disk afterwards must not
   * quietly become the draft's new baseline.
   */
  sourceContent: string;
  /**
   * The disk version (`FileBlob.disk_base`) this draft was made from, sent
   * with the save so the backend refuses it when the file has moved on. Null
   * when the blob carried none: such a draft is refused on save (the editor
   * shows the conflict banner) and is written only by an explicit, confirmed
   * Overwrite.
   */
  base: string | null;
}

/** The disk version a refused save saw; null when the draft had none to judge by. */
export interface DocumentConflict {
  actual: string | null;
}

export interface OpenDocument {
  readonly repo: string;
  /** Normalized (see `normalizeDocumentPath`). */
  readonly path: string;
  /**
   * What was last read from, or written to, disk. Null until a read lands, and
   * after a failed one unless a draft is on it: the editor stays for that.
   */
  readonly blob: FileBlob | null;
  readonly loading: boolean;
  readonly error: string | null;
  readonly draft: DocumentDraft | null;
  /** Set by a refused save; belongs to the draft it refused and goes with it. */
  readonly refusal: DocumentConflict | null;
  /** True when loaded from a non-git browse folder nobody allowed editing in; edits and saves are refused. */
  readonly readOnly: boolean;
  /**
   * True when it is a file of a plain folder. It stays so after the Explorer
   * has left the folder, so a draft kept from there is never sent down the
   * repository's save path.
   */
  readonly folder: boolean;
}

export type DocumentLoad =
  | { status: "loaded"; blob: FileBlob }
  | { status: "failed"; error: string }
  /** A newer read, or the document's unloading, took over before this one landed. */
  | { status: "superseded" };

export interface LoadDocumentOptions {
  force?: boolean;
  remount?: boolean;
  /** Explicitly route reads through `cmd_get_folder_file_blob`. */
  folderMode?: boolean;
  /** Request an optional digest from `cmd_get_folder_file_blob` when in folder mode. */
  withDigest?: boolean;
}

export interface SaveOptions {
  /**
   * Undefined saves against the draft's own base (or, with no draft, the blob
   * on hand); a string saves against that version, which is how Overwrite
   * names the one it already saw; null is an unconditional write.
   */
  overrideBase?: string | null;
  /** The user's choice to keep the buffer: byte-exact even over a file the editor could not round-trip. */
  overwrite?: boolean;
  /** Explicitly mark the save as targeting a read-only browse folder (always refused). */
  folderMode?: boolean;
  /** Runs inside the save queue just before the write; throwing refuses the save. */
  beforeWrite?: () => void;
  /** Runs inside the save queue once the draft is completed, so it is ordered with the write. */
  afterSave?: () => Promise<void>;
}

/**
 * Only what is provably the same file: empty and `.` segments go ("./a//b" is
 * "a/b"). `..` is left alone (resolving it needs the tree) and nothing is
 * case-folded, so two names the host might treat as different stay two.
 */
export function normalizeDocumentPath(path: string): string {
  return path
    .split("/")
    .filter((segment) => segment !== "" && segment !== ".")
    .join("/");
}

/** The key a document is stored under; the save queue's own key for it. */
export function documentKey(repo: string, path: string): string {
  return fileSaveKey(repo, normalizeDocumentPath(path));
}

const state = writable<ReadonlyMap<string, OpenDocument>>(new Map());
let documents: ReadonlyMap<string, OpenDocument> = new Map();
const holders = new Map<string, Set<string>>();
const claims = new Map<string, { claimant: string; keys: Set<string> }>();
/** The read whose answer a document will take; an older one is stale. */
const latestRead = new Map<string, number>();
const inflight = new Map<string, Promise<DocumentLoad>>();
let readTokens = 0;

/** Every open document, replaced (never mutated) on each change. */
export const openDocuments: Readable<ReadonlyMap<string, OpenDocument>> = { subscribe: state.subscribe };

export function documentIn(
  map: ReadonlyMap<string, OpenDocument>,
  repo: string | null | undefined,
  path: string | null | undefined,
): OpenDocument | undefined {
  return repo && path ? map.get(documentKey(repo, path)) : undefined;
}

export function getDocument(repo: string, path: string): OpenDocument | undefined {
  return documents.get(documentKey(repo, path));
}

function commit(next: Map<string, OpenDocument>): void {
  documents = next;
  state.set(next);
}

/** The app-close guard reads one owner for editor drafts: this module. */
function publishDrafts(repo: string): void {
  const paths: string[] = [];
  for (const doc of documents.values()) {
    if (doc.repo === repo && doc.draft) paths.push(doc.path);
  }
  recordEditorDrafts(repo, paths, "documents");
}

function emptyDocument(repo: string, path: string): OpenDocument {
  return {
    repo,
    path,
    blob: null,
    loading: false,
    error: null,
    draft: null,
    refusal: null,
    readOnly: isExplorerBrowseFolder(repo) && !isWritableBrowseFolder(repo),
    folder: isExplorerBrowseFolder(repo),
  };
}

/** True when `repo`/`path` is in read-only folder-browse mode and writes must be refused. */
export function isDocumentReadOnly(
  repo: string | null | undefined,
  path?: string | null,
): boolean {
  if (!repo) return false;
  if (isExplorerBrowseFolder(repo) && !isWritableBrowseFolder(repo)) return true;
  if (path) return getDocument(repo, path)?.readOnly ?? false;
  return false;
}

/** Creates the document if need be, then applies `change`. */
function patch(repo: string, path: string, change: (doc: OpenDocument) => OpenDocument): void {
  const key = documentKey(repo, path);
  const doc = documents.get(key) ?? emptyDocument(repo, normalizeDocumentPath(path));
  const next = change(doc);
  if (next === doc && documents.has(key)) return;
  commit(new Map(documents).set(key, next));
  if (next.draft !== doc.draft) publishDrafts(repo);
}

/** Drops a document nothing shows and nothing owes work to. */
function settle(repo: string, path: string): void {
  const key = documentKey(repo, path);
  const doc = documents.get(key);
  if (!doc || doc.draft || (holders.get(key)?.size ?? 0) > 0) return;
  const next = new Map(documents);
  next.delete(key);
  latestRead.delete(key);
  inflight.delete(key);
  commit(next);
}

/**
 * `holder` shows this document. Returns the release. One hold per holder per
 * document: a second hold under the same name is the same hold.
 */
export function holdDocument(repo: string, path: string, holder: string): () => void {
  const key = documentKey(repo, path);
  const set = holders.get(key) ?? new Set<string>();
  set.add(holder);
  holders.set(key, set);
  patch(repo, path, (doc) => doc);
  let released = false;
  return () => {
    if (released) return;
    released = true;
    const current = holders.get(key);
    current?.delete(holder);
    if (current && current.size === 0) holders.delete(key);
    settle(repo, path);
  };
}

/**
 * `claimant` has these files open in `repo` whether or not it is showing them
 * (the Code page's tabs, which persist across its remounts and restarts).
 * Replaces that claimant's earlier claim on the repository. A claim keeps no
 * text loaded; it only tells another host closing the file that a draft on it
 * is not that host's alone to discard.
 */
export function claimDocuments(repo: string, claimant: string, paths: readonly string[]): void {
  const id = `${claimant}\0${repo}`;
  if (paths.length === 0) claims.delete(id);
  else claims.set(id, { claimant, keys: new Set(paths.map((path) => documentKey(repo, path))) });
}

/** True when a host other than `holder` shows this document, or has it open. */
export function isHeldElsewhere(repo: string, path: string, holder: string): boolean {
  const key = documentKey(repo, path);
  for (const other of holders.get(key) ?? []) {
    if (other !== holder) return true;
  }
  for (const claim of claims.values()) {
    if (claim.claimant !== holder && claim.keys.has(key)) return true;
  }
  return false;
}

/**
 * Reads the file from disk into its document. Unforced, a loaded document is
 * answered as it stands and a read already in flight is joined. Forced, a new
 * read starts and the old blob stays on screen until it lands, so a viewer
 * keeps its scroll and selection; `remount` blanks it first for a reload that
 * must close the editor on the disk version.
 */
export function loadDocument(
  repo: string,
  path: string,
  options: LoadDocumentOptions = {},
): Promise<DocumentLoad> {
  const target = normalizeDocumentPath(path);
  const key = documentKey(repo, target);
  const useFolderMode = options.folderMode ?? isExplorerBrowseFolder(repo);
  const readOnly = useFolderMode && !isWritableBrowseFolder(repo);
  if (!options.force) {
    const doc = documents.get(key);
    if (doc?.blob && !doc.loading && !doc.error && doc.folder === useFolderMode && doc.readOnly === readOnly) {
      return Promise.resolve({ status: "loaded", blob: doc.blob });
    }
    const pending = inflight.get(key);
    if (pending) return pending;
  }
  const token = ++readTokens;
  latestRead.set(key, token);
  patch(repo, target, (doc) => ({
    ...doc,
    loading: true,
    // With a draft the last failure stays said until a read succeeds.
    error: doc.draft ? doc.error : null,
    // Text read without a digest has no base to save against: it stays
    // read-only until the read that brings one lands.
    readOnly: readOnly || (useFolderMode && doc.readOnly),
    folder: useFolderMode,
    blob: options.remount ? null : doc.blob,
  }));
  const answer = async (): Promise<DocumentLoad> => {
    try {
      const blob = useFolderMode
        ? await getFolderFileBlob(repo, target, options.withDigest ?? (readOnly ? undefined : true))
        : await invoke<FileBlob>("cmd_get_file_blob", {
            repoPath: repo,
            filePath: target,
            commitId: null,
          });
      if (latestRead.get(key) !== token) return { status: "superseded" };
      patch(repo, target, (doc) => ({
        ...doc,
        blob,
        loading: false,
        error: null,
        readOnly,
        // Kept only while the file was away: text undone to the original is no draft.
        ...(doc.draft && doc.draft.content === doc.draft.sourceContent ? { draft: null, refusal: null } : {}),
      }));
      return { status: "loaded", blob };
    } catch (err: unknown) {
      if (latestRead.get(key) !== token) return { status: "superseded" };
      const error = formatError(err);
      patch(repo, target, (doc) => ({
        ...doc,
        // A draft is not reachable without an editor, and an editor needs a
        // blob: the last one stays, and `error` says it is no longer the file.
        blob: doc.draft ? doc.blob : null,
        loading: false,
        error,
        readOnly,
      }));
      return { status: "failed", error };
    }
  };
  const read: Promise<DocumentLoad> = answer().finally(() => {
    if (inflight.get(key) === read) inflight.delete(key);
  });
  inflight.set(key, read);
  return read;
}

/** Kinds that can rewrite files the change does not name, so they filter nothing. */
const UNNAMED_CONTENT_KINDS: ReadonlySet<ChangeKind> = new Set(["index", "ignore", "unknown"]);

/**
 * The paths a change limits a reload to, or null when it limits nothing. An
 * entry may be a directory: off macOS the watcher names top-level entries only.
 */
function namedPaths(change: RepoChange | null): string[] | null {
  if (!change || change.paths_truncated || change.paths.length === 0) return null;
  if (change.kinds.some((kind) => UNNAMED_CONTENT_KINDS.has(kind))) return null;
  return change.paths.map(normalizeDocumentPath);
}

const refreshing = new Map<string, { again: boolean; done: Promise<void> }>();

/**
 * One read at a time per document and at most one more owed: a burst of
 * changes costs the running read plus one that began after the last of them.
 * It waits for a host's own read, whose caller acts on the answer, and for a
 * save of the file, whose write it would otherwise read as someone else's.
 */
function refreshInPlace(repo: string, path: string): Promise<void> {
  const key = documentKey(repo, path);
  const running = refreshing.get(key);
  if (running) {
    running.again = true;
    return running.done;
  }
  const job = { again: true, done: Promise.resolve() };
  refreshing.set(key, job);
  job.done = (async () => {
    try {
      while (job.again) {
        job.again = false;
        await inflight.get(key);
        await editorFileSaveQueue.whenIdle(key);
        if ((holders.get(key)?.size ?? 0) === 0) return;
        await loadDocument(repo, path, { force: true });
      }
    } finally {
      if (refreshing.get(key) === job) refreshing.delete(key);
    }
  })();
  return job.done;
}

/**
 * Reads the shown documents of `repo` again after its files changed outside
 * the editor, in place: a draft is kept, and one made from another version
 * raises the conflict. A document no host shows is read when it is opened, and
 * a browsed folder is not watched.
 */
export async function refreshHeldDocuments(repo: string, change: RepoChange | null): Promise<void> {
  const named = namedPaths(change);
  const reads: Promise<void>[] = [];
  for (const [key, doc] of documents) {
    if (doc.repo !== repo || doc.readOnly || (holders.get(key)?.size ?? 0) === 0) continue;
    if (named && !named.some((entry) => doc.path === entry || doc.path.startsWith(`${entry}/`))) continue;
    reads.push(refreshInPlace(doc.repo, doc.path));
  }
  await Promise.all(reads);
}

/**
 * The editor's latest input. Only the first dirtying keystroke fixes the
 * baseline and the base: later ones arrive carrying whatever blob is loaded
 * now, which after an external change is not the version this draft was made
 * from. Input that equals the baseline is not a draft, unless the file can no
 * longer be read: then the draft is all that holds the editor on screen.
 */
export function editDocument(repo: string, path: string, content: string, sourceContent: string): void {
  if (isDocumentReadOnly(repo, path)) return;
  patch(repo, path, (doc) => {
    if (doc.readOnly) return doc;
    const existing = doc.draft;
    const source = existing ? existing.sourceContent : sourceContent;
    if (content === source && !doc.error) {
      return doc.draft === null && doc.refusal === null ? doc : { ...doc, draft: null, refusal: null };
    }
    // A refusal belongs to the draft it refused; a new draft starts clean.
    return {
      ...doc,
      draft: { content, sourceContent: source, base: existing ? existing.base : doc.blob?.disk_base ?? null },
      refusal: existing ? doc.refusal : null,
    };
  });
  settle(repo, path);
}

/** Called only after the user explicitly confirms discarding this draft. */
export function discardDraft(repo: string, path: string): void {
  patch(repo, path, (doc) => (doc.draft === null && doc.refusal === null ? doc : { ...doc, draft: null, refusal: null }));
  settle(repo, path);
}

export function hasDraft(repo: string, path: string): boolean {
  return getDocument(repo, path)?.draft != null;
}

/** Every path in `repo` that carries a draft. */
export function draftPaths(repo: string): string[] {
  const paths: string[] = [];
  for (const doc of documents.values()) {
    if (doc.repo === repo && doc.draft) paths.push(doc.path);
  }
  return paths.sort();
}

/**
 * Set while the draft was made from a version that is no longer on disk: a
 * save was refused, or the blob that reloaded carries a different base than
 * the draft. `actual` is the version Overwrite saves over. Tokens are compared,
 * never text, so a CRLF flip or a same-size rewrite counts and a touch does not.
 */
export function documentConflict(doc: OpenDocument | undefined): DocumentConflict | null {
  if (!doc?.draft) return null;
  if (doc.refusal) return doc.refusal;
  const diskBase = doc.blob?.disk_base;
  return doc.draft.base !== null && diskBase != null && diskBase !== doc.draft.base
    ? { actual: diskBase }
    : null;
}

/**
 * A successful write is the only thing allowed to clear dirty state. Input can
 * race a slow write, so a draft that has moved past what was saved stays
 * dirty; it is then re-based onto the saved text and version, because the disk
 * now holds what it saved and the next save is judged against that.
 */
function completeSave(repo: string, path: string, savedContent: string, savedBase: string): void {
  const key = documentKey(repo, path);
  const shown = documents.get(key);
  // A read still in flight may hold the text from before this write.
  const overtaken = shown?.blob != null && shown.loading;
  if (overtaken) latestRead.set(key, ++readTokens);
  patch(repo, path, (doc) => {
    const draft = doc.draft;
    const kept = draft && draft.content !== savedContent
      ? { ...draft, sourceContent: savedContent, base: savedBase }
      : null;
    // The blob now is what was written, so its base is the saved one: left
    // stale it would read as an external change to the next keystroke.
    const blob = doc.blob ? { ...doc.blob, text: savedContent, disk_base: savedBase } : null;
    return { ...doc, draft: kept, blob, error: null, refusal: null, ...(overtaken ? { loading: false } : {}) };
  });
  settle(repo, path);
}

/**
 * Saves `content` through the per-file queue. A `changed_on_disk` refusal
 * keeps the draft, records the disk version it saw (the Overwrite base) and
 * reads the file again so a comparison shows what is there now; a draft with
 * no recorded version is refused the same way, with nothing to name. The
 * error is rethrown either way so an editor stays in edit mode.
 */
export async function saveDocument(
  repo: string,
  path: string,
  content: string,
  options: SaveOptions = {},
): Promise<void> {
  const target = normalizeDocumentPath(path);
  if (!repo || !target) throw new Error("No active file to save");
  if (options.folderMode || isDocumentReadOnly(repo, target)) {
    throw new Error("Cannot save files in read-only folder browse mode");
  }
  const inFolder = getDocument(repo, target)?.folder ?? isExplorerBrowseFolder(repo);
  try {
    await editorFileSaveQueue.run(fileSaveKey(repo, target), async () => {
      options.beforeWrite?.();
      const doc = documents.get(documentKey(repo, target));
      const judged = saveBase(doc?.draft ?? undefined, doc?.blob?.disk_base ?? null, options.overrideBase);
      if (judged === "unbased") throw new UnbasedDraft(target);
      // One or the other, never one after the other: a refusal by either is final.
      const saved = inFolder
        ? {
            output: await invoke<SavedFile>("cmd_write_folder_file", {
              folderPath: repo,
              filePath: target,
              content,
              expectedBase: judged.base,
              // Sent only for Overwrite, so an ordinary save's payload is unchanged.
              ...(options.overwrite ? { overwrite: true } : {}),
            }),
          }
        : await invoke<Guarded<SavedFile>>("cmd_write_file_content", {
            repoPath: repo,
            filePath: target,
            content,
            expectedBase: judged.base,
            ...(options.overwrite ? { overwrite: true } : {}),
          });
      completeSave(repo, target, content, saved.output.disk_base);
      await options.afterSave?.();
    });
  } catch (err: unknown) {
    const typed = readFileWriteError(err);
    if (typed?.code === "changed_on_disk") {
      refuse(repo, target, typed.actual);
      void loadDocument(repo, target, { force: true });
    } else if (err instanceof UnbasedDraft) {
      refuse(repo, target, null);
    }
    throw err;
  }
}

function refuse(repo: string, path: string, actual: string | null): void {
  patch(repo, path, (doc) => (doc.draft ? { ...doc, refusal: { actual } } : doc));
}

/** True when a document other than `source` has a draft under a name the disk would take for `target`. */
function hasOtherDraft(repo: string, target: string, source: string): boolean {
  const options = { caseInsensitive: isCaseInsensitiveFs() };
  const name = identityKey(target, options);
  return draftPaths(repo).some((path) => path !== source && identityKey(path, options) === name);
}

/**
 * Writes the draft of `path`, which can no longer be read, to `as`. The write
 * asks for a file that is not there, so nothing that exists is replaced. A
 * draft that did not move on while it was written is done with.
 */
export async function saveDraftAsNewFile(repo: string, path: string, as: string): Promise<string> {
  const source = normalizeDocumentPath(path);
  const target = normalizeDocumentPath(as);
  const doc = getDocument(repo, source);
  const draft = doc?.draft;
  if (!draft) throw new Error("There is no unsaved text to save");
  if (!target) throw new Error("A file name is needed");
  // Dropping the leading "/" would write somewhere the name does not say.
  if (/^(?:[\\/~]|[A-Za-z]:)/.test(as)) {
    throw new Error(`Use a path inside this checkout, not ${as}. Nothing was written.`);
  }
  if (isDocumentReadOnly(repo, target)) throw new Error("Cannot save files in read-only folder browse mode");
  if (doc.folder) throw new Error("New files can't be made in a folder outside Git. Copy the text instead.");
  // The editor hands back LF, in the draft and its baseline alike; the kept
  // blob says what the file had. A mixed one is written as it stands, as
  // Overwrite writes it.
  const content = doc.blob?.eol === "crlf" ? draft.content.replace(/\r?\n/g, "\r\n") : draft.content;
  try {
    await editorFileSaveQueue.run(fileSaveKey(repo, target), async () => {
      if (hasOtherDraft(repo, target, source)) {
        throw new Error(`${target} has unsaved text of its own. Nothing was written; choose another name.`);
      }
      const saved = await invoke<Guarded<SavedFile>>("cmd_write_file_content", {
        repoPath: repo,
        filePath: target,
        content,
        expectedBase: "absent",
      });
      const unchanged = getDocument(repo, source)?.draft?.content === draft.content;
      // The baseline is what the editor hands back, not the bytes written.
      if (target === source) completeSave(repo, source, draft.content, saved.output.disk_base);
      else if (unchanged) discardDraft(repo, source);
    });
  } catch (err: unknown) {
    if (readFileWriteError(err)?.code !== "changed_on_disk") throw err;
    // It is there again: read it, so a draft on it is compared with what is there.
    if (target === source) void loadDocument(repo, source, { force: true });
    throw new Error(`${target} already exists. Nothing was written; choose another name.`);
  }
  return target;
}

/** Test isolation for the intentionally process-lifetime store. */
export function clearOpenDocumentsForTests(): void {
  for (const doc of documents.values()) recordEditorDrafts(doc.repo, [], "documents");
  holders.clear();
  claims.clear();
  latestRead.clear();
  inflight.clear();
  refreshing.clear();
  commit(new Map());
}
