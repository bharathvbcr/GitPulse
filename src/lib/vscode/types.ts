// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Wire types of the `cmd_vscode_extensions_*` commands. The contribution types
 * mirror Rust `waylode_explorer::vscode`; the view and snapshot mirror
 * `src-tauri/src/vscode_ext`.
 */

export interface ExtensionTheme {
  label: string;
  /** `dark` or `light`. */
  appearance: string;
  json: string;
}

export interface ExtensionSnippet {
  name: string;
  prefixes: string[];
  body: string;
  description: string;
  /** VS Code language ids; empty means every language. */
  languages: string[];
}

export interface ExtensionLanguage {
  id: string;
  extensions: string[];
  filenames: string[];
  line_comment: string | null;
  block_comment: [string, string] | null;
  brackets: [string, string][];
  auto_closing_pairs: [string, string][];
}

export interface ExtensionContributions {
  /** `publisher.name`, lowercase. */
  id: string;
  display_name: string;
  version: string;
  description: string;
  themes: ExtensionTheme[];
  snippets: ExtensionSnippet[];
  languages: ExtensionLanguage[];
  /** Declared parts Waylode does not use. */
  not_supported: string[];
}

export interface InstalledExtensionView {
  contributions: ExtensionContributions;
  enabled: boolean;
  /** What enabling is bound to; a changed file switches the extension off. */
  content_sha256: string;
  needs_consent: boolean;
  error: string | null;
}

export interface ExtensionsSnapshot {
  safe_mode: boolean;
  extensions_dir: string;
  /** Set when the saved approvals could not be read: every extension is then off. */
  state_error: string | null;
  extensions: InstalledExtensionView[];
}
