// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { listen } from "@tauri-apps/api/event";
import { readonly, writable, type Readable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { vscodeIdForPath, vscodeIdsFor } from "./languageIds";
import type {
  ExtensionLanguage,
  ExtensionSnippet,
  ExtensionsSnapshot,
  InstalledExtensionView,
} from "./types";

/** The snapshot, plus why there is none when the app could not answer. */
export interface ExtensionsState extends ExtensionsSnapshot {
  read_error: string | null;
}

const EMPTY: ExtensionsState = {
  safe_mode: false,
  extensions_dir: "",
  state_error: null,
  extensions: [],
  read_error: null,
};

/**
 * Whether an extension may contribute: approved exactly as it is now. Anything
 * the app is unsure of (safe mode, approvals it could not read, a changed or
 * broken file) counts as no.
 */
export function contributes(
  extension: InstalledExtensionView,
  snapshot: Pick<ExtensionsSnapshot, "safe_mode" | "state_error">,
): boolean {
  return (
    !snapshot.safe_mode &&
    snapshot.state_error === null &&
    extension.enabled &&
    !extension.needs_consent &&
    extension.error === null
  );
}

/** One language from every extension that describes it: files added up, the first configuration kept. */
function mergeLanguage(into: ExtensionLanguage | undefined, next: ExtensionLanguage): ExtensionLanguage {
  if (!into) return next;
  return {
    id: into.id,
    extensions: [...new Set([...into.extensions, ...next.extensions])],
    filenames: [...new Set([...into.filenames, ...next.filenames])],
    line_comment: into.line_comment ?? next.line_comment,
    block_comment: into.block_comment ?? next.block_comment,
    brackets: into.brackets.length > 0 ? into.brackets : next.brackets,
    auto_closing_pairs: into.auto_closing_pairs.length > 0 ? into.auto_closing_pairs : next.auto_closing_pairs,
  };
}

/** What the extensions in force add, indexed once per snapshot: the editor asks on each keystroke. */
interface Index {
  snippets: readonly ExtensionSnippet[];
  snippetsById: Map<string, readonly ExtensionSnippet[]>;
  languages: Map<string, ExtensionLanguage>;
  idByName: Map<string, string>;
  idByEnding: Map<string, string>;
}

function buildIndex(snapshot: ExtensionsSnapshot): Index {
  const snippets: ExtensionSnippet[] = [];
  const languages = new Map<string, ExtensionLanguage>();
  for (const extension of snapshot.extensions) {
    if (!contributes(extension, snapshot)) continue;
    for (const snippet of extension.contributions.snippets) snippets.push(snippet);
    for (const language of extension.contributions.languages) {
      const id = language.id.toLowerCase();
      languages.set(id, mergeLanguage(languages.get(id), language));
    }
  }
  const idByName = new Map<string, string>();
  const idByEnding = new Map<string, string>();
  // The first extension to claim a name or an ending keeps it.
  for (const [id, language] of languages) {
    for (const name of language.filenames) {
      if (name && !idByName.has(name.toLowerCase())) idByName.set(name.toLowerCase(), id);
    }
    for (const raw of language.extensions) {
      const ending = raw.toLowerCase().replace(/^\.?/, ".");
      if (ending !== "." && !idByEnding.has(ending)) idByEnding.set(ending, id);
    }
  }
  return { snippets, snippetsById: new Map(), languages, idByName, idByEnding };
}

const store = writable<ExtensionsState>(EMPTY);
const revision = writable(0);
/** The newest call. A slower, older answer is dropped, as in `modStore`. */
let latest = 0;
let current = EMPTY;
let index = buildIndex(EMPTY);

/** Goes up each time the contributions are read again; the functions below answer for the latest. */
export const extensionsRevision: Readable<number> = readonly(revision);

function adopt(next: ExtensionsState): ExtensionsState {
  current = next;
  index = buildIndex(next);
  store.set(next);
  revision.update((n) => n + 1);
  return next;
}

const answered = (snapshot: ExtensionsSnapshot): ExtensionsState => ({ ...snapshot, read_error: null });

async function refresh(): Promise<ExtensionsState> {
  const token = ++latest;
  let next: ExtensionsState;
  try {
    next = answered(await invoke<ExtensionsSnapshot>("cmd_vscode_extensions_list"));
  } catch (error) {
    // No answer means nothing is known to be approved, so nothing contributes.
    const message = error instanceof Error ? error.message : String(error);
    next = { ...EMPTY, read_error: message || "Extensions couldn't be read." };
  }
  return token === latest ? adopt(next) : current;
}

/** Runs a change and adopts its answer unless something newer has started since. */
async function change(send: () => Promise<ExtensionsSnapshot>): Promise<ExtensionsState> {
  const token = ++latest;
  try {
    const snapshot = await send();
    return token === latest ? adopt(answered(snapshot)) : current;
  } catch (error) {
    // This call outdated any read already on its way, so ask again.
    if (token === latest) void refresh();
    throw error;
  }
}

export const extensionStore = {
  subscribe: store.subscribe,
  refresh,
  /** `source` is the path of a `.vsix` file on this computer. */
  install: (source: string) => change(() => invoke<ExtensionsSnapshot>("cmd_vscode_extensions_install", { source })),
  /** Enabling carries the hash that was on screen; the app refuses it if the files differ. */
  setEnabled: (extensionId: string, enabled: boolean, expectedSha256?: string) =>
    change(() =>
      invoke<ExtensionsSnapshot>("cmd_vscode_extensions_set_enabled", {
        extensionId,
        enabled,
        expectedSha256: expectedSha256 ?? null,
      }),
    ),
  uninstall: (extensionId: string) =>
    change(() => invoke<ExtensionsSnapshot>("cmd_vscode_extensions_uninstall", { extensionId })),
};

const NONE: readonly ExtensionSnippet[] = [];

/** Snippets for a Waylode or VS Code language id, with those meant for every language. The same array until the next revision. */
export function snippetsForLanguage(languageId: string): readonly ExtensionSnippet[] {
  if (index.snippets.length === 0) return NONE;
  const key = languageId.toLowerCase();
  const held = index.snippetsById.get(key);
  if (held) return held;
  const ids = new Set(vscodeIdsFor(key));
  const found = index.snippets.filter(
    (snippet) => snippet.languages.length === 0 || snippet.languages.some((id) => ids.has(id.toLowerCase())),
  );
  index.snippetsById.set(key, found);
  return found;
}

/**
 * The language an enabled extension gives this file: by its whole name, then by
 * its longest ending (`.blade.php` before `.php`), then by the language Waylode
 * already knows it as, which is how an extension that only configures Python is found.
 */
export function languageForPath(path: string): ExtensionLanguage | null {
  if (index.languages.size === 0) return null;
  const name = path.slice(Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\")) + 1).toLowerCase();
  if (!name) return null;
  let id = index.idByName.get(name);
  for (let dot = name.indexOf("."); id === undefined && dot !== -1; dot = name.indexOf(".", dot + 1)) {
    id = index.idByEnding.get(name.slice(dot));
  }
  id ??= vscodeIdForPath(path) ?? undefined;
  return (id !== undefined && index.languages.get(id)) || null;
}

/** Reads the extensions and reads them again whenever the app says they changed. Called once, after the first paint. */
export function startExtensions(
  track: (dispose: () => void) => void,
  report: (message: string) => void,
): void {
  void refresh();
  listen("vscode-extensions-changed", () => void refresh()).then(track, (error) => {
    const detail = (error instanceof Error ? error.message : String(error)).trim();
    report(`Extensions couldn't watch for changes.${detail ? ` ${detail}` : ""}`);
  });
}
