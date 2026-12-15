use serde::{Deserialize, Serialize};
use std::borrow::Cow;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConflictResolutionChoice {
    Unresolved,
    AcceptOurs,
    AcceptTheirs,
    AcceptBase,
    AcceptBothOursFirst,
    AcceptBothTheirsFirst,
    Custom(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConflictLineOrigin {
    Unchanged,
    Ours,
    Theirs,
    Both,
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
    /// Per-line change origin tags parallel to `ours_content`'s lines.
    #[serde(default)]
    pub ours_line_origins: Vec<ConflictLineOrigin>,
    /// Per-line change origin tags parallel to `base_content`'s lines.
    #[serde(default)]
    pub base_line_origins: Vec<ConflictLineOrigin>,
    /// Per-line change origin tags parallel to `theirs_content`'s lines.
    #[serde(default)]
    pub theirs_line_origins: Vec<ConflictLineOrigin>,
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
                        ours_line_origins: Vec::new(),
                        base_line_origins: Vec::new(),
                        theirs_line_origins: Vec::new(),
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
        if !(1..=256).contains(&marker_size) {
            return Err("Invalid conflict marker width");
        }
        // Inspect the result, including unchanged regions and pasted custom
        // text. A forged wire document cannot suppress this check.
        if content.split_inclusive('\n').any(|line| {
            matches!(
                marker(split_line_eol(line).0, marker_size),
                Some((b'<' | b'>' | b'|', _))
            )
        }) {
            return Err("Resolution still contains conflict markers; repair them before saving");
        }
        Ok(())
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
                    ConflictResolutionChoice::AcceptBase => {
                        let base = chunk
                            .base_content
                            .as_deref()
                            .ok_or("Cannot accept base when no common ancestor is available")?;
                        let flags = chunk.base_crlf.as_deref().unwrap_or(&[]);
                        push_lf_block(&mut lines, base, flags);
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

    /// Populates missing `base_content` / `base_crlf` on conflict chunks using
    /// an in-process three-way line alignment of stage 1/2/3 blobs (matching
    /// `git merge-file --diff3` semantics without spawning any subprocess), and
    /// computes per-line change origin tags (`ours_line_origins`,
    /// `base_line_origins`, `theirs_line_origins`) for every chunk.
    pub fn align_three_way(
        doc: &mut ConflictDocument,
        base: Option<&str>,
        ours: Option<&str>,
        theirs: Option<&str>,
    ) {
        if doc.total_conflicts == 0 || doc.total_conflicts > MAX_CONFLICT_CHUNKS {
            return;
        }
        let within_limit =
            |text: Option<&str>| text.is_none_or(|s| s.len() <= MAX_CONFLICT_TEXT_BYTES);
        if !within_limit(base) || !within_limit(ours) || !within_limit(theirs) {
            return;
        }

        let extracted = match (base, ours, theirs) {
            (Some(b), Some(o), Some(t)) => extract_three_way_conflicts(b, o, t),
            _ => Vec::new(),
        };

        let mut search_from = 0usize;
        let exact_count = extracted.len() == doc.total_conflicts;
        let mut chunk_pos = 0usize;

        for segment in &mut doc.segments {
            let FileSegment::Conflict(chunk) = segment else {
                continue;
            };
            if chunk.base_content.is_none() && !extracted.is_empty() {
                let matched = if exact_count
                    && extracted[chunk_pos].ours_content == chunk.ours_content
                    && extracted[chunk_pos].theirs_content == chunk.theirs_content
                {
                    search_from = chunk_pos + 1;
                    Some(&extracted[chunk_pos])
                } else if let Some(offset) = extracted[search_from..].iter().position(|region| {
                    region.ours_content == chunk.ours_content
                        && region.theirs_content == chunk.theirs_content
                }) {
                    let idx = search_from + offset;
                    search_from = idx + 1;
                    Some(&extracted[idx])
                } else {
                    None
                };

                if let Some(region) = matched {
                    chunk.base_content = Some(region.base_content.clone());
                    chunk.base_crlf = Some(region.base_crlf.clone());
                }
            }
            compute_chunk_line_origins(chunk);
            chunk_pos += 1;
        }
    }
}

struct ExtractedConflict {
    base_content: String,
    base_crlf: Vec<bool>,
    ours_content: String,
    theirs_content: String,
}

#[derive(Debug, Clone, Copy)]
struct EditHunk {
    base_start: usize,
    base_end: usize,
    side_start: usize,
    side_end: usize,
}

/// Linear-space Myers diff returning matched `(i, j)` pairs in ascending order.
fn myers_matches(a: &[u32], b: &[u32]) -> Vec<(usize, usize)> {
    let mut matches = Vec::new();
    myers_recurse(a, b, 0, 0, &mut matches);
    matches
}

fn myers_recurse(a: &[u32], b: &[u32], a_off: usize, b_off: usize, out: &mut Vec<(usize, usize)>) {
    let mut prefix = 0usize;
    let min_len = a.len().min(b.len());
    while prefix < min_len && a[prefix] == b[prefix] {
        out.push((a_off + prefix, b_off + prefix));
        prefix += 1;
    }
    let a = &a[prefix..];
    let b = &b[prefix..];
    let a_off = a_off + prefix;
    let b_off = b_off + prefix;

    let mut suffix = 0usize;
    let min_rem = a.len().min(b.len());
    while suffix < min_rem && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix] {
        suffix += 1;
    }
    let n = a.len() - suffix;
    let m = b.len() - suffix;
    let a_mid = &a[..n];
    let b_mid = &b[..m];

    if n > 0 && m > 0 {
        if let Some((x0, y0, x1, y1)) = find_middle_snake(a_mid, b_mid) {
            myers_recurse(&a_mid[..x0], &b_mid[..y0], a_off, b_off, out);
            for step in 0..(x1 - x0) {
                out.push((a_off + x0 + step, b_off + y0 + step));
            }
            myers_recurse(&a_mid[x1..], &b_mid[y1..], a_off + x1, b_off + y1, out);
        }
    }

    for k in (0..suffix).rev() {
        out.push((a_off + a.len() - 1 - k, b_off + b.len() - 1 - k));
    }
}

fn find_middle_snake(a: &[u32], b: &[u32]) -> Option<(usize, usize, usize, usize)> {
    let n = a.len();
    let m = b.len();
    let max_d = (n + m).div_ceil(2).min(8192);
    let delta = n as isize - m as isize;
    let odd = (delta & 1) != 0;
    let off = (max_d + 1) as isize;
    let v_len = 2 * max_d + 3;
    let mut vf = vec![0isize; v_len];
    let mut vb = vec![n as isize; v_len];

    for d in 0..=(max_d as isize) {
        // Forward pass
        let mut k = -d;
        while k <= d {
            let mut x =
                if k == -d || (k != d && vf[(k - 1 + off) as usize] < vf[(k + 1 + off) as usize]) {
                    vf[(k + 1 + off) as usize]
                } else {
                    vf[(k - 1 + off) as usize] + 1
                };
            let mut y = x - k;
            let (x0, y0) = (x, y);
            while x >= 0
                && y >= 0
                && (x as usize) < n
                && (y as usize) < m
                && a[x as usize] == b[y as usize]
            {
                x += 1;
                y += 1;
            }
            vf[(k + off) as usize] = x;
            if odd && k >= delta - (d - 1) && k <= delta + (d - 1) {
                let rev_k = k - delta;
                if vf[(k + off) as usize] >= vb[(rev_k + off) as usize] {
                    return Some((x0 as usize, y0 as usize, x as usize, y as usize));
                }
            }
            k += 2;
        }

        // Reverse pass
        let mut c = -d;
        while c <= d {
            let mut x =
                if c == d || (c != -d && vb[(c - 1 + off) as usize] < vb[(c + 1 + off) as usize]) {
                    vb[(c - 1 + off) as usize]
                } else {
                    vb[(c + 1 + off) as usize] - 1
                };
            let mut y = x - (c + delta);
            let (x1, y1) = (x, y);
            while x > 0
                && y > 0
                && (x as usize) <= n
                && (y as usize) <= m
                && a[(x - 1) as usize] == b[(y - 1) as usize]
            {
                x -= 1;
                y -= 1;
            }
            vb[(c + off) as usize] = x;
            if !odd && c + delta >= -d && c + delta <= d {
                let fwd_k = c + delta;
                if vf[(fwd_k + off) as usize] >= vb[(c + off) as usize] {
                    return Some((x as usize, y as usize, x1 as usize, y1 as usize));
                }
            }
            c += 2;
        }
    }
    None
}

fn edit_hunks_from_matches(
    base_len: usize,
    side_len: usize,
    matches: &[(usize, usize)],
) -> Vec<EditHunk> {
    let mut hunks = Vec::new();
    let mut bi = 0usize;
    let mut si = 0usize;
    for &(mb, ms) in matches {
        if mb > bi || ms > si {
            hunks.push(EditHunk {
                base_start: bi,
                base_end: mb,
                side_start: si,
                side_end: ms,
            });
        }
        bi = mb + 1;
        si = ms + 1;
    }
    if bi < base_len || si < side_len {
        hunks.push(EditHunk {
            base_start: bi,
            base_end: base_len,
            side_start: si,
            side_end: side_len,
        });
    }
    hunks
}

/// Maps a base boundary index `b_pos` to its aligned coordinate on `side`
/// given the sorted edit hunks from `base` to `side`.
fn map_base_to_side(b_pos: usize, hunks: &[EditHunk], is_end: bool) -> usize {
    let mut delta: isize = 0;
    for hunk in hunks {
        if hunk.base_end < b_pos || (!is_end && hunk.base_end == b_pos && hunk.base_start < b_pos) {
            delta += (hunk.side_end as isize - hunk.side_start as isize)
                - (hunk.base_end as isize - hunk.base_start as isize);
        } else if hunk.base_start <= b_pos && b_pos <= hunk.base_end {
            return if is_end {
                hunk.side_end
            } else {
                hunk.side_start
            };
        } else {
            break;
        }
    }
    (b_pos as isize + delta).max(0) as usize
}

fn format_raw_slice(lines: &[&str]) -> (String, Vec<bool>) {
    if lines.is_empty() {
        return (String::new(), Vec::new());
    }
    let mut texts = Vec::with_capacity(lines.len());
    let mut flags = Vec::with_capacity(lines.len());
    for raw in lines {
        let (text, term) = split_line_eol(raw);
        texts.push(text);
        flags.push(term.unwrap_or(false));
    }
    (texts.join("\n"), flags)
}

fn intern_lines<'a>(
    intern: &mut std::collections::HashMap<&'a str, u32>,
    lines: &[&'a str],
) -> Vec<u32> {
    lines
        .iter()
        .map(|&line| {
            let next_id = intern.len() as u32;
            *intern.entry(line).or_insert(next_id)
        })
        .collect()
}

fn extract_three_way_conflicts(base: &str, ours: &str, theirs: &str) -> Vec<ExtractedConflict> {
    let base_lines: Vec<&str> = base.split_inclusive('\n').collect();
    let ours_lines: Vec<&str> = ours.split_inclusive('\n').collect();
    let theirs_lines: Vec<&str> = theirs.split_inclusive('\n').collect();

    let mut intern: std::collections::HashMap<&str, u32> = std::collections::HashMap::new();
    let base_ids = intern_lines(&mut intern, &base_lines);
    let ours_ids = intern_lines(&mut intern, &ours_lines);
    let theirs_ids = intern_lines(&mut intern, &theirs_lines);

    let ours_matches = myers_matches(&base_ids, &ours_ids);
    let theirs_matches = myers_matches(&base_ids, &theirs_ids);

    let ours_hunks = edit_hunks_from_matches(base_ids.len(), ours_ids.len(), &ours_matches);
    let theirs_hunks = edit_hunks_from_matches(base_ids.len(), theirs_ids.len(), &theirs_matches);

    // Combine and coalesce overlapping or touching hunks (`<=`), matching `xdl_merge`.
    let mut events: Vec<(usize, usize, bool)> =
        Vec::with_capacity(ours_hunks.len() + theirs_hunks.len());
    for h in &ours_hunks {
        events.push((h.base_start, h.base_end, false));
    }
    for h in &theirs_hunks {
        events.push((h.base_start, h.base_end, true));
    }
    events.sort_by_key(|&(start, end, is_theirs)| (start, end, is_theirs));

    let mut conflicts = Vec::new();
    let mut idx = 0usize;
    while idx < events.len() {
        let cluster_start = events[idx].0;
        let mut cluster_end = events[idx].1;
        let mut has_ours = !events[idx].2;
        let mut has_theirs = events[idx].2;
        idx += 1;

        while idx < events.len() && events[idx].0 <= cluster_end {
            cluster_end = cluster_end.max(events[idx].1);
            if events[idx].2 {
                has_theirs = true;
            } else {
                has_ours = true;
            }
            idx += 1;
        }

        if !(has_ours && has_theirs) {
            continue;
        }

        let o0 = map_base_to_side(cluster_start, &ours_hunks, false);
        let o1 = map_base_to_side(cluster_end, &ours_hunks, true);
        let t0 = map_base_to_side(cluster_start, &theirs_hunks, false);
        let t1 = map_base_to_side(cluster_end, &theirs_hunks, true);

        if ours_ids[o0..o1] == theirs_ids[t0..t1] {
            continue;
        }

        let (base_content, base_crlf) = format_raw_slice(&base_lines[cluster_start..cluster_end]);
        let (ours_content, _) = format_raw_slice(&ours_lines[o0..o1]);
        let (theirs_content, _) = format_raw_slice(&theirs_lines[t0..t1]);

        conflicts.push(ExtractedConflict {
            base_content,
            base_crlf,
            ours_content,
            theirs_content,
        });
    }

    conflicts
}

fn split_chunk_lines<'a>(content: &'a str, flags: &[bool]) -> Vec<&'a str> {
    if content.is_empty() && flags.is_empty() {
        return Vec::new();
    }
    let mut parts: Vec<&str> = content.split('\n').collect();
    if content.ends_with('\n') && flags.len() < parts.len() {
        parts.pop();
    }
    parts
}

fn compute_chunk_line_origins(chunk: &mut ConflictChunk) {
    let ours_lines = split_chunk_lines(&chunk.ours_content, &chunk.ours_crlf);
    let theirs_lines = split_chunk_lines(&chunk.theirs_content, &chunk.theirs_crlf);

    let mut intern: std::collections::HashMap<&str, u32> = std::collections::HashMap::new();
    let ours_ids = intern_lines(&mut intern, &ours_lines);
    let theirs_ids = intern_lines(&mut intern, &theirs_lines);

    if let Some(ref base_content) = chunk.base_content {
        let base_flags = chunk.base_crlf.as_deref().unwrap_or(&[]);
        let base_lines = split_chunk_lines(base_content, base_flags);
        let base_ids = intern_lines(&mut intern, &base_lines);

        let bo_matches = myers_matches(&base_ids, &ours_ids);
        let bt_matches = myers_matches(&base_ids, &theirs_ids);

        let mut base_in_ours = vec![false; base_ids.len()];
        let mut ours_in_base = vec![false; ours_ids.len()];
        for &(bi, oi) in &bo_matches {
            base_in_ours[bi] = true;
            ours_in_base[oi] = true;
        }

        let mut base_in_theirs = vec![false; base_ids.len()];
        let mut theirs_in_base = vec![false; theirs_ids.len()];
        for &(bi, ti) in &bt_matches {
            base_in_theirs[bi] = true;
            theirs_in_base[ti] = true;
        }

        chunk.base_line_origins = (0..base_ids.len())
            .map(|i| match (base_in_ours[i], base_in_theirs[i]) {
                (true, true) => ConflictLineOrigin::Unchanged,
                (false, true) => ConflictLineOrigin::Ours,
                (true, false) => ConflictLineOrigin::Theirs,
                (false, false) => ConflictLineOrigin::Both,
            })
            .collect();

        chunk.ours_line_origins = ours_in_base
            .into_iter()
            .map(|kept| {
                if kept {
                    ConflictLineOrigin::Unchanged
                } else {
                    ConflictLineOrigin::Ours
                }
            })
            .collect();

        chunk.theirs_line_origins = theirs_in_base
            .into_iter()
            .map(|kept| {
                if kept {
                    ConflictLineOrigin::Unchanged
                } else {
                    ConflictLineOrigin::Theirs
                }
            })
            .collect();
    } else {
        chunk.base_line_origins = Vec::new();
        let ot_matches = myers_matches(&ours_ids, &theirs_ids);
        let mut ours_matched = vec![false; ours_ids.len()];
        let mut theirs_matched = vec![false; theirs_ids.len()];
        for &(oi, ti) in &ot_matches {
            ours_matched[oi] = true;
            theirs_matched[ti] = true;
        }
        chunk.ours_line_origins = ours_matched
            .into_iter()
            .map(|eq| {
                if eq {
                    ConflictLineOrigin::Unchanged
                } else {
                    ConflictLineOrigin::Ours
                }
            })
            .collect();
        chunk.theirs_line_origins = theirs_matched
            .into_iter()
            .map(|eq| {
                if eq {
                    ConflictLineOrigin::Unchanged
                } else {
                    ConflictLineOrigin::Theirs
                }
            })
            .collect();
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

    fn git_merge_file_diff3(ours: &str, base: &str, theirs: &str) -> String {
        let dir = tempfile::tempdir().expect("tempdir");
        let ours_p = dir.path().join("ours");
        let base_p = dir.path().join("base");
        let theirs_p = dir.path().join("theirs");
        std::fs::write(&ours_p, ours).unwrap();
        std::fs::write(&base_p, base).unwrap();
        std::fs::write(&theirs_p, theirs).unwrap();
        let output = std::process::Command::new("git")
            .args(["merge-file", "-p", "--diff3"])
            .arg(&ours_p)
            .arg(&base_p)
            .arg(&theirs_p)
            .output()
            .expect("git merge-file --diff3");
        String::from_utf8(output.stdout).expect("utf-8 merge-file output")
    }

    fn git_merge_file_two_way(ours: &str, base: &str, theirs: &str) -> String {
        let dir = tempfile::tempdir().expect("tempdir");
        let ours_p = dir.path().join("ours");
        let base_p = dir.path().join("base");
        let theirs_p = dir.path().join("theirs");
        std::fs::write(&ours_p, ours).unwrap();
        std::fs::write(&base_p, base).unwrap();
        std::fs::write(&theirs_p, theirs).unwrap();
        let output = std::process::Command::new("git")
            .args(["merge-file", "-p"])
            .arg(&ours_p)
            .arg(&base_p)
            .arg(&theirs_p)
            .output()
            .expect("git merge-file");
        String::from_utf8(output.stdout).expect("utf-8 merge-file output")
    }

    #[test]
    fn align_three_way_matches_git_merge_file_diff3_corpus() {
        let cases: &[(&str, &str, &str, &str)] = &[
            (
                "simple_lf",
                "a\nbase1\nbase2\nd\n",
                "a\nours1\nours2\nd\n",
                "a\ntheirs1\nd\n",
            ),
            (
                "crlf",
                "a\r\nbase1\r\nbase2\r\nd\r\n",
                "a\r\nours1\r\nd\r\n",
                "a\r\ntheirs1\r\ntheirs2\r\nd\r\n",
            ),
            (
                "mixed_eol",
                "h1\nh2\r\nbase_a\r\nbase_b\nt1\nt2\r\n",
                "h1\nh2\r\nours_a\nt1\nt2\r\n",
                "h1\nh2\r\ntheirs_a\r\nt1\nt2\r\n",
            ),
            (
                "missing_trailing_newline",
                "a\nbase_last",
                "a\nours_last",
                "a\ntheirs_last",
            ),
            (
                "empty_ancestor",
                "",
                "ours_only_1\nours_only_2\n",
                "theirs_only_1\n",
            ),
            (
                "adjacent_touching_hunks",
                "a\nb\nc\nd\n",
                "a\nB_OURS\nc\nd\n",
                "a\nb\nC_THEIRS\nd\n",
            ),
            (
                "multi_chunk_with_clean_hunks",
                "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n",
                "1\n2_O\n3\n4_CLEAN_O\n5\n6\n7\n8_O\n9\n10\n",
                "1\n2_T\n3\n4\n5\n6_CLEAN_T\n7\n8_T\n9\n10\n",
            ),
        ];

        for (name, base, ours, theirs) in cases {
            let two_way = git_merge_file_two_way(ours, base, theirs);
            let diff3 = git_merge_file_diff3(ours, base, theirs);

            let mut doc = ConflictResolver::parse(name, &two_way);
            let expected = ConflictResolver::parse(name, &diff3);

            ConflictResolver::align_three_way(&mut doc, Some(base), Some(ours), Some(theirs));

            let actual_chunks: Vec<&ConflictChunk> = doc
                .segments
                .iter()
                .filter_map(|s| match s {
                    FileSegment::Conflict(c) => Some(c.as_ref()),
                    FileSegment::Normal(_) => None,
                })
                .collect();
            let expected_chunks: Vec<&ConflictChunk> = expected
                .segments
                .iter()
                .filter_map(|s| match s {
                    FileSegment::Conflict(c) => Some(c.as_ref()),
                    FileSegment::Normal(_) => None,
                })
                .collect();

            assert_eq!(
                actual_chunks.len(),
                expected_chunks.len(),
                "case {name}: chunk count mismatch"
            );
            for (idx, (act, exp)) in actual_chunks.iter().zip(expected_chunks.iter()).enumerate() {
                assert_eq!(
                    act.base_content, exp.base_content,
                    "case {name} chunk {idx}: base_content mismatch"
                );
                assert_eq!(
                    act.base_crlf, exp.base_crlf,
                    "case {name} chunk {idx}: base_crlf mismatch"
                );
                // Per-line origins must be populated for every non-empty side
                if !act.ours_content.is_empty() {
                    assert_eq!(
                        act.ours_line_origins.len(),
                        act.ours_content.split('\n').count(),
                        "case {name} chunk {idx}: ours_line_origins length"
                    );
                }
                if !act.theirs_content.is_empty() {
                    assert_eq!(
                        act.theirs_line_origins.len(),
                        act.theirs_content.split('\n').count(),
                        "case {name} chunk {idx}: theirs_line_origins length"
                    );
                }
                if let Some(ref bc) = act.base_content {
                    if !bc.is_empty() {
                        assert_eq!(
                            act.base_line_origins.len(),
                            bc.split('\n').count(),
                            "case {name} chunk {idx}: base_line_origins length"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn accept_base_renders_base_content_and_preserves_crlf() {
        let base = "head\r\nbase_one\r\nbase_two\r\ntail\r\n";
        let ours = "head\r\nours_one\r\ntail\r\n";
        let theirs = "head\r\ntheirs_one\r\ntail\r\n";
        let two_way = git_merge_file_two_way(ours, base, theirs);
        let mut doc = ConflictResolver::parse("crlf.txt", &two_way);
        ConflictResolver::align_three_way(&mut doc, Some(base), Some(ours), Some(theirs));
        if let Some(FileSegment::Conflict(ref mut chunk)) = doc.segments.get_mut(1) {
            assert_eq!(chunk.base_content.as_deref(), Some("base_one\nbase_two"));
            assert!(chunk.base_line_origins.contains(&ConflictLineOrigin::Both));
            chunk.resolution = ConflictResolutionChoice::AcceptBase;
        } else {
            panic!("expected conflict chunk");
        }
        let rendered = ConflictResolver::render_resolved(&doc).expect("render AcceptBase");
        assert_eq!(rendered, base);
    }
}
