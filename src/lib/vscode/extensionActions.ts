// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { interfaceStore } from "../stores/interfaceStore";
import { themeStore } from "../stores/themeStore";
import { MAX_SAVED_THEMES } from "../ui/appearance/savedThemes";
import { themeToPatch } from "../ui/appearance/themePatch";
import { extensionStore } from "./extensionStore";
import type { ExtensionContributions, ExtensionTheme, InstalledExtensionView } from "./types";

/** What Settings does with one extension, apart from the page so it can be tested without a window. */

export const EXTENSION_CHANGED_MESSAGE = "This extension changed; review it again.";

/**
 * Approves the card the person is looking at. The extension is read again
 * first: when it no longer has the hash the card shows, nothing is approved and
 * the returned message says so.
 */
export async function enableShown(shown: InstalledExtensionView): Promise<string | null> {
  const id = shown.contributions.id;
  const fresh = await extensionStore.refresh();
  if (fresh.read_error !== null) return fresh.read_error;
  const same = fresh.extensions.some(
    (extension) => extension.contributions.id === id && extension.content_sha256 === shown.content_sha256,
  );
  if (!same) return EXTENSION_CHANGED_MESSAGE;
  await extensionStore.setEnabled(id, true, shown.content_sha256);
  return null;
}

export type ThemeUse = { ok: true; message: string } | { ok: false; reason: string };

/**
 * Puts an extension's theme in force through the same importer, validator and
 * My themes shelf as a theme file picked in Appearance. The importer is loaded
 * on use, as nothing else on the page needs it.
 */
export async function useExtensionTheme(theme: ExtensionTheme): Promise<ThemeUse> {
  const { importVsCodeThemeText } = await import("../ui/appearance/vscodeTheme");
  const imported = importVsCodeThemeText(theme.json, {
    fallbackName: theme.label,
    ...(theme.appearance === "light" || theme.appearance === "dark" ? { appearanceHint: theme.appearance } : {}),
  });
  if (!imported.ok) return { ok: false, reason: imported.reason };
  interfaceStore.patchAppearance(themeToPatch(imported.theme, get(interfaceStore)));
  themeStore.setTheme(imported.theme.appearance);
  const kept = interfaceStore.saveTheme(imported.theme);
  const name = imported.theme.name;
  return {
    ok: true,
    message:
      kept === "full"
        ? `Applied “${name}”. My themes already holds ${MAX_SAVED_THEMES}, so it wasn't added there.`
        : `Applied “${name}” and added it to My themes in Appearance.`,
  };
}

/** How many names one line lists before it counts the rest. */
export const NAMES_SHOWN = 40;

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

function named(names: readonly string[]): string {
  const rest = names.length - NAMES_SHOWN;
  return names.slice(0, NAMES_SHOWN).join(", ") + (rest > 0 ? `, and ${rest} more` : "");
}

export interface ContributionLine {
  title: string;
  detail: string;
}

/** The lines under "What Waylode uses", apart from themes, which have a button each. */
export function contributionLines(from: ExtensionContributions): ContributionLine[] {
  const lines: ContributionLine[] = [];
  if (from.snippets.length > 0) {
    const everywhere = from.snippets.some((snippet) => snippet.languages.length === 0);
    const languages = [...new Set(from.snippets.flatMap((snippet) => snippet.languages))].sort();
    if (everywhere) languages.unshift("every language");
    lines.push({
      title: plural(from.snippets.length, "snippet", "snippets"),
      detail: `for ${named(languages)}: ${named(from.snippets.map((snippet) => snippet.prefixes[0] ?? snippet.name))}`,
    });
  }
  if (from.languages.length > 0) {
    lines.push({
      title: `Settings for ${plural(from.languages.length, "language", "languages")}`,
      detail: `${named(from.languages.map((language) => language.id))} (file types, comments, brackets and auto-closing pairs)`,
    });
  }
  return lines;
}
