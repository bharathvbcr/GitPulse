// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Declarative VS Code extensions.
//!
//! Reads what an extension *declares* (colour themes, snippets, language
//! associations and language configuration) and never runs what it *ships*.
//! Spec 005 refuses executable extensions until a security review; an
//! extension with a `main` or `browser` entry point is still readable, and
//! says in `not_supported` which parts will not work.

mod contributes;
mod files;
mod jsonc;
mod unsupported;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Largest `.vsix` that is read. Hosts cap the file at this before reading it.
pub const MAX_VSIX_BYTES: usize = 32 * 1024 * 1024;

/// Reads the declared parts of a packed extension. The archive stays in
/// memory; nothing is unpacked to disk and nothing in it runs.
pub fn read_vsix(bytes: &[u8]) -> Result<ExtensionContributions, String> {
    if bytes.len() > MAX_VSIX_BYTES {
        return Err(format!(
            "The extension is larger than the {} MB limit.",
            MAX_VSIX_BYTES / (1024 * 1024)
        ));
    }
    contributes::read(&mut files::Files::from_vsix(bytes)?)
}

/// Reads the declared parts of an unpacked extension folder. Keys are paths
/// relative to the folder that holds `package.json`, with `/` separators.
pub fn read_folder(folder: &BTreeMap<String, Vec<u8>>) -> Result<ExtensionContributions, String> {
    contributes::read(&mut files::Files::from_folder(folder))
}

/// Whether `id` is a `publisher.name` Waylode accepts: lowercase ASCII letters,
/// digits, `-` and `_` around one dot, so it is safe as a file name.
pub fn is_valid_id(id: &str) -> bool {
    let part = |part: &str| {
        !part.is_empty()
            && part.len() <= 100
            && part
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_'))
    };
    id.split_once('.')
        .is_some_and(|(publisher, name)| part(publisher) && part(name))
}

/// Everything Waylode keeps from one extension. TypeScript twin:
/// `src/lib/vscode/types.ts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionContributions {
    /// `publisher.name`, lowercase.
    pub id: String,
    pub display_name: String,
    pub version: String,
    pub description: String,
    pub themes: Vec<ExtensionTheme>,
    pub snippets: Vec<ExtensionSnippet>,
    pub languages: Vec<ExtensionLanguage>,
    /// Plain-language list of declared parts Waylode does not use.
    pub not_supported: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionTheme {
    pub label: String,
    /// `dark` or `light`.
    pub appearance: String,
    /// The theme file's JSON as text (comments and trailing commas removed,
    /// `include` resolved), for the existing importer in `vscodeTheme.ts`.
    pub json: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionSnippet {
    pub name: String,
    pub prefixes: Vec<String>,
    /// VS Code snippet syntax, lines joined with `\n`.
    pub body: String,
    pub description: String,
    /// VS Code language ids; empty means every language.
    pub languages: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionLanguage {
    pub id: String,
    pub extensions: Vec<String>,
    pub filenames: Vec<String>,
    pub line_comment: Option<String>,
    pub block_comment: Option<(String, String)>,
    pub brackets: Vec<(String, String)>,
    pub auto_closing_pairs: Vec<(String, String)>,
}
