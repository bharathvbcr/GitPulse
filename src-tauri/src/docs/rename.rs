// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Link-preserving markdown rename.
//!
//! The vendored `rewrite_links_in` finds each link and asks a callback for the
//! text to put in its place; it does not decide what that text says. A
//! markdown destination is relative to the note that holds it, so the text is
//! worked out here, per linking note, by [`express_link`]. Everything is
//! planned against one snapshot before anything is written, so the gate can
//! judge every path the rename will touch, and each write is made only over the
//! bytes the plan was made from.

use super::{invalidate, load_vault, normalize_rel, refresh, BrokenLink, DocsStatus};
use crate::engine::git_cli::{sandbox_join, sandbox_write_expecting, validate_repo};
use crate::engine::git_writer::{GitWriter, MovePlan};
use crate::ipc_error::CommandError;
use markdev_vault::note::{has_markdown_extension, stem, strip_markdown_extension};
use markdev_vault::rename::{rewrite_links_in, ProtectedRanges};
use markdev_vault::{Note, Vault, DEFAULT_MAX_NOTE_BYTES};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

/// One file a rename could not rewrite.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DocRenameFailure {
    pub path: String,
    pub error: String,
}

/// Outcome of a link-preserving markdown rename.
///
/// The rename is not rolled back when some rewrites cannot be made: a rollback
/// is a second mutation that can itself fail halfway and overwrite what
/// someone typed meanwhile. `complete` says whether every planned rewrite
/// landed; the lists say which did not.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DocRenameOutcome {
    pub from: String,
    pub to: String,
    /// Paths whose link text was rewritten, written and staged. Includes `to`
    /// when the moved note's own links changed.
    pub rewritten_paths: Vec<String>,
    pub links_rewritten: u32,
    /// Every planned rewrite was written and staged.
    pub complete: bool,
    /// Paths whose bytes changed after the plan was made, so nothing was
    /// written over them.
    pub skipped_conflict: Vec<String>,
    /// Paths that could not be written or staged.
    pub failed: Vec<DocRenameFailure>,
    /// Links that resolved before the rename and would not after it, as the
    /// rewritten vault reads them. A reference-style definition
    /// (`[ref]: Note.md`) is the case this exists for: it is not rewritten.
    /// Also listed: a link in the moved note to a plain file that resolved
    /// before the move and is not rewritten (an HTML `src`/`href`, or a link
    /// through a symlink), as source = the note's new path, target = the link.
    /// Not covered: a link to a name holding `#`, `?` or `%`, which is written
    /// escaped but which the vault does not index, so it is never "broken"
    /// here either.
    pub left_broken: Vec<BrokenLink>,
    /// What the rename was planned from covered: the vault plus the untracked
    /// markdown files around it. A note it did not
    /// scan was neither searched for links nor rewritten.
    pub scan: DocsStatus,
}

/// Everything a rename is about to do, handed to the gate before the first
/// byte moves.
pub struct DocRenamePlan<'a> {
    /// The move `GitWriter::move_path` decided on.
    pub mv: &'a MovePlan,
    /// The normalized source and destination paths, as the move uses them.
    pub from: &'a str,
    pub to: &'a str,
    /// Every path whose content will be rewritten after the move. The moved
    /// note appears under its new path.
    pub rewrites: &'a [String],
}

/// One planned rewrite: the bytes it was planned from and the bytes it writes.
pub(super) struct PlannedEdit {
    /// Where the file lives once the move is done.
    path: String,
    original: String,
    text: String,
    links: u32,
}

/// [`GitWriter::move_path`] plus staged link rewrites via `rewrite_links_in`.
///
/// Reviewable in the diff viewer before commit. Does **not** call
/// `Vault::rename_note`. `gate` judges the move and every rewrite before
/// anything moves.
pub fn rename_doc(
    repo_path: &str,
    from: &str,
    to: &str,
    gate: impl FnOnce(&DocRenamePlan) -> Result<(), CommandError>,
) -> Result<DocRenameOutcome, CommandError> {
    let repo = validate_repo(repo_path)?;
    let from = normalize_rel(from)?;
    let to = normalize_rel(to)?;
    if from == to {
        return Err("source and destination paths are the same".into());
    }
    if !has_markdown_extension(&from) || !has_markdown_extension(&to) {
        return Err("doc rename only moves markdown notes".into());
    }

    // Brought current from the cached snapshot: only files whose stat key
    // moved since the last refresh are read again.
    let built = load_vault(repo_path, true)?;
    let vault = &built.vault;
    if !vault.notes().iter().any(|n| n.path == from) {
        return Err(format!("note not in vault: {from}").into());
    }
    if vault.notes().iter().any(|n| n.path == to) {
        return Err(format!("destination already exists in vault: {to}").into());
    }
    // The vault registers a note under its path without the extension,
    // lowercased (`link_key`), so `B.md` and `B.mdx` answer to one name: moving
    // a note onto it would make every link written for the other note resolve
    // here instead. Compared by that key itself rather than by resolving the
    // destination as a link, which would percent-decode it and cut it at `#`
    // first and so miss a sibling whose own name contains `%41` or `#`.
    let key = link_key(&to);
    if let Some(other) = vault
        .notes()
        .iter()
        .find(|note| note.path != from && link_key(&note.path) == key)
    {
        return Err(format!(
            "destination {to} shares its link name with the existing note {}; \
             links to either would resolve to the wrong one",
            other.path
        )
        .into());
    }
    // Filesystem authority: refuse overwriting an on-disk file the index
    // somehow missed.
    let to_abs = sandbox_join(&repo, &to)?;
    if to_abs.exists() {
        return Err(format!("destination already exists on disk: {to}").into());
    }

    // Untracked notes are outside the vault, so their links were not searched
    // either: counted with the notes the vault skipped, never quietly absent.
    let mut scan = built.status.clone();
    let untracked = super::list_untracked_markdown_paths(&repo)?;
    scan.not_scanned = scan.not_scanned.saturating_add(untracked.len() as u32);

    let (edits, unrewritten) = plan_edits(&repo, vault, &from, &to)?;
    let mut left_broken = links_the_rename_breaks(&repo, vault, &from, &to, &edits);
    for link in unrewritten {
        if !left_broken.contains(&link) {
            left_broken.push(link);
        }
    }
    let rewrites: Vec<String> = edits.iter().map(|edit| edit.path.clone()).collect();

    // Move first so a failed mv leaves rewrites unapplied. The gate runs inside
    // the move's own critical section, on the plan it decided on.
    GitWriter::move_path(repo_path, &from, &to, |mv| {
        gate(&DocRenamePlan {
            mv,
            from: &from,
            to: &to,
            rewrites: &rewrites,
        })
    })?;

    // Never `?` here: the move has happened, so one file's failure must not
    // hide what the others did. Every file is written first and the written
    // ones are staged together, so staging costs a bounded number of git
    // processes however many notes link here, and each file still gets its own
    // outcome.
    let written: Vec<Result<bool, CommandError>> = edits
        .iter()
        .enumerate()
        .map(|(attempt, edit)| write_planned(repo_path, edit, attempt))
        .collect();
    let to_stage: Vec<String> = edits
        .iter()
        .zip(&written)
        .filter(|(_, written)| matches!(written, Ok(true)))
        .map(|(edit, _)| edit.path.clone())
        .collect();
    // Every path in `to_stage` is a subset of `rewrites` already judged by
    // `gate(&DocRenamePlan)` before the move and writes, so staging here does
    // not re-run the policy gate.
    let mut staged =
        GitWriter::stage_files_attributed_with(repo_path, &to_stage, |_| Ok(())).into_iter();

    let mut links_rewritten = 0u32;
    let mut rewritten_paths = Vec::with_capacity(to_stage.len());
    let mut skipped_conflict = Vec::new();
    let mut failed = Vec::new();
    for (edit, written) in edits.into_iter().zip(written) {
        match written {
            Ok(true) => match staged.next() {
                Some(Ok(())) => {
                    links_rewritten = links_rewritten.saturating_add(edit.links);
                    rewritten_paths.push(edit.path);
                }
                Some(Err(error)) => failed.push(DocRenameFailure {
                    path: edit.path,
                    error: format!("rewritten but not staged: {error}", error = error.message()),
                }),
                None => failed.push(DocRenameFailure {
                    path: edit.path,
                    error: "rewritten but not staged: no staging outcome was reported".into(),
                }),
            },
            Ok(false) => skipped_conflict.push(edit.path),
            Err(error) => failed.push(DocRenameFailure {
                path: edit.path,
                error: error.into_message(),
            }),
        }
    }

    // The moved and rewritten notes carry new stat keys, so this re-reads
    // just those. If it fails, drop the pre-rename snapshot rather than keep
    // serving it: the next query then builds from disk.
    if refresh(repo_path).is_err() {
        invalidate(repo_path);
    }

    Ok(DocRenameOutcome {
        from,
        to,
        rewritten_paths,
        links_rewritten,
        complete: skipped_conflict.is_empty() && failed.is_empty(),
        skipped_conflict,
        failed,
        left_broken,
        scan,
    })
}

/// Writes one planned rewrite over exactly the bytes it was planned from.
/// `Ok(false)`: the file changed since, and was left as it is.
fn write_planned(
    repo_path: &str,
    edit: &PlannedEdit,
    attempt: usize,
) -> Result<bool, CommandError> {
    #[cfg(test)]
    if super::probe::write_fault_at() == Some(attempt) {
        return Err("injected write fault".into());
    }
    let _ = attempt;
    sandbox_write_expecting(repo_path, &edit.path, Some(&edit.original), &edit.text)
}

/// Every rewrite the rename makes, against the snapshot, before any is applied.
pub(super) fn plan_edits(
    repo: &Path,
    vault: &Vault,
    from: &str,
    to: &str,
) -> Result<(Vec<PlannedEdit>, Vec<BrokenLink>), String> {
    let old_stem = stem(from);
    let new_stem = stem(to);
    let new_path = strip_markdown_extension(to).to_string();
    let stem_ambushed = vault
        .notes()
        .iter()
        .any(|note| note.path != from && stem(&note.path).eq_ignore_ascii_case(&new_stem));

    let mut edits = Vec::new();
    // Links of the moved note to files that resolve today and will not after
    // the move, which this plan does not rewrite.
    let mut unrewritten = Vec::new();
    for note in vault.notes() {
        let moved = note.path == from;
        let linking_old = note.path.as_str();
        let linking_new = if moved { to } else { linking_old };
        let mut resolve_wiki = |written: &str| -> Option<String> {
            // Same rule as MarkDev's rename_note: rewrite only when the
            // written target resolves to the note being moved.
            let resolved = vault.resolve(written, None)?;
            if resolved.path != from {
                return None;
            }
            if written.eq_ignore_ascii_case(&old_stem) {
                (!stem_ambushed)
                    .then(|| new_stem.clone())
                    .or(Some(new_path.clone()))
            } else {
                Some(new_path.clone())
            }
        };
        let mut resolve_markdown = |written: &str| -> Option<String> {
            let dest = split_written(written).dest;
            let Some(resolved) = vault.resolve_from(linking_old, dest, None) else {
                // Not a note. A moved note's relative link to a plain file
                // (an image, a CSV) is re-expressed from its new folder.
                if !moved {
                    return None;
                }
                return match asset_link(repo, linking_old, linking_new, written) {
                    AssetLink::Rewrite(replacement) => Some(replacement),
                    AssetLink::Refused => {
                        note_broken(&mut unrewritten, linking_new, dest);
                        None
                    }
                    AssetLink::Leave => None,
                };
            };
            let to_the_moved_note = resolved.path == from;
            if !moved && !to_the_moved_note {
                return None;
            }
            let target = if to_the_moved_note {
                to
            } else {
                resolved.path.as_str()
            };
            let replacement = express_link(written, parent_dir(linking_new), target)?;
            if replacement == written {
                return None;
            }
            if moved && !to_the_moved_note {
                // The moved note's other links say what they said when they
                // already reach the same note from the new folder.
                let from_new = vault.resolve_from(linking_new, dest, None);
                if from_new.is_some_and(|now| now.path == resolved.path) {
                    return None;
                }
            }
            Some(replacement)
        };

        let protected = ProtectedRanges::for_document(&note.text);
        let (mut text, mut links) = rewrite_links_in(
            &note.text,
            &protected,
            &mut resolve_wiki,
            &mut resolve_markdown,
        );
        if moved {
            let (rewritten_text, definitions) = asset_references_outside_the_scanner(
                repo,
                linking_old,
                linking_new,
                &text,
                &mut unrewritten,
            );
            text = rewritten_text;
            links += definitions;
        }
        if links == 0 || text == note.text {
            continue;
        }
        if text.len() > DEFAULT_MAX_NOTE_BYTES {
            return Err(format!(
                "rewrite of {} exceeds the note size limit",
                note.path
            ));
        }
        edits.push(PlannedEdit {
            path: linking_new.to_string(),
            original: note.text.clone(),
            text,
            links: links as u32,
        });
    }
    Ok((edits, unrewritten))
}

/// What a moved note's relative link to a non-note file needs.
enum AssetLink {
    /// Resolves today and would not from the new folder: this spelling does.
    Rewrite(String),
    /// Resolves today through a symlink, which is never followed or rewritten,
    /// and would not from the new folder: to be reported.
    Refused,
    /// Nothing to do: a URL or anchor, a root-relative link, a target outside
    /// the repository or inside `.git`, a directory, a missing file, or a link
    /// that reads the same from the new folder.
    Leave,
}

enum FileKind {
    Regular,
    /// A file reached through a symlink (the target or a folder on the way).
    Linked,
    Missing,
}

/// The repository-relative components `dest` names from the folder
/// `base_dir`, or `None` when it cannot name a repository file: empty,
/// root-relative, an anchor, a URL, outside the repository, or under `.git`.
fn asset_components(base_dir: &str, dest: &str) -> Option<Vec<String>> {
    if dest.is_empty() || dest.starts_with('/') || dest.starts_with('#') || has_scheme(dest) {
        return None;
    }
    let decoded = if has_percent_escape(dest) {
        percent_decode(dest)?
    } else {
        dest.to_string()
    };
    let mut parts: Vec<String> = base_dir
        .split('/')
        .filter(|c| !c.is_empty())
        .map(String::from)
        .collect();
    for component in decoded.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            name => parts.push(name.to_string()),
        }
    }
    let first = parts.first()?;
    (!first.eq_ignore_ascii_case(".git")).then_some(parts)
}

fn file_kind(repo: &Path, parts: &[String]) -> FileKind {
    let mut abs = repo.to_path_buf();
    let mut linked = false;
    for part in parts {
        abs.push(part);
        match std::fs::symlink_metadata(&abs) {
            Ok(meta) => linked |= meta.file_type().is_symlink(),
            Err(_) => return FileKind::Missing,
        }
    }
    match (linked, std::fs::metadata(&abs)) {
        (_, Err(_)) => FileKind::Missing,
        (_, Ok(meta)) if !meta.is_file() => FileKind::Missing,
        (true, Ok(_)) => FileKind::Linked,
        (false, Ok(_)) => FileKind::Regular,
    }
}

/// What a moved note's relative link `written` (a destination as the scanner
/// hands it over) to a file that exists in the repository needs once the note
/// is at `linking_new`. A `?query` or `#fragment` is not part of the path and
/// is carried over byte for byte; the author's spelling is kept as for notes.
fn asset_link(repo: &Path, linking_old: &str, linking_new: &str, written: &str) -> AssetLink {
    let parts = split_written(written);
    let cut = parts.dest.find(['?', '#']).unwrap_or(parts.dest.len());
    let (path_part, suffix) = parts.dest.split_at(cut);
    let Some(components) = asset_components(parent_dir(linking_old), path_part) else {
        return AssetLink::Leave;
    };
    if parent_dir(linking_old) == parent_dir(linking_new) {
        return AssetLink::Leave;
    }
    match file_kind(repo, &components) {
        FileKind::Missing => AssetLink::Leave,
        FileKind::Linked => AssetLink::Refused,
        FileKind::Regular => {
            let bare = format!("{}{}{}", parts.open, path_part, parts.close);
            let Some(mut replacement) =
                express_link(&bare, parent_dir(linking_new), &components.join("/"))
            else {
                return AssetLink::Leave;
            };
            replacement.insert_str(replacement.len() - parts.close.len(), suffix);
            replacement.push_str(parts.tail);
            if replacement == written {
                AssetLink::Leave
            } else {
                AssetLink::Rewrite(replacement)
            }
        }
    }
}

fn note_broken(broken: &mut Vec<BrokenLink>, source: &str, target: &str) {
    let link = BrokenLink {
        source: source.to_string(),
        target: target.to_string(),
    };
    if !broken.contains(&link) {
        broken.push(link);
    }
}

/// The parts of a moved note the markdown scanner never sees. A reference
/// definition (`[r]: pic.png`) to a plain file is rewritten like an inline
/// link. An HTML `src`/`href` is only reported: nothing here rewrites HTML.
/// Fenced code, frontmatter, and a line that would continue a paragraph are
/// left alone. Returns the text and how many definitions were rewritten.
fn asset_references_outside_the_scanner(
    repo: &Path,
    linking_old: &str,
    linking_new: &str,
    text: &str,
    broken: &mut Vec<BrokenLink>,
) -> (String, usize) {
    let mut out = String::with_capacity(text.len());
    let mut rewritten = 0;
    let mut fence: Option<(char, usize)> = None;
    let mut in_frontmatter = false;
    let mut after_blank = true;
    for (index, line) in text.split_inclusive('\n').enumerate() {
        let body = line.trim_end_matches(['\n', '\r']);
        let trimmed = body.trim_start_matches(' ');
        let indent = body.len() - trimmed.len();
        if index == 0 && body == "---" {
            in_frontmatter = true;
            out.push_str(line);
            continue;
        }
        if in_frontmatter {
            in_frontmatter = !(body == "---" || body == "...");
            out.push_str(line);
            continue;
        }
        if indent <= 3 {
            let marker = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'));
            if let Some(marker) = marker {
                let run = trimmed.chars().take_while(|c| *c == marker).count();
                if run >= 3 {
                    match fence {
                        Some((open, len)) if open == marker && run >= len => {
                            if trimmed[run..].trim().is_empty() {
                                fence = None;
                            }
                        }
                        None => fence = Some((marker, run)),
                        Some(_) => {}
                    }
                    out.push_str(line);
                    after_blank = false;
                    continue;
                }
            }
        }
        if fence.is_some() {
            out.push_str(line);
            continue;
        }
        let mut handled = false;
        if indent <= 3 && after_blank {
            if let Some((head, written)) = reference_definition(trimmed) {
                handled = true;
                let skip_note = split_written(written)
                    .dest
                    .split(['?', '#'])
                    .next()
                    .is_some_and(has_markdown_extension);
                match (
                    skip_note,
                    asset_link(repo, linking_old, linking_new, written),
                ) {
                    (false, AssetLink::Rewrite(replacement)) => {
                        let lead = &body[..indent];
                        out.push_str(lead);
                        out.push_str(head);
                        out.push_str(&replacement);
                        out.push_str(&line[body.len()..]);
                        rewritten += 1;
                        after_blank = true;
                        continue;
                    }
                    (false, AssetLink::Refused) => {
                        note_broken(broken, linking_new, split_written(written).dest);
                    }
                    _ => {}
                }
            }
        }
        if !handled {
            for value in html_references(body) {
                let cut = value.find(['?', '#']).unwrap_or(value.len());
                let path_part = &value[..cut];
                if has_markdown_extension(path_part) {
                    continue;
                }
                if !matches!(
                    asset_link(repo, linking_old, linking_new, value),
                    AssetLink::Leave
                ) {
                    note_broken(broken, linking_new, value);
                }
            }
        }
        out.push_str(line);
        after_blank = body.trim().is_empty() || handled;
    }
    (out, rewritten)
}

/// `[label]: destination…` as written after the indent: the text up to and
/// including the whitespace after the colon, and the destination part. A
/// footnote (`[^1]:`) is not a definition.
fn reference_definition(line: &str) -> Option<(&str, &str)> {
    let rest = line.strip_prefix('[')?;
    let close = rest.find(']')?;
    let label = &rest[..close];
    if label.is_empty() || label.starts_with('^') {
        return None;
    }
    let after = rest[close + 1..].strip_prefix(':')?;
    let value = after.trim_start_matches([' ', '\t']);
    if value.trim().is_empty() {
        return None;
    }
    Some((line.strip_suffix(value)?, value))
}

/// The values of `src="…"` and `href="…"` attributes on a line, skipping any
/// that sit inside an inline code span (an odd number of backticks before it).
fn html_references(line: &str) -> Vec<&str> {
    let lower = line.to_ascii_lowercase();
    let mut values = Vec::new();
    for attribute in ["src=", "href="] {
        let mut from = 0;
        while let Some(found) = lower[from..].find(attribute) {
            let at = from + found;
            from = at + attribute.len();
            let boundary = at == 0
                || !lower.as_bytes()[at - 1].is_ascii_alphanumeric()
                    && lower.as_bytes()[at - 1] != b'-';
            let quote = line[from..].chars().next();
            if !boundary || line[..at].matches('`').count() % 2 == 1 {
                continue;
            }
            if let Some(quote @ ('"' | '\'')) = quote {
                let start = from + 1;
                if let Some(len) = line[start..].find(quote) {
                    values.push(&line[start..start + len]);
                }
            }
        }
    }
    values
}

/// `scheme:` before any `/`: `https://…`, `mailto:…`, `data:…`.
fn has_scheme(dest: &str) -> bool {
    let head = dest.split('/').next().unwrap_or("");
    head.split_once(':').is_some_and(|(scheme, _)| {
        scheme
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    })
}

/// One percent-decoding pass; `None` when the bytes are not UTF-8.
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// Links that are broken in the vault the rename would leave and were not
/// broken in the one it starts from, by multiset difference so a note with two
/// identical dead links is not credited with one of them twice.
pub(super) fn links_the_rename_breaks(
    repo: &Path,
    vault: &Vault,
    from: &str,
    to: &str,
    edits: &[PlannedEdit],
) -> Vec<BrokenLink> {
    let edited: HashMap<&str, &str> = edits
        .iter()
        .map(|edit| (edit.path.as_str(), edit.text.as_str()))
        .collect();
    let notes: Vec<Note> = vault
        .notes()
        .iter()
        .map(|note| {
            let path = if note.path == from {
                to
            } else {
                note.path.as_str()
            };
            match edited.get(path) {
                Some(text) => Note::parse(path, text),
                None if note.path == from => Note::parse(path, &note.text),
                None => note.clone(),
            }
        })
        .collect();
    let after = Vault::build(repo.to_path_buf(), notes);

    let mut before: HashMap<(String, String), usize> = HashMap::new();
    for (source, target) in vault.broken_links() {
        let source = if source == from {
            to.to_string()
        } else {
            source
        };
        *before.entry((source, target)).or_default() += 1;
    }
    let mut broken = Vec::new();
    for (source, target) in after.broken_links() {
        match before.get_mut(&(source.clone(), target.clone())) {
            Some(count) if *count > 0 => *count -= 1,
            _ => broken.push(BrokenLink { source, target }),
        }
    }
    broken
}

/// A markdown destination as the scanner hands it over: `<`, the path, `>`,
/// then whatever follows (a title), each kept so it can be put back verbatim.
struct WrittenDest<'a> {
    open: &'a str,
    dest: &'a str,
    close: &'a str,
    tail: &'a str,
}

/// The scanner cuts a destination at its first `#`, so an angle-bracketed
/// anchor link arrives as `<a b.md` with no closing bracket.
fn split_written(written: &str) -> WrittenDest<'_> {
    if let Some(rest) = written.strip_prefix('<') {
        return match rest.find('>') {
            Some(end) => WrittenDest {
                open: "<",
                dest: &rest[..end],
                close: ">",
                tail: &rest[end + 1..],
            },
            None => WrittenDest {
                open: "<",
                dest: rest,
                close: "",
                tail: "",
            },
        };
    }
    match written.find(char::is_whitespace) {
        Some(end) => WrittenDest {
            open: "",
            dest: &written[..end],
            close: "",
            tail: &written[end..],
        },
        None => WrittenDest {
            open: "",
            dest: written,
            close: "",
            tail: "",
        },
    }
}

/// How the link `written` should read so that, from the note whose folder is
/// `linking_dir`, it reaches the note now at `target`.
///
/// A leading `/` is vault-root-relative and stays so; anything else is relative
/// to the linking note, so it is rebuilt from the two folders. The spelling the
/// author chose is kept where it can be: the extension (or its absence), a
/// leading `./`, angle brackets, a title, and percent-escaping.
fn express_link(written: &str, linking_dir: &str, target: &str) -> Option<String> {
    let parts = split_written(written);
    let dest = parts.dest;
    if dest.is_empty() {
        return None;
    }
    let rooted = dest.starts_with('/');
    let path = if rooted {
        format!("/{target}")
    } else {
        relative_path(linking_dir, target)
    };
    let path = if has_markdown_extension(dest) {
        path
    } else {
        strip_markdown_extension(&path).to_string()
    };
    let path = if !rooted && dest.starts_with("./") && !path.starts_with("../") {
        format!("./{path}")
    } else {
        path
    };
    let escaped = has_percent_escape(dest);
    let path = escape_path(&path, escaped, !parts.open.is_empty());
    Some(format!(
        "{}{}{}{}",
        parts.open, path, parts.close, parts.tail
    ))
}

/// `target` as seen from the folder `from_dir`: the common folders dropped, a
/// `../` for each one left in `from_dir`.
fn relative_path(from_dir: &str, target: &str) -> String {
    let from: Vec<&str> = from_dir.split('/').filter(|c| !c.is_empty()).collect();
    let (target_dir, file) = target.rsplit_once('/').unwrap_or(("", target));
    let down: Vec<&str> = target_dir.split('/').filter(|c| !c.is_empty()).collect();
    let common = from
        .iter()
        .zip(&down)
        .take_while(|(left, right)| left == right)
        .count();
    let mut out = "../".repeat(from.len() - common);
    for component in &down[common..] {
        out.push_str(component);
        out.push('/');
    }
    out.push_str(file);
    out
}

fn has_percent_escape(text: &str) -> bool {
    text.as_bytes()
        .windows(3)
        .any(|w| w[0] == b'%' && w[1].is_ascii_hexdigit() && w[2].is_ascii_hexdigit())
}

/// Escapes what would end or change a destination. Parentheses and angle
/// brackets always go: the scanner ends a link at the first `)`. A space goes
/// in a bare destination, and stays raw inside `<…>`. A destination that was
/// written percent-escaped is read back through one decode, so there `%` goes
/// too; so it does when the path itself holds something that decode would eat.
fn escape_path(path: &str, escaped: bool, bracketed: bool) -> String {
    let escaped = escaped || has_percent_escape(path);
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        match c {
            '(' => out.push_str("%28"),
            ')' => out.push_str("%29"),
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            // `#` starts an anchor, `?` a query, and a backslash is a path
            // separator to some readers: none may stand for itself in a path.
            '#' => out.push_str("%23"),
            '?' => out.push_str("%3F"),
            '\\' => out.push_str("%5C"),
            ' ' if escaped || !bracketed => out.push_str("%20"),
            '%' if escaped => out.push_str("%25"),
            _ => out.push(c),
        }
    }
    out
}

/// The name the vault files a note's path under: `reindex` registers
/// `strip_markdown_extension(path).to_lowercase()`. Pinned against the vault's
/// own behaviour by `the_link_key_matches_the_name_the_vault_resolves_by`.
fn link_key(path: &str) -> String {
    strip_markdown_extension(path).to_lowercase()
}

fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_paths_climb_out_of_the_linking_folder_and_descend_into_the_target() {
        assert_eq!(relative_path("docs", "docs/Plan.md"), "Plan.md");
        assert_eq!(relative_path("docs", "plans/Plan.md"), "../plans/Plan.md");
        assert_eq!(relative_path("", "plans/Plan.md"), "plans/Plan.md");
        assert_eq!(relative_path("a/b/c", "a/x/Plan.md"), "../../x/Plan.md");
        assert_eq!(relative_path("a/b", "a/b/c/Plan.md"), "c/Plan.md");
        assert_eq!(relative_path("a", "Plan.md"), "../Plan.md");
    }

    #[test]
    fn a_link_keeps_the_spelling_its_author_chose() {
        let up = |written: &str| express_link(written, "docs", "plans/Plan.md");
        assert_eq!(up("Roadmap.md").unwrap(), "../plans/Plan.md");
        assert_eq!(up("Roadmap").unwrap(), "../plans/Plan");
        assert_eq!(up("./Roadmap.md").unwrap(), "../plans/Plan.md");
        assert_eq!(up("/docs/Roadmap.md").unwrap(), "/plans/Plan.md");
        assert_eq!(up("Roadmap.md \"t\"").unwrap(), "../plans/Plan.md \"t\"");
        assert_eq!(up("<Roadmap.md>").unwrap(), "<../plans/Plan.md>");
        assert_eq!(up("<Roadmap.md").unwrap(), "<../plans/Plan.md");
        assert_eq!(
            express_link("./Roadmap.md", "docs", "docs/Plan.md").unwrap(),
            "./Plan.md"
        );
        assert_eq!(
            express_link("Roadmap.mdx", "docs", "docs/Plan.md").unwrap(),
            "Plan.md"
        );
    }

    #[test]
    fn what_would_end_or_change_a_destination_is_escaped() {
        let to = |written: &str| express_link(written, "", "a b/(c).md").unwrap();
        assert_eq!(to("x.md"), "a%20b/%28c%29.md");
        assert_eq!(to("<x.md>"), "<a b/%28c%29.md>");
        assert_eq!(to("%78.md"), "a%20b/%28c%29.md");
        assert_eq!(
            express_link("x.md", "", "100%41.md").unwrap(),
            "100%2541.md"
        );
    }

    #[test]
    fn adversarial_a_link_to_the_note_it_sits_in_stays_a_bare_file_name() {
        assert_eq!(express_link("A.md", "notes", "notes/A.md").unwrap(), "A.md");
        assert_eq!(
            express_link("./A.md", "notes", "notes/Z.md").unwrap(),
            "./Z.md"
        );
        assert_eq!(
            express_link("/old/A.md", "x", "notes/Z.md").unwrap(),
            "/notes/Z.md"
        );
    }

    #[test]
    fn adversarial_an_upper_case_extension_and_a_dotted_folder_are_read_correctly() {
        // `.MD` counts as an extension; a `.md` inside a folder name does not.
        assert_eq!(
            express_link("Roadmap.MD", "docs", "docs/Plan.md").unwrap(),
            "Plan.md"
        );
        assert_eq!(
            express_link("Roadmap", "docs", "docs/v1.md/Plan.md").unwrap(),
            "v1.md/Plan"
        );
        assert_eq!(
            express_link("a..b/Roadmap.md", "docs", "docs/a..b/Plan.md").unwrap(),
            "a..b/Plan.md"
        );
    }

    #[test]
    fn adversarial_characters_that_would_change_the_meaning_of_a_bare_destination() {
        // `#` ends the path and starts an anchor, `?` starts a query, and a
        // backslash is a separator to some readers. A bare link has to carry
        // them as percent-escapes.
        let wrong: Vec<(String, String)> = [
            ("C#1.md", "C%231.md"),
            ("q?.md", "q%3F.md"),
            ("a\\b.md", "a%5Cb.md"),
        ]
        .into_iter()
        .filter_map(|(name, want)| {
            let got = express_link("x.md", "", name).unwrap();
            (got != want).then(|| (name.to_string(), got))
        })
        .collect();
        assert!(wrong.is_empty(), "not escaped: {wrong:?}");
    }

    /// `link_key` equal exactly when the vault answers one name for both paths:
    /// a vault holding only `held` resolves a link spelled `asked`'s key.
    #[test]
    fn the_link_key_matches_the_name_the_vault_resolves_by() {
        let cases = [
            ("docs/100%41.mdx", "docs/100%41.md", true),
            ("docs/B.mdx", "docs/b.MD", true),
            ("docs/C#1.mdx", "docs/C#1.md", true),
            ("docs/a.md", "docs/b.md", false),
            ("docs/a.md", "other/a.md", false),
        ];
        for (held, asked, same) in cases {
            let vault = Vault::build(
                std::path::PathBuf::from("/vault"),
                vec![Note::parse(held, "# held\n")],
            );
            let resolves = vault
                .resolve(&strip_markdown_extension(asked).to_lowercase(), None)
                .is_some_and(|found| found.path == held);
            assert_eq!(resolves, same, "{held} vs {asked}: vault disagrees");
            assert_eq!(link_key(held) == link_key(asked), same, "{held} vs {asked}");
        }
    }

    #[test]
    fn an_empty_destination_is_not_a_link_to_rewrite() {
        assert_eq!(express_link("", "docs", "a.md"), None);
        assert_eq!(express_link("<>", "docs", "a.md"), None);
    }
}
