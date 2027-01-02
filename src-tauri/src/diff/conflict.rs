// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use serde::{Deserialize, Serialize};
use std::borrow::Cow;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConflictResolutionChoice {
    Unresolved,
    AcceptOurs,
    AcceptTheirs,
    AcceptBothOursFirst,
    AcceptBothTheirsFirst,
    Custom(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictChunk {
    pub chunk_index: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub ours_label: String,
    pub ours_content: String,
    pub base_content: Option<String>, // Optional for diff3 format
    pub theirs_label: String,
    pub theirs_content: String,
    pub resolution: ConflictResolutionChoice,
    /// Per-line CRLF flags parallel to `ours_content`'s lines: true means the
    /// original physical line ended with `\r\n`. Absent/missing entries mean
    /// LF. Contents themselves stay LF-normalized so the wire format is
    /// unchanged.
    #[serde(default)]
    pub ours_crlf: Vec<bool>,
    /// Per-line CRLF flags parallel to `theirs_content`'s lines.
    #[serde(default)]
    pub theirs_crlf: Vec<bool>,
    /// Per-line CRLF flags parallel to `base_content`'s lines.
    #[serde(default)]
    pub base_crlf: Option<Vec<bool>>,
    /// The file's local EOL convention around this conflict: the terminator
    /// kind of the last line preceding the conflict, falling back to the
    /// closing marker's own terminator, then to the document-wide hint.
    /// Used when this chunk must synthesize lines (Custom insertion, preview
    /// marker blocks).
    #[serde(default)]
    pub local_crlf: bool,
    /// The common ancestor's lines, for a file whose own markers leave them out
    /// (Git's default style). Only to be read: rendering ignores it, so neither
    /// the preview nor a saved file gains a section the file does not have.
    #[serde(default)]
    pub stage_base: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileSegment {
    Normal(String),
    /// Boxed: ConflictChunk dwarfs the string variant, keeping `FileSegment`
    /// cheap to move through the parser's segment buffer.
    Conflict(Box<ConflictChunk>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictDocument {
    pub file_path: String,
    pub segments: Vec<FileSegment>,
    pub total_conflicts: usize,
    /// Hint that the file contains CRLF somewhere. Rendering no longer uses
    /// this to rewrite every line — EOLs are tracked per line instead — but
    /// the flag stays part of the serialized shape.
    #[serde(default)]
    pub crlf: bool,
    /// The file ended with a newline; render_resolved preserves that.
    #[serde(default)]
    pub trailing_newline: bool,
    /// Terminator kind (`true` = CRLF) of the file's final line. Only used
    /// to synthesize a trailing newline when every resolved line vanished.
    #[serde(default)]
    pub final_crlf: bool,
    /// Per-Normal-segment per-line CRLF flags, parallel to the `Normal`
    /// variants in `segments`: entry k holds the flags for the k-th Normal
    /// segment's lines (true = that physical line ended with `\r\n`).
    #[serde(default)]
    pub normal_crlf_flags: Vec<Vec<bool>>,
    /// Malformed marker regions are retained for recovery but cannot be saved.
    #[serde(default)]
    pub diagnostics: Vec<String>,
    #[serde(default = "default_marker_size")]
    pub marker_size: usize,
}

fn default_marker_size() -> usize {
    7
}

pub const MAX_CONFLICT_TEXT_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_CONFLICT_CHUNKS: usize = 2000;

/// Git markers have an entire run followed by whitespace/a label. Operators
/// such as `<<<<<<<value` and Markdown underline rules are ordinary content.
fn marker(line: &str, minimum: usize) -> Option<(u8, usize)> {
    let first = *line.as_bytes().first()?;
    if !matches!(first, b'<' | b'>' | b'|' | b'=') {
        return None;
    }
    let width = line.bytes().take_while(|byte| *byte == first).count();
    if width < minimum {
        return None;
    }
    let tail = &line[width..];
    if first == b'=' {
        return tail.is_empty().then_some((first, width));
    }
    (tail.is_empty() || tail.starts_with(' ') || tail.starts_with('\t')).then_some((first, width))
}

/// How a text file may be written: bytes per character, and whether the highest
/// comes first. One byte covers UTF-8, Latin-1 and the like, and the markers Git
/// itself writes into any file. An editor saves UTF-16 and UTF-32 ones two or
/// four bytes wide, with or without a byte order mark.
const ENCODINGS: [(usize, bool); 5] = [(1, false), (2, false), (2, true), (4, false), (4, true)];

/// The lines of `content`, read as characters of `width` bytes, that are markers.
fn marker_lines(
    content: &[u8],
    marker_size: usize,
    (width, big_endian): (usize, bool),
) -> Vec<&[u8]> {
    let mut found = Vec::new();
    let end = content.len() / width;
    let ascii = |at: usize| -> Option<u8> {
        let unit = content.get(at * width..(at + 1) * width)?;
        let low = if big_endian { width - 1 } else { 0 };
        let zero = |(i, byte): (usize, &u8)| i == low || *byte == 0;
        unit.iter().enumerate().all(zero).then_some(unit[low])
    };
    let byte_order_mark: &[u8] = match (width, big_endian) {
        (1, _) => b"\xEF\xBB\xBF",
        (2, false) => b"\xFF\xFE",
        (2, true) => b"\xFE\xFF",
        (_, false) => b"\xFF\xFE\0\0",
        (_, true) => b"\0\0\xFE\xFF",
    };
    let mut line = if content.starts_with(byte_order_mark) {
        byte_order_mark.len() / width
    } else {
        0
    };
    while line < end {
        let newline = (line..end).find(|&at| ascii(at) == Some(b'\n'));
        if let Some(kind @ (b'<' | b'>' | b'|')) = ascii(line) {
            let after = (line..end)
                .find(|&at| ascii(at) != Some(kind))
                .unwrap_or(end);
            let ends = match ascii(after) {
                Some(b' ' | b'\t' | b'\n') => true,
                Some(b'\r') => ascii(after + 1) == Some(b'\n'),
                _ => after == end,
            };
            if ends && after - line >= marker_size {
                found.push(&content[line * width..newline.unwrap_or(end) * width]);
            }
        }
        line = newline.map_or(end, |newline| newline + 1);
    }
    found
}

fn marker_diagnostics(content: &str, minimum: usize) -> Vec<String> {
    let mut state: Option<(usize, u8, usize)> = None;
    let mut errors = Vec::new();
    for (index, raw) in content.split_inclusive('\n').enumerate() {
        let Some((kind, width)) = marker(split_line_eol(raw).0, minimum) else {
            continue;
        };
        match (state, kind) {
            (None, b'<') => state = Some((width, b'<', index + 1)),
            (Some((size, b'<', start)), b'|') if size == width => state = Some((size, b'|', start)),
            (Some((size, b'<' | b'|', start)), b'=') if size == width => {
                state = Some((size, b'=', start))
            }
            (Some((size, b'=', _)), b'>') if size == width => state = None,
            (None, b'=') => {} // A heading outside a conflict is legitimate.
            _ => errors.push(format!("Malformed conflict marker at line {}", index + 1)),
        }
        if errors.len() >= 100 {
            errors.push("Additional marker diagnostics omitted; fix this file externally".into());
            break;
        }
    }
    if let Some((_, _, start)) = state {
        errors.push(format!("Unclosed conflict starting at line {start}"));
    }
    errors
}

/// Splits a raw physical line (possibly still carrying its `\r\n` or `\n`
/// terminator) into its display content and the terminator kind it carried.
/// `None` means the line had no terminator — only legal for the very last
/// physical line of a file that does not end with a newline.
fn split_line_eol(raw: &str) -> (&str, Option<bool>) {
    if let Some(body) = raw.strip_suffix("\r\n") {
        (body, Some(true))
    } else if let Some(body) = raw.strip_suffix('\n') {
        (body, Some(false))
    } else {
        (raw, None)
    }
}

pub struct ConflictResolver;

impl ConflictResolver {
    pub fn parse_checked(file_path: &str, content: &str) -> Result<ConflictDocument, &'static str> {
        Self::parse_checked_with_marker_size(file_path, content, 7)
    }
    pub fn parse_checked_with_marker_size(
        file_path: &str,
        content: &str,
        marker_size: usize,
    ) -> Result<ConflictDocument, &'static str> {
        if !(1..=256).contains(&marker_size) {
            return Err(
                "Unsupported conflict-marker-size; choose a complete side or resolve externally",
            );
        }
        if content.len() > MAX_CONFLICT_TEXT_BYTES
            || content.bytes().filter(|b| *b == b'\n').count() > 100_000
        {
            return Err("Conflict text exceeds the 4 MiB / 100,000 line editor limit; use whole-file choices or an external editor");
        }
        let doc = Self::parse_with_marker_size(file_path, content, marker_size);
        if doc.total_conflicts > MAX_CONFLICT_CHUNKS {
            return Err("File exceeds the 2,000 conflict editor limit; use whole-file choices or an external editor");
        }
        Ok(doc)
    }
    /// Parses a file containing standard Git conflict markers into structured editable chunks.
    /// Hardened against malformed, unclosed, or corrupt conflict sections.
    ///
    /// Line endings are recorded per physical line so resolution never has to
    /// guess a document-wide convention.
    pub fn parse(file_path: &str, content: &str) -> ConflictDocument {
        Self::parse_with_marker_size(file_path, content, 7)
    }
    fn parse_with_marker_size(
        file_path: &str,
        content: &str,
        marker_size: usize,
    ) -> ConflictDocument {
        let mut segments = Vec::new();
        let mut normal_crlf_flags: Vec<Vec<bool>> = Vec::new();
        let mut current_normal: Vec<String> = Vec::new();
        let mut current_normal_flags: Vec<bool> = Vec::new();
        let mut total_conflicts = 0;
        let crlf_hint = content.contains("\r\n");
        let trailing_newline = content.ends_with('\n');

        // Physical lines, each still carrying its original terminator
        // (except a final unterminated line when the file lacks one).
        let physical: Vec<&str> = content.split_inclusive('\n').collect();
        // Terminator kind of the most recently consumed physical line.
        let mut last_term: Option<bool> = None;
        let mut chunk_index = 0;

        let mut lines = physical.iter().enumerate().peekable();

        while let Some((line_idx, raw)) = lines.next() {
            let (text, _term) = split_line_eol(raw);
            if matches!(marker(text, marker_size), Some((b'<', _))) {
                // The reference EOL for synthesized lines is the terminator
                // of the line immediately preceding the conflict.
                let prev_term = last_term;
                // The marker line itself becomes the most recently consumed
                // line from here on.
                last_term = _term;

                // Flush preceding normal lines
                if !current_normal.is_empty() {
                    normal_crlf_flags.push(std::mem::take(&mut current_normal_flags));
                    segments.push(FileSegment::Normal(current_normal.join("\n")));
                    current_normal.clear();
                }

                let ours_label = text.trim_start_matches('<').trim().to_string();
                // Every scanned line is kept verbatim so the unclosed-marker
                // recovery below can replay the region without losing the
                // separator lines it consumed along the way.
                let mut raw_scanned: Vec<(&str, Option<bool>)> = Vec::new();
                let mut ours_lines: Vec<&str> = Vec::new();
                let mut ours_flags: Vec<bool> = Vec::new();
                let mut base_lines: Option<(Vec<&str>, Vec<bool>)> = None;
                let mut theirs_lines: Vec<&str> = Vec::new();
                let mut theirs_flags: Vec<bool> = Vec::new();
                let theirs_label_cell = std::cell::RefCell::new(String::new());
                let mut closed_raw: Option<&&str> = None;
                let chunk_start = line_idx + 1;
                let mut chunk_end = chunk_start;

                let mut in_base = false;
                let mut in_theirs = false;
                let mut closed = false;
                for (inner_idx, inner_raw) in lines.by_ref() {
                    chunk_end = inner_idx + 1;
                    let (inner_text, inner_term) = split_line_eol(inner_raw);
                    last_term = inner_term;
                    raw_scanned.push((inner_text, inner_term));
                    if matches!(marker(inner_text, marker_size), Some((b'|', _))) {
                        in_base = true;
                        base_lines = Some((Vec::new(), Vec::new()));
                    } else if matches!(marker(inner_text, marker_size), Some((b'=', _))) {
                        in_base = false;
                        in_theirs = true;
                    } else if matches!(marker(inner_text, marker_size), Some((b'>', _))) {
                        theirs_label_cell
                            .borrow_mut()
                            .push_str(inner_text.trim_start_matches('>').trim());
                        closed_raw = Some(inner_raw);
                        closed = true;
                        break;
                    } else if in_theirs {
                        theirs_lines.push(inner_text);
                        if let Some(term) = inner_term {
                            theirs_flags.push(term);
                        }
                    } else if in_base {
                        if let Some((b, bf)) = base_lines.as_mut() {
                            b.push(inner_text);
                            if let Some(term) = inner_term {
                                bf.push(term);
                            }
                        }
                    } else {
                        ours_lines.push(inner_text);
                        if let Some(term) = inner_term {
                            ours_flags.push(term);
                        }
                    }
                }

                if closed {
                    total_conflicts += 1;
                    let theirs_label = theirs_label_cell.into_inner();
                    // Reference EOL: preceding line's terminator, else the
                    // closing marker's own terminator, else the doc hint.
                    let local_crlf = prev_term.unwrap_or_else(|| {
                        match closed_raw.and_then(|raw| split_line_eol(raw).1) {
                            Some(term) => term,
                            None => crlf_hint,
                        }
                    });
                    let (base_content, base_crlf) = match base_lines {
                        Some((b, f)) => (Some(b.join("\n")), Some(f)),
                        None => (None, None),
                    };
                    segments.push(FileSegment::Conflict(Box::new(ConflictChunk {
                        chunk_index,
                        start_line: chunk_start,
                        end_line: chunk_end,
                        ours_label,
                        ours_content: ours_lines.join("\n"),
                        ours_crlf: ours_flags,
                        base_content,
                        base_crlf,
                        theirs_label,
                        theirs_content: theirs_lines.join("\n"),
                        theirs_crlf: theirs_flags,
                        resolution: ConflictResolutionChoice::Unresolved,
                        local_crlf,
                        stage_base: None,
                    })));
                    chunk_index += 1;
                } else {
                    // Unclosed marker recovery: replay every scanned line
                    // verbatim (separators included) after the opening marker
                    // so the "prevent data loss" path is a true passthrough.
                    current_normal.push(text.to_string());
                    if let Some(term) = _term {
                        current_normal_flags.push(term);
                    }
                    for (scanned_text, scanned_term) in raw_scanned {
                        current_normal.push(scanned_text.to_string());
                        if let Some(term) = scanned_term {
                            current_normal_flags.push(term);
                        }
                    }
                    segments.push(FileSegment::Normal(current_normal.join("\n")));
                    normal_crlf_flags.push(std::mem::take(&mut current_normal_flags));
                    current_normal.clear();
                }
            } else {
                current_normal.push(text.to_string());
                if let Some(term) = _term {
                    current_normal_flags.push(term);
                }
                last_term = _term;
            }
        }

        if !current_normal.is_empty() {
            segments.push(FileSegment::Normal(current_normal.join("\n")));
            normal_crlf_flags.push(current_normal_flags);
        }

        let final_crlf = if trailing_newline {
            last_term.unwrap_or(crlf_hint)
        } else {
            false
        };

        ConflictDocument {
            file_path: file_path.to_string(),
            segments,
            total_conflicts,
            crlf: crlf_hint,
            trailing_newline,
            final_crlf,
            normal_crlf_flags,
            diagnostics: marker_diagnostics(content, marker_size),
            marker_size,
        }
    }

    /// Whether `doc` holds the same lines as `merged` on both sides, however the
    /// two cut their conflicts. False once somebody has edited the file.
    pub(crate) fn same_sides(doc: &ConflictDocument, merged: &ConflictDocument) -> bool {
        doc.diagnostics.is_empty()
            && merged.diagnostics.is_empty()
            && [false, true].into_iter().all(|theirs| {
                let (file, git) = (SideView::of(doc, theirs), SideView::of(merged, theirs));
                file.lines.len() == git.lines.len()
                    && file.lines.iter().zip(&git.lines).all(|(a, b)| a.0 == b.0)
            })
    }

    /// Fills `stage_base` from `merged`, Git's own merge of the same three
    /// versions with the ancestor written out.
    ///
    /// The two styles do not always cut a conflict in the same places, and the
    /// file may have been edited since. So a block gets an ancestor only when
    /// exactly one block of `merged` holds the same lines at the same place of
    /// both sides, with nothing different before it or nothing different after
    /// it. Any other block gets none: a wrong ancestor is worse than none.
    pub fn fill_stage_bases(doc: &mut ConflictDocument, merged: &ConflictDocument) {
        if !doc.diagnostics.is_empty() || !merged.diagnostics.is_empty() {
            return;
        }
        let bases: Vec<Option<String>> = {
            let sides = [false, true].map(|theirs| {
                let (ours, git) = (SideView::of(doc, theirs), SideView::of(merged, theirs));
                let same = |(a, b): &(&SideLine<'_>, &SideLine<'_>)| a.0 == b.0;
                let before = ours.lines.iter().zip(&git.lines).take_while(same).count();
                let after = ours
                    .lines
                    .iter()
                    .rev()
                    .zip(git.lines.iter().rev())
                    .take_while(same)
                    .count();
                (ours, git, before, after)
            });
            let matches = |block: usize, candidate: usize| {
                sides.iter().all(|(ours, git, before, after)| {
                    let (start, end) = ours.blocks[block];
                    let (git_start, git_end) = git.blocks[candidate];
                    let from_end = (ours.lines.len() - start, ours.lines.len() - end);
                    let git_from_end = (git.lines.len() - git_start, git.lines.len() - git_end);
                    ((start, end) == (git_start, git_end) && end <= *before)
                        || (from_end == git_from_end && from_end.0 <= *after)
                })
            };
            let ancestors: Vec<Option<&String>> = merged
                .segments
                .iter()
                .filter_map(|segment| match segment {
                    FileSegment::Conflict(chunk) => Some(chunk.base_content.as_ref()),
                    FileSegment::Normal(_) => None,
                })
                .collect();
            (0..sides[0].0.blocks.len())
                .map(|block| {
                    let mut found = (0..ancestors.len()).filter(|&at| matches(block, at));
                    match (found.next(), found.next()) {
                        (Some(at), None) => ancestors[at].cloned(),
                        _ => None,
                    }
                })
                .collect()
        };
        let chunks = doc.segments.iter_mut().filter_map(|segment| match segment {
            FileSegment::Conflict(chunk) => Some(chunk),
            FileSegment::Normal(_) => None,
        });
        for (chunk, base) in chunks.zip(bases) {
            if chunk.base_content.is_none() {
                chunk.stage_base = base;
            }
        }
    }

    /// Whether a line of `content` could be taken for a marker `width` wide.
    pub fn has_marker_line(content: &str, width: usize) -> bool {
        content.lines().any(|line| marker(line, width).is_some())
    }

    /// Reassembles the resolved file. Unresolved chunks are an error — saving
    /// a half-resolved file is how conflict markers leak into commits.
    ///
    /// EOL contract: every preserved line re-emits with its original line
    /// ending; selections reuse stored lines verbatim; Custom insertions use
    /// the conflict's `local_crlf` convention. The output ends with a newline
    /// iff the original file did.
    pub fn render_resolved(doc: &ConflictDocument) -> Result<String, &'static str> {
        if !doc.diagnostics.is_empty() {
            return Err("Malformed conflict markers must be repaired before saving");
        }
        let output = Self::render_document(doc, false)?;
        Self::validate_marker_free(&output, doc.marker_size)?;
        Ok(output)
    }

    /// A bounded caller can validate a complete external resolution without
    /// allocating the interactive editor's segment/line representation.
    pub fn validate_marker_free(content: &str, marker_size: usize) -> Result<(), &'static str> {
        Self::validate_bytes_marker_free(content.as_bytes(), marker_size)
    }

    /// Refuses content with a whole marker line, whatever its encoding.
    ///
    /// Inspects the result itself, including unchanged regions and pasted custom
    /// text, so neither a forged wire document nor a `-diff` attribute, which
    /// silences `git diff --check`, can suppress it. A marker is a run of at
    /// least `marker_size` at the start of a line, then a space, a tab or the end
    /// of the line; binary data that merely contains the characters is not one.
    pub fn validate_bytes_marker_free(
        content: &[u8],
        marker_size: usize,
    ) -> Result<(), &'static str> {
        if !(1..=256).contains(&marker_size) {
            return Err("Invalid conflict marker width");
        }
        if ENCODINGS
            .into_iter()
            .any(|encoding| !marker_lines(content, marker_size, encoding).is_empty())
        {
            return Err("Resolution still contains conflict markers; repair them before saving");
        }
        Ok(())
    }

    /// Whether every marker line of `side` was in `base` already, in the same
    /// order: text the file is about, such as a test that writes out a conflict,
    /// rather than something a merge left behind.
    pub fn marker_lines_are_in_base(base: &[u8], side: &[u8], marker_size: usize) -> bool {
        ENCODINGS.into_iter().all(|encoding| {
            let mut base = marker_lines(base, marker_size, encoding).into_iter();
            marker_lines(side, marker_size, encoding)
                .into_iter()
                .all(|line| base.any(|known| known == line))
        })
    }

    /// Preview: resolved chunks become their chosen content; unresolved chunks
    /// keep standard conflict markers so the editor can show a live file
    /// without failing the render.
    pub fn render_preview(doc: &ConflictDocument) -> Result<String, &'static str> {
        Self::render_document(doc, true)
    }

    fn render_document(
        doc: &ConflictDocument,
        allow_unresolved: bool,
    ) -> Result<String, &'static str> {
        if !(1..=256).contains(&doc.marker_size) {
            return Err("Invalid conflict marker width");
        }
        let mut count = 0;
        let mut bytes = doc.file_path.len();
        let mut line_count = 0usize;
        let mut flags = doc
            .normal_crlf_flags
            .iter()
            .fold(0usize, |sum, row| sum.saturating_add(row.len()));
        if doc.normal_crlf_flags.len() > 100_000 || doc.diagnostics.len() > 102 {
            return Err("Conflict metadata exceeds the editor limit");
        }
        for diagnostic in &doc.diagnostics {
            bytes = bytes.saturating_add(diagnostic.len());
        }
        for segment in &doc.segments {
            match segment {
                FileSegment::Normal(text) => {
                    bytes = bytes.saturating_add(text.len());
                    line_count = line_count
                        .saturating_add(text.bytes().filter(|byte| *byte == b'\n').count() + 1);
                }
                FileSegment::Conflict(chunk) => {
                    if chunk.chunk_index != count {
                        return Err("Invalid conflict chunk identity");
                    }
                    count += 1;
                    bytes = bytes
                        .saturating_add(chunk.ours_content.len())
                        .saturating_add(chunk.theirs_content.len())
                        .saturating_add(chunk.base_content.as_ref().map_or(0, String::len));
                    bytes = bytes
                        .saturating_add(chunk.ours_label.len())
                        .saturating_add(chunk.theirs_label.len())
                        .saturating_add(doc.marker_size * 4 + 32);
                    flags = flags
                        .saturating_add(chunk.ours_crlf.len())
                        .saturating_add(chunk.theirs_crlf.len())
                        .saturating_add(chunk.base_crlf.as_ref().map_or(0, Vec::len));
                    for text in [&chunk.ours_content, &chunk.theirs_content]
                        .into_iter()
                        .chain(chunk.base_content.iter())
                    {
                        line_count = line_count
                            .saturating_add(text.bytes().filter(|byte| *byte == b'\n').count() + 1);
                    }
                    if let ConflictResolutionChoice::Custom(text) = &chunk.resolution {
                        bytes = bytes.saturating_add(text.len());
                        line_count = line_count
                            .saturating_add(text.bytes().filter(|byte| *byte == b'\n').count() + 1);
                    }
                }
            }
        }
        if count != doc.total_conflicts {
            return Err("Invalid conflict count");
        }
        if count > MAX_CONFLICT_CHUNKS
            || bytes > MAX_CONFLICT_TEXT_BYTES * 2
            || doc.segments.len() > 100_000
            || flags > 100_000
            || line_count > 100_000
        {
            return Err("Conflict document exceeds the editor limit");
        }
        // Each emitted line paired with its own EOL convention. Every line
        // gets a terminator except possibly the final one, which is
        // terminated iff the original file ended with a newline.
        let mut lines: Vec<(Cow<'_, str>, bool)> = Vec::new();
        let mut normal_idx = 0usize;

        for seg in &doc.segments {
            match seg {
                FileSegment::Normal(text) => {
                    let flags: &[bool] = doc
                        .normal_crlf_flags
                        .get(normal_idx)
                        .map(|v| v.as_slice())
                        .unwrap_or(&[]);
                    normal_idx += 1;
                    push_lf_block(&mut lines, text, flags);
                }
                FileSegment::Conflict(chunk) => match &chunk.resolution {
                    ConflictResolutionChoice::Unresolved => {
                        if !allow_unresolved {
                            return Err("Cannot render document with unresolved conflict chunks");
                        }
                        push_unresolved_markers(&mut lines, chunk, doc.marker_size);
                    }
                    ConflictResolutionChoice::AcceptOurs => {
                        push_lf_block(&mut lines, &chunk.ours_content, &chunk.ours_crlf);
                    }
                    ConflictResolutionChoice::AcceptTheirs => {
                        push_lf_block(&mut lines, &chunk.theirs_content, &chunk.theirs_crlf);
                    }
                    ConflictResolutionChoice::AcceptBothOursFirst => {
                        push_lf_block(&mut lines, &chunk.ours_content, &chunk.ours_crlf);
                        push_lf_block(&mut lines, &chunk.theirs_content, &chunk.theirs_crlf);
                    }
                    ConflictResolutionChoice::AcceptBothTheirsFirst => {
                        push_lf_block(&mut lines, &chunk.theirs_content, &chunk.theirs_crlf);
                        push_lf_block(&mut lines, &chunk.ours_content, &chunk.ours_crlf);
                    }
                    ConflictResolutionChoice::Custom(custom_text) => {
                        for line in normalize_custom_lines(custom_text) {
                            lines.push((Cow::Owned(line), chunk.local_crlf));
                        }
                    }
                },
            }
        }

        let mut out = String::new();
        let total = lines.len();
        for (i, (text, crlf)) in lines.iter().enumerate() {
            if out.len().saturating_add(text.len()).saturating_add(2) > MAX_CONFLICT_TEXT_BYTES * 2
            {
                return Err("Resolved output exceeds the editor limit");
            }
            out.push_str(text);
            if i + 1 < total || doc.trailing_newline {
                out.push_str(if *crlf { "\r\n" } else { "\n" });
            }
        }
        // Degenerate case: the file ended with a newline but every resolved
        // line vanished. Restore the newline using the original final EOL.
        if doc.trailing_newline && out.is_empty() {
            out.push_str(if doc.final_crlf { "\r\n" } else { "\n" });
        }
        Ok(out)
    }
}

/// A line's text and whether it ends with CRLF, as [`push_lf_block`] writes it.
type SideLine<'a> = (Cow<'a, str>, bool);

/// The file with one side taken in every conflict, and where each conflict's
/// lines (start, end) sit in it.
struct SideView<'a> {
    lines: Vec<SideLine<'a>>,
    blocks: Vec<(usize, usize)>,
}

impl<'a> SideView<'a> {
    fn of(doc: &'a ConflictDocument, theirs: bool) -> Self {
        let mut lines = Vec::new();
        let mut blocks = Vec::new();
        let mut normal_flags = doc.normal_crlf_flags.iter();
        for segment in &doc.segments {
            match segment {
                FileSegment::Normal(text) => {
                    let flags = normal_flags.next().map_or(&[][..], Vec::as_slice);
                    push_lf_block(&mut lines, text, flags);
                }
                FileSegment::Conflict(chunk) => {
                    let start = lines.len();
                    if theirs {
                        push_lf_block(&mut lines, &chunk.theirs_content, &chunk.theirs_crlf);
                    } else {
                        push_lf_block(&mut lines, &chunk.ours_content, &chunk.ours_crlf);
                    }
                    blocks.push((start, lines.len()));
                }
            }
        }
        Self { lines, blocks }
    }
}

/// Appends an LF-normalized block (segment or selection content) to the line
/// list, pairing each line with its recorded per-line CRLF flag. Missing flag
/// entries mean LF.
fn push_lf_block<'a>(lines: &mut Vec<(Cow<'a, str>, bool)>, content: &'a str, flags: &[bool]) {
    if content.is_empty() && flags.is_empty() {
        return;
    }
    let mut parts: Vec<&str> = content.split('\n').collect();
    // Texts written before per-line EOL tracking may carry their own final
    // terminator; its phantom empty piece must not become a blank line. Real
    // trailing blank lines are backed by a flag entry, which keeps them.
    if content.ends_with('\n') && flags.len() < parts.len() {
        parts.pop();
    }
    for (i, line) in parts.iter().enumerate() {
        let crlf = flags.get(i).copied().unwrap_or(false);
        lines.push((Cow::Borrowed(line), crlf));
    }
}

/// Rebuilds the standard conflict marker block for previews, using the
/// chunk's local EOL convention for synthesized lines.
fn push_unresolved_markers<'a>(
    lines: &mut Vec<(Cow<'a, str>, bool)>,
    chunk: &'a ConflictChunk,
    marker_size: usize,
) {
    let eol = chunk.local_crlf;
    lines.push((
        Cow::Owned(format!("{} {}", "<".repeat(marker_size), chunk.ours_label)),
        eol,
    ));
    push_lf_block(lines, &chunk.ours_content, &chunk.ours_crlf);
    if let Some(base) = &chunk.base_content {
        lines.push((Cow::Owned(format!("{} base", "|".repeat(marker_size))), eol));
        let flags = chunk.base_crlf.as_deref().unwrap_or(&[]);
        push_lf_block(lines, base, flags);
    }
    lines.push((Cow::Owned("=".repeat(marker_size)), eol));
    push_lf_block(lines, &chunk.theirs_content, &chunk.theirs_crlf);
    lines.push((
        Cow::Owned(format!(
            "{} {}",
            ">".repeat(marker_size),
            chunk.theirs_label
        )),
        eol,
    ));
}

/// Normalizes user-provided Custom text into logical lines without
/// terminators: `\r\n` pairs collapse, and an explicit trailing newline ends
/// the last line instead of introducing a phantom blank line. Callers attach
/// the conflict's local EOL to each returned line.
fn normalize_custom_lines(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut pieces: Vec<&str> = text.split('\n').collect();
    if text.ends_with('\n') {
        pieces.pop();
    }
    pieces
        .into_iter()
        .map(|p| p.trim_suffix('\r').to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ancestors `doc` shows once `merged`, the same merge in diff3 style,
    /// has been matched to it.
    fn stage_bases(doc: &str, merged: &str) -> Vec<Option<String>> {
        let mut doc = ConflictResolver::parse("f", doc);
        ConflictResolver::fill_stage_bases(&mut doc, &ConflictResolver::parse("f", merged));
        doc.segments
            .into_iter()
            .filter_map(|segment| match segment {
                FileSegment::Conflict(chunk) => Some(chunk.stage_base),
                FileSegment::Normal(_) => None,
            })
            .collect()
    }

    /// One conflict per `(ours, base, theirs)`, one unchanged line around each.
    fn conflicts(blocks: &[(&str, &str, &str)], diff3: bool) -> String {
        let mut out = String::from("top\n");
        for (ours, base, theirs) in blocks {
            let base = if diff3 {
                format!("||||||| base\n{base}")
            } else {
                String::new()
            };
            out.push_str(&format!(
                "<<<<<<< a\n{ours}{base}=======\n{theirs}>>>>>>> b\nkeep\n"
            ));
        }
        out
    }

    #[test]
    fn stage_bases_come_from_the_block_at_the_same_place() {
        // The first two blocks have the same sides and different ancestors, so
        // only the place tells them apart. The third had an empty ancestor.
        let blocks = [
            ("x\n", "one\n", "y\n"),
            ("x\n", "two\n\n", "y\n"),
            ("new\n", "", "other\n"),
        ];
        assert_eq!(
            stage_bases(&conflicts(&blocks, false), &conflicts(&blocks, true)),
            [
                Some("one".into()),
                Some("two\n".into()),
                Some(String::new())
            ]
        );
        // The line endings of a checkout are not a difference.
        assert_eq!(
            stage_bases(
                &conflicts(&blocks[..1], false).replace('\n', "\r\n"),
                &conflicts(&blocks[..1], true)
            ),
            [Some("one".into())]
        );
    }

    #[test]
    fn stage_bases_are_left_out_where_the_blocks_do_not_line_up() {
        let blocks = [
            ("x\n", "one\n", "y\n"),
            ("x\n", "two\n", "y\n"),
            ("z\n", "three\n", "w\n"),
        ];
        let merged = conflicts(&blocks, true);
        // Git's default style took the shared first line out of the block.
        assert_eq!(
            stage_bases(
                "top\nsame\n<<<<<<< a\nx\n=======\ny\n>>>>>>> b\nkeep\n",
                &conflicts(&[("same\nx\n", "one\n", "same\ny\n")], true)
            ),
            [None]
        );
        // Somebody resolved the first block by hand with text of their own: the
        // blocks after it still line up from the end.
        let edited = conflicts(&blocks, false).replacen(
            "<<<<<<< a\nx\n=======\ny\n>>>>>>> b\n",
            "mine\nmine\n",
            1,
        );
        assert_eq!(
            stage_bases(&edited, &merged),
            [Some("two".into()), Some("three".into())]
        );
        // With an edit on both sides of it, nothing proves which block it was.
        assert_eq!(
            stage_bases(&format!("{edited}more\n"), &merged),
            [None, None]
        );
        // Text inside the block changed.
        assert_eq!(
            stage_bases(
                &conflicts(&[("edited\n", "", "y\n")], false),
                &conflicts(&blocks[..1], true)
            ),
            [None]
        );
    }

    #[test]
    fn a_stage_base_never_reaches_the_rendered_file() {
        let blocks = [("x\n", "one\n", "y\n")];
        let content = conflicts(&blocks, false);
        let mut doc = ConflictResolver::parse("f", &content);
        let merged = ConflictResolver::parse("f", &conflicts(&blocks, true));
        ConflictResolver::fill_stage_bases(&mut doc, &merged);
        assert!(
            matches!(&doc.segments[1], FileSegment::Conflict(chunk) if chunk.stage_base.is_some())
        );
        assert_eq!(ConflictResolver::render_preview(&doc).unwrap(), content);

        // A file that names the ancestor itself keeps its own.
        let mut doc = merged.clone();
        ConflictResolver::fill_stage_bases(&mut doc, &merged);
        assert_eq!(doc, merged);
    }

    #[test]
    fn test_unclosed_conflict_marker_safety() {
        let unclosed = "fn test() {\n<<<<<<< HEAD\n    println!(\"Ours\");\n";
        let doc = ConflictResolver::parse("broken.rs", unclosed);
        assert_eq!(doc.total_conflicts, 0);
        assert_eq!(doc.segments.len(), 2);
        if let FileSegment::Normal(ref text) = doc.segments[1] {
            assert!(text.contains("<<<<<<< HEAD"));
        }
    }

    /// Regression (audit E1): the unclosed-recovery path consumed the
    /// `|||||||` and `=======` separator lines while scanning and dropped
    /// them from the recovered text, corrupting a file it promised to protect.
    #[test]
    fn unclosed_recovery_preserves_separator_lines_verbatim() {
        let unclosed = "<<<<<<< HEAD\nours line\n||||||| merged common ancestors\nbase line\n=======\ntheirs line\n";
        let doc = ConflictResolver::parse("broken.txt", unclosed);
        assert_eq!(doc.total_conflicts, 0);
        assert_eq!(doc.segments.len(), 1);
        if let FileSegment::Normal(ref text) = doc.segments[0] {
            for expected in [
                "<<<<<<< HEAD",
                "ours line",
                "||||||| merged common ancestors",
                "base line",
                "=======",
                "theirs line",
            ] {
                assert!(
                    text.contains(expected),
                    "recovered text lost {expected:?}:\n{text}"
                );
            }
        }
        // Round-trip must be byte-identical: recovery is a passthrough.
        if let FileSegment::Normal(ref text) = doc.segments[0] {
            assert_eq!(text.trim_end_matches('\n'), unclosed.trim_end_matches('\n'));
        }
    }

    /// Regression (audit E2): resolving one conflict in a CRLF file used to
    /// rewrite every line ending to LF; the document now records the file's
    /// convention and render_resolved restores it.
    #[test]
    fn render_resolved_preserves_crlf_and_trailing_newline() {
        let crlf =
            "head\r\n<<<<<<< HEAD\r\nours\r\n=======\r\ntheirs\r\n>>>>>>> branch\r\ntail\r\n";
        let mut doc = ConflictResolver::parse("f.txt", crlf);
        assert_eq!(doc.total_conflicts, 1);
        assert!(doc.crlf, "CRLF convention must be detected");
        assert!(doc.trailing_newline, "trailing newline flag must be set");
        if let Some(FileSegment::Conflict(ref mut chunk)) = doc.segments.get_mut(1) {
            chunk.resolution = ConflictResolutionChoice::AcceptOurs;
        } else {
            panic!("second segment should be the conflict chunk");
        }
        let out = ConflictResolver::render_resolved(&doc).unwrap();
        assert_eq!(
            out, "head\r\nours\r\ntail\r\n",
            "untouched lines keep CRLF and the final newline survives"
        );
    }

    /// A file with no trailing newline must not gain one just because it was
    /// parsed and reassembled.
    #[test]
    fn render_resolved_preserves_missing_final_newline() {
        let content = "a\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> b\nc";
        let mut doc = ConflictResolver::parse("f.txt", content);
        assert!(!doc.trailing_newline);
        if let Some(FileSegment::Conflict(ref mut chunk)) = doc.segments.get_mut(1) {
            chunk.resolution = ConflictResolutionChoice::AcceptTheirs;
        }
        let out = ConflictResolver::render_resolved(&doc).unwrap();
        assert_eq!(out, "a\ntheirs\nc");
    }

    /// Regression (audit C1): one stray CRLF line in a mostly-LF file used to
    /// flip the document-wide `crlf` flag and rewrite EVERY line ending when
    /// a single conflict was resolved. Resolution must be surgical: only the
    /// replaced span changes; every preserved line keeps its own original EOL.
    #[test]
    fn mixed_eol_resolution_rewrites_only_the_conflict_span() {
        let content = "head-one\nhead-two\r\ntail\n<<<<<<< HEAD\nours line\n=======\ntheirs line\n>>>>>>> feature\nend-one\nend-two\r\n";
        let mut doc = ConflictResolver::parse("mixed.txt", content);
        assert_eq!(doc.total_conflicts, 1);
        assert!(
            doc.crlf,
            "stray CRLF must still be reported by the hint flag"
        );
        if let Some(FileSegment::Conflict(ref mut chunk)) = doc.segments.get_mut(1) {
            chunk.resolution = ConflictResolutionChoice::AcceptTheirs;
        }
        let out = ConflictResolver::render_resolved(&doc).unwrap();
        assert_eq!(
            out,
            "head-one\nhead-two\r\ntail\ntheirs line\nend-one\nend-two\r\n",
            "lines outside the conflict span must be byte-identical, including the interior and trailing CRLF terminators"
        );
    }

    /// A CRLF-everywhere file must resolve exactly as it did under the old
    /// document-wide convention: untouched lines keep CRLF and the final
    /// newline survives.
    #[test]
    fn crlf_everywhere_resolution_semantics_unchanged() {
        let content = "a\r\n<<<<<<< HEAD\r\nours\r\n=======\r\ntheirs\r\n>>>>>>> b\r\nc\r\n";
        let mut doc = ConflictResolver::parse("f.txt", content);
        assert!(doc.crlf);
        if let Some(FileSegment::Conflict(ref mut chunk)) = doc.segments.get_mut(1) {
            chunk.resolution = ConflictResolutionChoice::AcceptBothOursFirst;
        }
        let out = ConflictResolver::render_resolved(&doc).unwrap();
        assert_eq!(out, "a\r\nours\r\ntheirs\r\nc\r\n");
    }

    #[test]
    fn render_preview_keeps_unresolved_markers_and_resolved_chunks() {
        let content = "head\n<<<<<<< HEAD\nours-a\n=======\ntheirs-a\n>>>>>>> branch\nmid\n<<<<<<< HEAD\nours-b\n=======\ntheirs-b\n>>>>>>> branch\ntail\n";
        let mut doc = ConflictResolver::parse("f.txt", content);
        assert_eq!(doc.total_conflicts, 2);
        if let Some(FileSegment::Conflict(ref mut chunk)) = doc.segments.get_mut(1) {
            chunk.resolution = ConflictResolutionChoice::AcceptOurs;
        }
        assert!(ConflictResolver::render_resolved(&doc).is_err());
        let preview = ConflictResolver::render_preview(&doc).unwrap();
        assert!(preview.contains("ours-a"));
        assert!(!preview.contains("theirs-a"));
        assert!(preview.contains("<<<<<<<"));
        assert!(preview.contains("theirs-b"));
        assert!(preview.contains(">>>>>>>"));
        assert!(preview.contains("head"));
        assert!(preview.contains("tail"));
    }

    /// Mixed-EOL file that does not end with a newline must come back
    /// without one, even though it contains CRLF lines.
    #[test]
    fn mixed_eol_no_trailing_newline_preserved() {
        let content = "a\nb\r\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> b\nc";
        let mut doc = ConflictResolver::parse("f.txt", content);
        assert!(!doc.trailing_newline);
        if let Some(FileSegment::Conflict(ref mut chunk)) = doc.segments.get_mut(1) {
            chunk.resolution = ConflictResolutionChoice::AcceptOurs;
        }
        let out = ConflictResolver::render_resolved(&doc).unwrap();
        assert_eq!(
            out, "a\nb\r\nours\nc",
            "no trailing newline may appear and the CRLF line stays CRLF"
        );
    }

    /// Custom insertion adopts the EOL of the last line preceding the
    /// conflict (here CRLF), while surrounding lines keep their own endings.
    #[test]
    fn custom_insertion_adopts_preceding_line_eol() {
        let content = "a\nb\r\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> b\ntail\n";
        let mut doc = ConflictResolver::parse("f.txt", content);
        if let Some(FileSegment::Conflict(ref mut chunk)) = doc.segments.get_mut(1) {
            chunk.resolution = ConflictResolutionChoice::Custom("x\ny".to_string());
        }
        let out = ConflictResolver::render_resolved(&doc).unwrap();
        assert_eq!(
            out, "a\nb\r\nx\r\ny\r\ntail\n",
            "custom lines end with the preceding line's EOL; tail keeps its own LF"
        );
    }

    /// A custom value that already ends with a newline must not gain a
    /// second one.
    #[test]
    fn custom_trailing_newline_not_doubled() {
        let content = "p\n<<<<<<< HEAD\no\n=======\nt\n>>>>>>> b\nq\n";
        let mut doc = ConflictResolver::parse("f.txt", content);
        if let Some(FileSegment::Conflict(ref mut chunk)) = doc.segments.get_mut(1) {
            chunk.resolution = ConflictResolutionChoice::Custom("z\n".to_string());
        }
        let out = ConflictResolver::render_resolved(&doc).unwrap();
        assert_eq!(out, "p\nz\nq\n");
    }

    /// parse → resolve → render → parse → render must be a fixed point for
    /// mixed-EOL content: re-rendering an already-resolved file changes
    /// nothing (no EOL drift across saves).
    #[test]
    fn round_trip_parse_render_idempotent_mixed_eol() {
        let content = "head-one\nhead-two\r\ntail\n<<<<<<< HEAD\nours line\n=======\ntheirs line\n>>>>>>> feature\nend-one\nend-two\r\n";
        let mut doc = ConflictResolver::parse("mixed.txt", content);
        if let Some(FileSegment::Conflict(ref mut chunk)) = doc.segments.get_mut(1) {
            chunk.resolution = ConflictResolutionChoice::AcceptTheirs;
        }
        let first = ConflictResolver::render_resolved(&doc).unwrap();

        let doc2 = ConflictResolver::parse("mixed.txt", &first);
        assert_eq!(doc2.total_conflicts, 0);
        let second = ConflictResolver::render_resolved(&doc2).unwrap();
        assert_eq!(second, first, "second render must be byte-identical");
    }

    /// The frontend round-trips parsed documents through JSON. A document
    /// serialized before the per-line EOL fields existed (no `crlf` flag
    /// vectors, no `local_crlf`, no `final_crlf`) must still deserialize and
    /// render — legacy payloads behave as all-LF.
    #[test]
    fn legacy_payload_without_eol_fields_still_round_trips() {
        let legacy = serde_json::json!({
            "file_path": "f.txt",
            "segments": [
                { "Normal": "head\n" },
                {
                    "Conflict": {
                        "chunk_index": 0,
                        "start_line": 2,
                        "end_line": 5,
                        "ours_label": "HEAD",
                        "ours_content": "ours",
                        "base_content": null,
                        "theirs_label": "b",
                        "theirs_content": "theirs",
                        "resolution": "AcceptOurs"
                    }
                },
                { "Normal": "tail" }
            ],
            "total_conflicts": 1,
            "crlf": false,
            "trailing_newline": true
        });
        let doc: ConflictDocument =
            serde_json::from_value(legacy).expect("legacy payload must deserialize");
        assert_eq!(doc.total_conflicts, 1);
        let out = ConflictResolver::render_resolved(&doc).unwrap();
        assert_eq!(
            out, "head\nours\ntail\n",
            "all-LF legacy semantics preserved"
        );
    }
}
