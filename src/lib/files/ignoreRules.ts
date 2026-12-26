// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

export interface IgnoreRule {
  kind: "file" | "extension" | "folder";
  label: string;
  /** The line for `.gitignore`. */
  pattern: string;
}

/** A name as Git reads it literally in an ignore rule. */
function literal(name: string): string {
  return name.replace(/[\\*?[\]]/g, "\\$&").replace(/ +$/, (spaces) => "\\ ".repeat(spaces.length));
}

/**
 * The rules offered for a file, by its path in the repository: the file itself,
 * every file with its extension, and its folder. The first and last start with
 * a slash, so they do not match the same name elsewhere. A name that one line
 * cannot hold, or that was not valid text, has none.
 */
export function ignoreRulesFor(path: string): IgnoreRule[] {
  // eslint-disable-next-line no-control-regex
  if (path === "" || /[\u0000-\u001f\u007f-\u009f\ufffd]/.test(path)) return [];
  const slash = path.lastIndexOf("/");
  const folder = path.slice(0, Math.max(slash, 0));
  const name = path.slice(slash + 1);
  const rules: IgnoreRule[] = [
    { kind: "file", label: "Ignore this file", pattern: `/${literal(path)}` },
  ];
  // The leading dot of `.env` starts a name, not an extension.
  const dot = name.lastIndexOf(".");
  if (dot > 0 && dot < name.length - 1) {
    const extension = name.slice(dot);
    rules.push({
      kind: "extension",
      label: `Ignore all ${extension} files`,
      pattern: `*${literal(extension)}`,
    });
  }
  if (folder) {
    rules.push({ kind: "folder", label: `Ignore folder ${folder}/`, pattern: `/${literal(folder)}/` });
  }
  return rules;
}
