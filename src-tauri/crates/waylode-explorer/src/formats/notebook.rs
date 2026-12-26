// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Jupyter notebooks (nbformat 3 and 4).
//!
//! Outputs are carried as text or as raster images only. HTML, SVG and script
//! outputs are named as omitted and their content is dropped here, so nothing
//! that could run ever reaches the webview.

use super::{clip, NotebookCell, NotebookOutput, NotebookPreview};
use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::cell::Cell;

const MAX_CELLS: usize = 1_000;
/// Traceback lines kept, over the whole file.
const MAX_TRACE_LINES: usize = 10_000;
/// Output types the preview only names, kept over the whole file.
const MAX_OTHER_TYPES: usize = 10_000;
const MAX_SOURCE_CHARS: usize = 100_000;
const MAX_OUTPUTS: usize = 50;
const MAX_OUTPUT_CHARS: usize = 50_000;
const MAX_IMAGE_BYTES: usize = 3 * 1024 * 1024;
/// Text and image bytes of the whole preview.
const MAX_TOTAL_BYTES: usize = 12 * 1024 * 1024;

/// Raster types, with how their base64 has to begin. The declared type alone
/// is not believed.
const IMAGES: &[(&str, &str, &[&str])] = &[
    ("image/png", "png", &["iVBORw0KGgo"]),
    ("image/jpeg", "jpeg", &["/9j/"]),
    ("image/gif", "gif", &["R0lGOD"]),
    ("image/webp", "webp", &["UklGR"]),
];

/// nbformat 3 output keys and the types they stand for.
const V3_KEYS: &[(&str, &str)] = &[
    ("text", "text/plain"),
    ("html", "text/html"),
    ("svg", "image/svg+xml"),
    ("javascript", "application/javascript"),
    ("latex", "text/latex"),
    ("json", "application/json"),
    ("pdf", "application/pdf"),
];

pub(super) fn read(bytes: &[u8]) -> Result<NotebookPreview, String> {
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    // serde_json refuses nesting past 128 levels, which bounds the recursion.
    let tally = Tally::default();
    let keep = Keep {
        part: Part::Root,
        tally: &tally,
    };
    let mut json = serde_json::Deserializer::from_slice(bytes);
    let root = keep
        .deserialize(&mut json)
        .and_then(|root| json.end().map(|()| root))
        .map_err(|e| format!("The notebook is not valid JSON: {e}"))?;
    let Some(root) = root.as_object() else {
        return Err("The file is not a Jupyter notebook.".into());
    };
    let format = root.get("nbformat").and_then(Value::as_u64);
    let cells: Vec<&Value> = match (format, root.get("cells"), root.get("worksheets")) {
        (Some(4..), Some(Value::Array(cells)), _) => cells.iter().collect(),
        (Some(3), _, Some(Value::Array(sheets))) => sheets
            .iter()
            .filter_map(|sheet| sheet.get("cells")?.as_array())
            .flatten()
            .collect(),
        (Some(old @ 0..=2), ..) => {
            return Err(format!(
                "This notebook uses format {old}; formats 3 and 4 can be shown."
            ))
        }
        _ => return Err("The file is not a Jupyter notebook.".into()),
    };

    let extra = match format {
        Some(3) => &tally.in_worksheets,
        _ => &tally.in_root,
    };
    let total_cells = cells.len() + extra.get();
    let mut left = Budget {
        bytes: MAX_TOTAL_BYTES,
        cut: false,
    };
    let mut shown = Vec::new();
    for cell in cells.iter().take(MAX_CELLS) {
        if left.bytes == 0 {
            break;
        }
        shown.push(read_cell(cell, &mut left));
    }
    Ok(NotebookPreview {
        language: language(root),
        total_cells,
        truncated: left.cut || tally.cut.get() || shown.len() < total_cells,
        cells: shown,
    })
}

/// Where in a notebook a value sits, which decides what of it is kept.
#[derive(Clone, Copy, PartialEq)]
enum Part {
    Root,
    Metadata,
    Kernel,
    Worksheets,
    Sheet,
    /// The cells of the notebook, or of one worksheet.
    Cells,
    SheetCells,
    Cell,
    Outputs,
    Output,
    Bundle,
    /// A string, or a list of strings that is joined.
    Text,
    /// A list of strings that stays one.
    Lines,
    /// A string or a number; anything larger is dropped.
    Plain,
}

impl Part {
    fn field(self, key: &str) -> Option<Self> {
        Some(match (self, key) {
            (Self::Root, "metadata") => Self::Metadata,
            (Self::Root, "worksheets") => Self::Worksheets,
            (Self::Root, "cells") => Self::Cells,
            (Self::Root, "nbformat") => Self::Plain,
            (Self::Metadata, "kernelspec" | "language_info") => Self::Kernel,
            (Self::Kernel, "language" | "name") => Self::Plain,
            (Self::Sheet, "cells") => Self::SheetCells,
            (Self::Cell, "source" | "input") => Self::Text,
            (Self::Cell, "outputs") => Self::Outputs,
            (Self::Cell, "cell_type" | "level" | "execution_count" | "prompt_number") => {
                Self::Plain
            }
            (Self::Output, "data") => Self::Bundle,
            (Self::Output, "traceback") => Self::Lines,
            (Self::Output, "output_type" | "ename" | "evalue") => Self::Plain,
            (Self::Output, "text") => Self::Text,
            (Self::Output, key)
                if V3_KEYS.iter().any(|(known, _)| *known == key)
                    || IMAGES.iter().any(|(_, known, _)| *known == key) =>
            {
                Self::Text
            }
            (Self::Bundle, _) => Self::Text,
            _ => return None,
        })
    }

    fn item(self) -> Option<Self> {
        Some(match self {
            Self::Worksheets => Self::Sheet,
            Self::Cells | Self::SheetCells => Self::Cell,
            Self::Outputs => Self::Output,
            Self::Text | Self::Lines => Self::Plain,
            _ => return None,
        })
    }
}

/// Parses into a `Value` that holds only what the preview reads. A small
/// object costs a hundred times its text once parsed, so parsing everything
/// first would let an 8 MB file take most of a gigabyte.
#[derive(Clone, Copy)]
struct Keep<'c> {
    part: Part,
    tally: &'c Tally,
}

/// What the limits over the whole file have counted.
#[derive(Default)]
struct Tally {
    /// Cells past `MAX_CELLS`, counted instead of kept. A file can hold both
    /// forms.
    in_root: Cell<usize>,
    in_worksheets: Cell<usize>,
    /// Cells kept in the worksheets read so far: they share one `MAX_CELLS`.
    kept_in_sheets: Cell<usize>,
    trace_lines: Cell<usize>,
    other_types: Cell<usize>,
    /// Traceback lines or output types were left out.
    cut: Cell<bool>,
}

/// Takes one of `of`, or notes the cut.
fn take_one(taken: &Cell<usize>, of: usize, cut: &Cell<bool>) -> bool {
    let room = taken.get() < of;
    if room {
        taken.set(taken.get() + 1);
    } else {
        cut.set(true);
    }
    room
}

impl<'de> DeserializeSeed<'de> for Keep<'_> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, from: D) -> Result<Value, D::Error> {
        from.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Keep<'_> {
    type Value = Value;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Value, A::Error> {
        let Some(part) = self.part.item() else {
            while items.next_element::<IgnoredAny>()?.is_some() {}
            return Ok(Value::Null);
        };
        // A repeated key replaces the value before it, and its count.
        match self.part {
            Part::Cells => self.tally.in_root.set(0),
            Part::Worksheets => {
                self.tally.in_worksheets.set(0);
                self.tally.kept_in_sheets.set(0);
            }
            _ => {}
        }
        let limit = match self.part {
            Part::Cells => MAX_CELLS,
            Part::SheetCells => MAX_CELLS.saturating_sub(self.tally.kept_in_sheets.get()),
            // One more than is shown, which is how the cut is noticed.
            Part::Outputs => MAX_OUTPUTS + 1,
            _ => usize::MAX,
        };
        let mut text = String::new();
        let mut kept = Vec::new();
        while kept.len() < limit {
            let Some(item) = items.next_element_seed(Keep { part, ..self })? else {
                break;
            };
            match (self.part, item) {
                (Part::Text, Value::String(line)) => text.push_str(&line),
                (Part::Text, _) => {}
                (Part::Lines, item) => {
                    let tally = self.tally;
                    if item.is_string() && take_one(&tally.trace_lines, MAX_TRACE_LINES, &tally.cut)
                    {
                        kept.push(item);
                    }
                }
                // Only a worksheet with a kept cell is held, so there are never
                // more of them than cells.
                (Part::Worksheets, sheet) => {
                    let cells = sheet.get("cells").and_then(Value::as_array);
                    let cells = cells.map_or(0, Vec::len);
                    if cells > 0 {
                        let held = &self.tally.kept_in_sheets;
                        held.set(held.get() + cells);
                        kept.push(sheet);
                    }
                }
                (_, item) => kept.push(item),
            }
        }
        while items.next_element::<IgnoredAny>()?.is_some() {
            let extra = match self.part {
                Part::Cells => &self.tally.in_root,
                Part::SheetCells => &self.tally.in_worksheets,
                _ => continue,
            };
            extra.set(extra.get() + 1);
        }
        Ok(if self.part == Part::Text {
            text.into()
        } else {
            kept.into()
        })
    }

    fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<Value, A::Error> {
        let mut kept = Map::new();
        while let Some(key) = fields.next_key::<String>()? {
            let named_only = self.part == Part::Bundle && !is_read(&key);
            let field = self.part.field(&key).filter(|_| {
                let tally = self.tally;
                !named_only || take_one(&tally.other_types, MAX_OTHER_TYPES, &tally.cut)
            });
            match field {
                Some(part) => {
                    let value = fields.next_value_seed(Keep { part, ..self })?;
                    kept.insert(key, value);
                }
                None => {
                    fields.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(kept.into())
    }
}

/// A type of an output bundle whose content the preview reads.
fn is_read(mime: &str) -> bool {
    ["text/plain", "text/markdown", "text/latex"].contains(&mime)
        || IMAGES.iter().any(|(image, ..)| *image == mime)
}

struct Budget {
    bytes: usize,
    cut: bool,
}

impl Budget {
    /// Clips `text` to `max` characters and to what is left of the total.
    fn text(&mut self, mut text: String, max: usize) -> String {
        self.cut |= clip(&mut text, max.min(self.bytes));
        self.bytes = self.bytes.saturating_sub(text.len());
        text
    }
}

fn language(root: &Map<String, Value>) -> String {
    let metadata = root.get("metadata");
    let find = |outer: &str, inner: &str| {
        let name = metadata?.get(outer)?.get(inner)?.as_str()?;
        (!name.is_empty()).then(|| name.to_string())
    };
    let mut name = find("kernelspec", "language")
        .or_else(|| find("language_info", "name"))
        .unwrap_or_default();
    clip(&mut name, 64);
    name
}

/// Notebook text is a string or a list of lines that keep their newlines.
fn joined(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(lines)) => lines.iter().filter_map(Value::as_str).collect(),
        _ => String::new(),
    }
}

fn read_cell(cell: &Value, left: &mut Budget) -> NotebookCell {
    let kind = cell
        .get("cell_type")
        .and_then(Value::as_str)
        .unwrap_or("raw");
    let mut source = joined(cell.get("source").or_else(|| cell.get("input")));
    if kind == "heading" {
        let level = cell.get("level").and_then(Value::as_u64).unwrap_or(1);
        source.insert_str(0, &("#".repeat(level.clamp(1, 6) as usize) + " "));
    }
    let mut outputs = Vec::new();
    if kind == "code" {
        let all = cell.get("outputs").and_then(Value::as_array);
        for output in all.into_iter().flatten() {
            if outputs.len() >= MAX_OUTPUTS || left.bytes == 0 {
                left.cut = true;
                break;
            }
            read_output(output, left, &mut outputs);
        }
    }
    NotebookCell {
        cell_type: match kind {
            "code" => "code",
            "markdown" | "heading" => "markdown",
            _ => "raw",
        }
        .into(),
        source: left.text(source, MAX_SOURCE_CHARS),
        execution_count: cell
            .get("execution_count")
            .or_else(|| cell.get("prompt_number"))
            .and_then(Value::as_u64),
        outputs,
    }
}

fn read_output(output: &Value, left: &mut Budget, into: &mut Vec<NotebookOutput>) {
    let kind = output
        .get("output_type")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut push = |output_type: &str, mime: &str, data: String| {
        into.push(NotebookOutput {
            output_type: output_type.into(),
            mime: mime.into(),
            data,
        });
    };
    match kind {
        "stream" => {
            let text = strip_ansi(&joined(output.get("text")));
            push("text", "text/plain", left.text(text, MAX_OUTPUT_CHARS));
        }
        "error" | "pyerr" => {
            let field = |name| output.get(name).and_then(Value::as_str).unwrap_or("");
            let trace: Vec<&str> = output
                .get("traceback")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let text = if trace.is_empty() {
                format!("{}: {}", field("ename"), field("evalue"))
            } else {
                trace.join("\n")
            };
            push(
                "error",
                "text/plain",
                left.text(strip_ansi(&text), MAX_OUTPUT_CHARS),
            );
        }
        "display_data" | "execute_result" | "pyout" => {
            let bundle = bundle_of(output);
            let image = IMAGES
                .iter()
                .find_map(|(mime, _, starts)| Some((*mime, *starts, *bundle.get(*mime)?)));
            if let Some((mime, starts, data)) = image {
                let data: String = joined(Some(data))
                    .chars()
                    .filter(|c| !c.is_ascii_whitespace())
                    .collect();
                if data.len() > MAX_IMAGE_BYTES.min(left.bytes) {
                    left.cut = true;
                    push(
                        "omitted",
                        mime,
                        "The image is too large to show here.".into(),
                    );
                } else if !starts.iter().any(|start| data.starts_with(start))
                    || !data
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
                {
                    push("omitted", mime, "The image data is damaged.".into());
                } else {
                    left.bytes -= data.len();
                    push("image", mime, data);
                }
            } else if let Some((mime, text)) = ["text/plain", "text/markdown", "text/latex"]
                .iter()
                .find_map(|mime| Some((*mime, *bundle.get(*mime)?)))
            {
                let text = strip_ansi(&joined(Some(text)));
                push("text", mime, left.text(text, MAX_OUTPUT_CHARS));
            }
            // Every other type the output holds is named, never carried. The
            // text beside an image or a rich type is only its stand-in.
            left.cut |= bundle.len() > MAX_OUTPUTS;
            for mime in bundle.keys().take(MAX_OUTPUTS) {
                let known = mime.starts_with("text/plain")
                    || ["text/markdown", "text/latex"].contains(mime)
                    || IMAGES.iter().any(|(image, ..)| image == mime);
                if !known {
                    let mut mime = mime.to_string();
                    clip(&mut mime, 128);
                    let label = match mime.as_str() {
                        "text/html" => "HTML output is not shown.",
                        "image/svg+xml" => "SVG output is not shown.",
                        "application/javascript" | "text/javascript" => {
                            "Script output is not shown."
                        }
                        _ => "This output type is not shown.",
                    };
                    push("omitted", &mime, label.into());
                }
            }
        }
        _ => push("omitted", "", "This output type is not shown.".into()),
    }
}

/// The MIME bundle of an output: format 4's `data`, or format 3's short keys.
fn bundle_of(output: &Value) -> std::collections::BTreeMap<&str, &Value> {
    if let Some(data) = output.get("data").and_then(Value::as_object) {
        return data.iter().map(|(mime, v)| (mime.as_str(), v)).collect();
    }
    let short = IMAGES.iter().map(|(mime, key, _)| (*key, *mime));
    V3_KEYS
        .iter()
        .copied()
        .chain(short)
        .filter_map(|(key, mime)| Some((mime, output.get(key)?)))
        .collect()
}

/// Drops terminal colour codes, which kernels put in tracebacks and streams.
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
        } else if chars.next_if_eq(&'[').is_some() {
            // A control sequence runs to its first letter-range byte.
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        }
    }
    out
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use serde_json::json;

    pub(in crate::formats) const SAMPLE: &str = r##"{
      "nbformat": 4, "nbformat_minor": 5,
      "metadata": {"kernelspec": {"language": "python"}},
      "cells": [
        {"cell_type": "markdown", "source": ["# Title\n", "text"]},
        {"cell_type": "code", "source": "x", "execution_count": 3, "outputs": [
          {"output_type": "stream", "name": "stdout", "text": ["a\n", "b\u001b[0;31mred\u001b[0m"]},
          {"output_type": "execute_result", "data": {
            "text/html": "<script>alert(1)</script>", "text/plain": ["   a\n", "0  1"]}},
          {"output_type": "display_data", "data": {
            "image/png": "iVBORw0K\nGgoAAA==\n", "text/plain": "<Figure>"}},
          {"output_type": "display_data", "data": {"image/svg+xml": "<svg onload=x>"}},
          {"output_type": "error", "ename": "E", "evalue": "v", "traceback": ["\u001b[31mE\u001b[0m: v"]}
        ]}
      ]}"##;

    #[test]
    fn reads_cells_text_images_and_errors() {
        let book = read(SAMPLE.as_bytes()).unwrap();
        assert_eq!((book.language.as_str(), book.total_cells), ("python", 2));
        assert!(!book.truncated);
        assert_eq!(book.cells[0].source, "# Title\ntext");
        let code = &book.cells[1];
        assert_eq!(code.execution_count, Some(3));
        let got: Vec<(&str, &str, &str)> = code
            .outputs
            .iter()
            .map(|o| (o.output_type.as_str(), o.mime.as_str(), o.data.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("text", "text/plain", "a\nbred"),
                ("text", "text/plain", "   a\n0  1"),
                ("omitted", "text/html", "HTML output is not shown."),
                ("image", "image/png", "iVBORw0KGgoAAA=="),
                ("omitted", "image/svg+xml", "SVG output is not shown."),
                ("error", "text/plain", "E: v"),
            ]
        );
    }

    #[test]
    fn active_content_never_leaves_the_reader() {
        let json = serde_json::to_string(&read(SAMPLE.as_bytes()).unwrap()).unwrap();
        assert!(
            !json.contains("alert(1)") && !json.contains("onload"),
            "{json}"
        );
    }

    #[test]
    fn an_image_that_is_not_the_type_it_claims_is_omitted() {
        let book = |data: &str| {
            let raw = json!({"nbformat": 4, "cells": [{"cell_type": "code", "outputs": [
                {"output_type": "display_data", "data": {"image/png": data}}]}]});
            read(raw.to_string().as_bytes()).unwrap().cells[0].outputs[0].clone()
        };
        assert_eq!(book("PHN2Zz4=").output_type, "omitted");
        assert_eq!(book("iVBORw0KGgo\" onerror=\"x").output_type, "omitted");
        assert_eq!(book("iVBORw0KGgoAAAA").output_type, "image");
    }

    #[test]
    fn format_3_worksheets_are_read() {
        let raw = json!({"nbformat": 3, "metadata": {}, "worksheets": [{"cells": [
            {"cell_type": "heading", "level": 2, "source": "Hi"},
            {"cell_type": "code", "input": ["1+1"], "prompt_number": 1, "outputs": [
                {"output_type": "pyout", "text": ["2"], "html": "<b>2</b>"}]}
        ]}]});
        let book = read(raw.to_string().as_bytes()).unwrap();
        assert_eq!(book.cells[0].source, "## Hi");
        assert_eq!(book.cells[0].cell_type, "markdown");
        assert_eq!(book.cells[1].source, "1+1");
        assert_eq!(book.cells[1].outputs[0].data, "2");
        assert_eq!(book.cells[1].outputs[1].output_type, "omitted");
    }

    #[test]
    fn caps_are_reported() {
        let cell = json!({"cell_type": "markdown", "source": "x"});
        let raw = json!({"nbformat": 4, "cells": vec![cell; MAX_CELLS + 1]});
        let book = read(raw.to_string().as_bytes()).unwrap();
        assert_eq!(
            (book.cells.len(), book.total_cells),
            (MAX_CELLS, MAX_CELLS + 1)
        );
        assert!(book.truncated);

        let raw = json!({"nbformat": 4, "cells": [
            {"cell_type": "raw", "source": "y".repeat(MAX_SOURCE_CHARS + 1)}]});
        let book = read(raw.to_string().as_bytes()).unwrap();
        assert!(book.truncated && book.cells[0].source.ends_with('\u{2026}'));
    }

    #[test]
    fn odd_shapes_and_repeated_keys_read_as_plain_json_would() {
        for odd in ["1", "null", "\"x\"", "[1, null, {}, []]", "{\"a\": [1]}"] {
            let raw = format!(
                r#"{{"cells": [9], "nbformat": 4, "metadata": {odd}, "cells": [{odd},
                    {{"cell_type": "code", "source": {odd}, "outputs": {odd}}},
                    {{"cell_type": "code", "source": "s", "outputs": [{odd},
                        {{"output_type": "stream", "text": {odd}}},
                        {{"output_type": "error", "ename": {odd}, "traceback": {odd}}},
                        {{"output_type": "display_data", "data": {odd}}}]}}]}}"#
            );
            let book = read(raw.as_bytes()).unwrap();
            assert_eq!((book.total_cells, book.cells.len()), (3, 3), "{odd}");
            assert!(!book.truncated);
            assert_eq!(book.cells[2].source, "s");
        }
        assert!(read(br#"{"nbformat": 4, "cells": []} x"#).is_err());
    }

    #[test]
    fn cells_are_counted_across_worksheets() {
        let sheet = json!({"cells": vec![json!({"cell_type": "raw", "source": "x"}); 600]});
        let raw = json!({"nbformat": 3, "worksheets": [sheet, sheet, sheet]});
        let book = read(raw.to_string().as_bytes()).unwrap();
        assert_eq!((book.cells.len(), book.total_cells), (MAX_CELLS, 1_800));
        assert!(book.truncated);
        // Worksheets beside format 4's cells must not clear what was counted.
        let cells = "{},".repeat(MAX_CELLS + 4) + "{}";
        let raw = format!(r#"{{"nbformat": 4, "cells": [{cells}], "worksheets": [{{}}]}}"#);
        let book = read(raw.as_bytes()).unwrap();
        assert_eq!((book.total_cells, book.truncated), (MAX_CELLS + 5, true));
    }

    #[test]
    fn worksheets_share_one_cell_limit() {
        let sheets = vec![json!({"cells": [{"cell_type": "raw", "source": "x"}]}); MAX_CELLS + 7];
        let raw = json!({"nbformat": 3, "worksheets": sheets});
        let book = read(raw.to_string().as_bytes()).unwrap();
        assert_eq!(
            (book.cells.len(), book.total_cells, book.truncated),
            (MAX_CELLS, MAX_CELLS + 7, true)
        );
        // Empty worksheets take nothing from the limit.
        let mut sheets = vec![json!({}); MAX_CELLS * 2];
        sheets.push(json!({"cells": [{"cell_type": "raw", "source": "last"}]}));
        let raw = json!({"nbformat": 3, "worksheets": sheets});
        let book = read(raw.to_string().as_bytes()).unwrap();
        assert_eq!(
            (book.cells[0].source.as_str(), book.truncated),
            ("last", false)
        );
    }

    #[test]
    fn traceback_lines_and_other_output_types_are_capped_over_the_file() {
        let error = json!({"output_type": "error", "traceback": vec!["a"; MAX_TRACE_LINES]});
        let cell = |outputs: Value| json!({"cell_type": "code", "outputs": outputs});
        let raw = json!({"nbformat": 4, "cells": [
            cell(json!([error])), cell(json!([error]))]});
        let book = read(raw.to_string().as_bytes()).unwrap();
        assert!(book.truncated);
        assert_eq!(book.cells[1].outputs[0].data, ": ");

        let data: Map<String, Value> = (0..=MAX_OTHER_TYPES)
            .map(|i| (format!("x/{i}"), json!("")))
            .chain([("text/plain".to_string(), json!("kept"))])
            .collect();
        let raw = json!({"nbformat": 4, "cells": [
            cell(json!([{"output_type": "display_data", "data": data}]))]});
        let book = read(raw.to_string().as_bytes()).unwrap();
        assert!(book.truncated);
        assert_eq!(book.cells[0].outputs[0].data, "kept");

        // The types named for one output have a limit of their own.
        for (types, cut) in [(MAX_OUTPUTS, false), (MAX_OUTPUTS + 1, true)] {
            let data: Map<String, Value> =
                (0..types).map(|i| (format!("x/{i}"), json!(""))).collect();
            let raw = json!({"nbformat": 4, "cells": [
                cell(json!([{"output_type": "display_data", "data": data}]))]});
            let book = read(raw.to_string().as_bytes()).unwrap();
            assert_eq!(book.cells[0].outputs.len(), MAX_OUTPUTS);
            assert_eq!(book.truncated, cut, "{types} types");
        }
    }

    #[test]
    fn json_that_is_not_a_notebook_or_nests_too_deep_is_refused() {
        assert!(read(b"{}").is_err());
        assert!(read(b"[1]").is_err());
        assert!(read("[".repeat(100_000).as_bytes()).is_err());
        assert!(read(br#"{"nbformat": 2, "worksheets": []}"#)
            .unwrap_err()
            .contains("format 2"));
    }
}
