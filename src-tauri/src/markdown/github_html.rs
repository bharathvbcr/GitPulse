// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The HTML people write in pull request text, made readable without HTML.
//!
//! The renderer escapes raw HTML, so a template's `<!-- fill this in -->` and a
//! bot's `<details>` would show as tags. Comments go, as on GitHub; the common
//! wrappers go and their content stays, unfolded. Every other tag is left for
//! the renderer to escape.
//!
//! The parser says what is HTML and what is code, so code is left exactly as
//! written wherever it stands. This only edits the Markdown source, ahead of
//! the renderer that escapes whatever HTML remains: nothing here can make a tag
//! run.

use std::borrow::Cow;
use std::cell::OnceCell;
use std::ops::Range;

use pulldown_cmark::{Event, Parser, Tag, TagEnd};

/// Wrappers that end a block of their own: what follows is another paragraph.
const BLOCK_WRAPPERS: [&str; 4] = ["details", "p", "div", "center"];
const INLINE_WRAPPERS: [&str; 2] = ["sub", "sup"];
/// Dropped from a fold's title, which is made bold as a whole.
const TITLE_MARKUP: [&str; 12] = [
    "b", "strong", "i", "em", "tt", "samp", "h1", "h2", "h3", "h4", "h5", "h6",
];
/// Whitespace means something inside these, so a block holding one is not touched.
const VERBATIM: [&str; 4] = ["pre", "script", "style", "textarea"];

type Edit = (Range<usize>, String);

/// The changes to make, given up on when they would swell the text: a line
/// break in a deep quote repeats the quote's marks, so hostile text could grow
/// without end.
struct Edits {
    list: Vec<Edit>,
    room: usize,
    too_many: bool,
}

impl Edits {
    fn push(&mut self, (range, new): Edit) {
        match self.room.checked_sub(new.len()) {
            Some(room) => {
                self.room = room;
                self.list.push((range, new));
            }
            None => self.too_many = true,
        }
    }
}

/// A block whose content is being read.
struct Block<'t> {
    text: &'t str,
    content: Range<usize>,
    /// A line break would end it: a heading, a table's cell, a defined term.
    one_line: bool,
    /// A list's item, which an empty first line and a blank one after it end.
    item: bool,
    prefix: OnceCell<String>,
}

impl<'t> Block<'t> {
    fn new(text: &'t str, content: Range<usize>) -> Self {
        Block {
            text,
            content,
            one_line: false,
            item: false,
            prefix: OnceCell::new(),
        }
    }

    /// What a new line needs before it to stay in this block: the quote marks,
    /// and spaces where a list's marker stands.
    fn prefix(&self) -> &str {
        if self.one_line {
            return "";
        }
        self.prefix.get_or_init(|| {
            let start = self.content.start;
            let line = self.text[..start].rfind('\n').map_or(0, |at| at + 1);
            self.text[line..start]
                .chars()
                .map(|c| if matches!(c, '>' | '\t') { c } else { ' ' })
                .collect()
        })
    }

    fn gap(&self) -> String {
        let prefix = self.prefix();
        format!("\n{prefix}\n{prefix}")
    }
}

pub(super) fn readable(text: &str) -> Cow<'_, str> {
    if !text.contains('<') {
        return Cow::Borrowed(text);
    }
    let mut edits = Edits {
        list: Vec::new(),
        room: text.len().saturating_mul(4).saturating_add(4096),
        too_many: false,
    };
    let mut open: Vec<Block> = Vec::new();
    let mut html: Option<(Range<usize>, Vec<Range<usize>>)> = None;
    for (event, range) in Parser::new_ext(text, super::PARSER_OPTIONS).into_offset_iter() {
        if edits.too_many {
            return Cow::Borrowed(text);
        }
        match event {
            Event::Start(Tag::HtmlBlock) => html = Some((range, Vec::new())),
            Event::Html(_) => {
                if let Some((_, lines)) = html.as_mut() {
                    lines.push(range);
                }
            }
            Event::End(TagEnd::HtmlBlock) => {
                if let Some((content, lines)) = html.take() {
                    let first = open
                        .last()
                        .is_some_and(|b| b.item && b.content.start == content.start);
                    html_block(&Block::new(text, content), &lines, first, &mut edits);
                }
            }
            Event::Start(Tag::Paragraph) => open.push(Block::new(text, range)),
            Event::Start(Tag::Heading { .. } | Tag::TableCell | Tag::DefinitionListTitle) => {
                open.push(Block {
                    one_line: true,
                    ..Block::new(text, range)
                });
            }
            // A tight item holds its text with no paragraph around it.
            Event::Start(Tag::Item | Tag::DefinitionListDefinition) => open.push(Block {
                item: true,
                ..Block::new(text, item_text(text, range))
            }),
            Event::End(
                TagEnd::Paragraph
                | TagEnd::Heading(_)
                | TagEnd::TableCell
                | TagEnd::DefinitionListTitle
                | TagEnd::Item
                | TagEnd::DefinitionListDefinition,
            ) => {
                open.pop();
            }
            Event::InlineHtml(_) => {
                // Only ever inside a block that is open, whose text it is in.
                if let Some(block) = open.last().filter(|b| b.content.end >= range.end) {
                    if let Some(edit) = inline_tag(block, &range) {
                        edits.push(edit);
                    }
                }
            }
            _ => {}
        }
    }
    if edits.too_many {
        return Cow::Borrowed(text);
    }
    apply(text, edits.list)
}

/// `text`, which was cut to a limit, less the hidden comment the cut opened.
/// Whole, that comment was closed and never shown.
pub(crate) fn without_cut_comment(text: &str) -> &str {
    let Some(last) = text.rfind("<!--") else {
        return text;
    };
    if text[last..].contains("-->") {
        return text;
    }
    let hidden = Parser::new_ext(text, super::PARSER_OPTIONS)
        .into_offset_iter()
        .any(|(event, range)| matches!(event, Event::Html(_)) && range.contains(&last));
    if hidden {
        text[..last].trim_end()
    } else {
        text
    }
}

/// Applies `edits`; one that overlaps an earlier one is dropped.
fn apply(text: &str, mut edits: Vec<Edit>) -> Cow<'_, str> {
    if edits.is_empty() {
        return Cow::Borrowed(text);
    }
    edits.sort_by_key(|(range, _)| (range.start, range.end));
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for (range, new) in edits {
        if range.start < copied {
            continue;
        }
        out.push_str(&text[copied..range.start]);
        out.push_str(&new);
        copied = range.end;
    }
    out.push_str(&text[copied..]);
    Cow::Owned(out)
}

/// An item's own text, past its marker.
fn item_text(text: &str, item: Range<usize>) -> Range<usize> {
    let marker = text[item.clone()]
        .find([' ', '\t', '\n'])
        .unwrap_or(item.len());
    let rest = &text[item.start + marker..item.end];
    let gap = rest.len() - rest.trim_start_matches([' ', '\t']).len();
    item.start + marker + gap..item.end
}

/// A tag's lowercase name, and whether it closes.
fn tag_name(tag: &str) -> Option<(String, bool)> {
    let inner = tag.strip_prefix('<')?;
    let (inner, closes) = match inner.strip_prefix('/') {
        Some(rest) => (rest, true),
        None => (inner, false),
    };
    let end = inner
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(inner.len());
    let whole = inner[end..].starts_with(['>', '/', ' ', '\t', '\r', '\n']);
    (end > 0 && whole).then(|| (inner[..end].to_ascii_lowercase(), closes))
}

/// The end of the tag that starts at `at`, which may not hold another `<`.
fn tag_end(text: &str, at: usize, end: usize) -> Option<usize> {
    let close = text[at + 1..end].find(['<', '>'])? + at + 1;
    (text.as_bytes()[close] == b'>').then_some(close + 1)
}

/// `at` moved past the spaces and tabs that follow it.
fn past_spaces(text: &str, at: usize, end: usize) -> usize {
    let rest = &text[at..end];
    at + rest.len() - rest.trim_start_matches([' ', '\t', '\r']).len()
}

/// What stands for the tag at `range`; `None` for one that is left alone.
fn replacement(block: &Block, range: &Range<usize>) -> Option<Edit> {
    let (text, end) = (block.text, block.content.end);
    let (name, closes) = tag_name(&text[range.clone()])?;
    if name == "br" {
        // Two spaces, never a backslash: at a paragraph's end they show nothing.
        let next = past_spaces(text, range.end, end);
        if next == end || text[next..].starts_with('\n') {
            return Some((range.start..next, "  ".into()));
        }
        return Some((range.start..next, format!("  \n{}", block.prefix())));
    }
    if INLINE_WRAPPERS.contains(&name.as_str()) {
        return Some((range.clone(), String::new()));
    }
    if !BLOCK_WRAPPERS.contains(&name.as_str()) {
        return None;
    }
    if !closes || text[range.end..end].trim_start().is_empty() {
        return Some((range.clone(), String::new()));
    }
    let next = past_spaces(text, range.end, end);
    let new = if text[next..].starts_with('\n') {
        format!("\n{}", block.prefix())
    } else {
        block.gap()
    };
    Some((range.start..next, new))
}

fn inline_tag(block: &Block, range: &Range<usize>) -> Option<Edit> {
    if block.text[range.clone()].starts_with("<!--") {
        return Some((range.clone(), String::new()));
    }
    let edit = replacement(block, range)?;
    if block.one_line && !edit.1.is_empty() {
        return Some((range.clone(), " ".into()));
    }
    Some(edit)
}

/// A code fence's mark, how many of it, and what follows them.
fn fence(line: &str) -> Option<(char, usize, &str)> {
    let mark = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let rest = line.trim_start_matches(mark);
    let count = line.len() - rest.len();
    (count >= 3 && !(mark == '`' && rest.contains('`'))).then_some((mark, count, rest))
}

/// Where the code span that opens at `at` ends, or its backticks if it never does.
fn past_code_span(text: &str, at: usize, end: usize) -> usize {
    let run = |from: usize| {
        let rest = &text[from..end];
        rest.len() - rest.trim_start_matches('`').len()
    };
    let ticks = run(at);
    let mut next = at + ticks;
    while let Some(found) = text[next..end].find('`').map(|n| next + n) {
        let count = run(found);
        next = found + count;
        if count == ticks {
            return next;
        }
    }
    at + ticks
}

/// Edits one block of HTML. Once its wrappers are gone what they held is read
/// as Markdown, so code in it is left alone and lines keep their indentation
/// relative to each other. `first` when it starts a list's item.
fn html_block(block: &Block, lines: &[Range<usize>], first: bool, edits: &mut Edits) {
    let (text, end) = (block.text, block.content.end);
    let mut found: Vec<Edit> = Vec::new();
    let mut at = block.content.start;
    // Nothing shown so far: in the block, and on this line.
    let mut empty = true;
    let mut line_empty = true;
    // The indentation taken off each line of the text being read.
    let mut base: Option<usize> = None;
    let mut code: Option<(char, usize)> = None;
    'lines: for line in lines {
        if line.end <= at {
            continue;
        }
        if line.start >= at {
            at = line.start;
            line_empty = true;
            let content = past_spaces(text, line.start, line.end);
            let indent = content - line.start;
            let shown = text[content..line.end].trim_end();
            let tag = code.is_none() && shown.starts_with('<');
            let strip = if tag {
                base = None;
                indent
            } else {
                indent.min(*base.get_or_insert(indent))
            };
            if strip > 0 {
                found.push((line.start..line.start + strip, String::new()));
            }
            let mark = fence(shown);
            if let Some((opened, count)) = code {
                if mark.is_some_and(|(m, n, rest)| m == opened && n >= count && rest.is_empty()) {
                    code = None;
                }
                continue;
            }
            if let Some((mark, count, _)) = mark {
                code = Some((mark, count));
                empty = false;
                continue;
            }
        }
        while let Some(open) = text[at..line.end].find(['<', '`']).map(|n| at + n) {
            if !text[at..open].trim_start().is_empty() {
                empty = false;
                line_empty = false;
            }
            if text.as_bytes()[open] == b'`' {
                empty = false;
                line_empty = false;
                at = past_code_span(text, open, line.end);
                continue;
            }
            let mut edit = if let Some(comment) = text[open..end].strip_prefix("<!--") {
                // One that never closes would hide the rest: it is left as text.
                let Some(close) = comment.find("-->") else {
                    empty = false;
                    break 'lines;
                };
                Some((open..open + 4 + close + 3, String::new()))
            } else if let Some(past) = tag_end(text, open, end) {
                at = past;
                let name = tag_name(&text[open..past]);
                let opens = |tag: &str| matches!(&name, Some((n, false)) if n == tag);
                if VERBATIM.into_iter().any(opens) {
                    return;
                }
                let title = if opens("summary") {
                    fold_title(text, past, end)
                } else {
                    None
                };
                match title {
                    Some((title, past)) if title.is_empty() => Some((open..past, title)),
                    // Straight after an item's marker: a blank line there ends the item.
                    Some((title, past)) if empty => {
                        found.clear();
                        empty = false;
                        let start = block.content.start;
                        Some((start..past, format!("**{title}**{}", block.gap())))
                    }
                    Some((title, past)) => {
                        let gap = block.gap();
                        Some((open..past, format!("{gap}**{title}**{gap}")))
                    }
                    None => replacement(block, &(open..past)),
                }
            } else {
                at = open + 1;
                None
            };
            let Some((range, new)) = edit.as_mut() else {
                empty = false;
                line_empty = false;
                // A tag may run on past its line.
                if at >= line.end {
                    continue 'lines;
                }
                continue;
            };
            if empty {
                new.clear();
            }
            if new.is_empty() && line_empty {
                range.end = past_spaces(text, range.end, end);
            }
            line_empty |= new.contains('\n');
            at = range.end;
            found.extend(edit);
            if at >= line.end {
                continue 'lines;
            }
        }
        if !text[at..line.end].trim_start().is_empty() {
            empty = false;
        }
        at = line.end;
    }
    // A fence that runs on past this block would take in what follows it.
    if code.is_some() && !text[end..].trim_start().is_empty() {
        return;
    }
    if !found
        .iter()
        .any(|(range, new)| !new.is_empty() || text[range.clone()].contains('<'))
    {
        return;
    }
    if first && empty {
        // Nothing is left on the marker's line; something has to hold the item open.
        edits.push((block.content.start..block.content.start, "\u{200B}".into()));
    }
    for edit in found {
        edits.push(edit);
    }
}

/// The text of the `<summary>` whose content starts at `from`, on one line,
/// and where its closing tag ends.
fn fold_title(text: &str, from: usize, end: usize) -> Option<(String, usize)> {
    const CLOSE: &str = "</summary>";
    let mut title = String::new();
    let mut at = from;
    loop {
        let open = at + text[at..end].find('<')?;
        title.push_str(&text[at..open]);
        if text[open..end]
            .get(..CLOSE.len())
            .is_some_and(|tag| tag.eq_ignore_ascii_case(CLOSE))
        {
            let words: Vec<&str> = title.split_whitespace().collect();
            return Some((words.join(" "), open + CLOSE.len()));
        }
        let Some(close) = tag_end(text, open, end) else {
            title.push('<');
            at = open + 1;
            continue;
        };
        let tag = &text[open..close];
        match tag_name(tag) {
            // Another fold starts: this title was never closed.
            Some((name, false)) if name == "summary" => return None,
            Some((name, _)) if name == "code" => title.push('`'),
            Some((name, _)) if TITLE_MARKUP.contains(&name.as_str()) => {}
            _ => title.push_str(tag),
        }
        at = close;
    }
}
