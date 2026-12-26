// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Delimiter-separated tables (RFC 4180, with the delimiter worked out for
//! `.csv`).

use super::TablePreview;
use std::borrow::Cow;

const MAX_ROWS: usize = 5_000;
const MAX_COLUMNS: usize = 256;
/// Kept cells across all rows. Rows past it are counted, not carried.
const MAX_CELLS: usize = 200_000;
const MAX_CELL_CHARS: usize = 2_000;
/// Records looked at when choosing a `.csv` delimiter.
const SNIFF_RECORDS: usize = 40;
const SNIFF_BYTES: usize = 64 * 1024;

pub(super) fn read(bytes: &[u8], delimiter: Option<char>) -> Result<TablePreview, String> {
    let text = decode(bytes)?;
    let (declared, body) = separator_line(&text);
    let delimiter = declared.or(delimiter).unwrap_or_else(|| sniff(body));
    match parse(body, delimiter, true) {
        Ok(table) => Ok(table),
        // Tab- and pipe-separated files usually carry quotes as plain text.
        Err(_) if delimiter == '\t' || delimiter == '|' => parse(body, delimiter, false),
        Err(reason) => Err(reason),
    }
}

/// UTF-8, or UTF-16 when a byte order mark says so (Excel's "Unicode text").
fn decode(bytes: &[u8]) -> Result<Cow<'_, str>, String> {
    let utf16 = |read: fn([u8; 2]) -> u16| {
        let units = bytes[2..].as_chunks::<2>().0.iter().map(|pair| read(*pair));
        char::decode_utf16(units)
            .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect::<String>()
    };
    if bytes.starts_with(&[0xff, 0xfe]) {
        return Ok(Cow::Owned(utf16(u16::from_le_bytes)));
    }
    if bytes.starts_with(&[0xfe, 0xff]) {
        return Ok(Cow::Owned(utf16(u16::from_be_bytes)));
    }
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    if bytes.contains(&0) {
        return Err("The file holds binary data, not a text table.".into());
    }
    Ok(String::from_utf8_lossy(bytes))
}

/// Excel's `sep=;` first line, which names the delimiter and is not a record.
fn separator_line(text: &str) -> (Option<char>, &str) {
    let Some(rest) = text
        .strip_prefix("sep=")
        .or_else(|| text.strip_prefix("SEP="))
    else {
        return (None, text);
    };
    let mut chars = rest.chars();
    match chars.next() {
        Some(c @ (',' | ';' | '|' | '\t')) => {
            let after = chars.as_str();
            match after
                .strip_prefix("\r\n")
                .or_else(|| after.strip_prefix(['\n', '\r']))
            {
                Some(body) => (Some(c), body),
                None => (None, text),
            }
        }
        _ => (None, text),
    }
}

/// The delimiter whose records agree most often on a width of two or more.
/// Quoting is honoured, so a comma inside a quoted cell never votes.
fn sniff(text: &str) -> char {
    let mut end = text.len().min(SNIFF_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let cut = end < text.len();
    let mut best = (0usize, 0usize, ',');
    for delimiter in [',', ';', '\t', '|'] {
        let mut widths = Vec::new();
        let _ = records(&text[..end], delimiter, true, &mut |record| {
            widths.push(record.width);
            widths.len() < SNIFF_RECORDS
        });
        // The last record of a cut sample is probably half a record.
        if cut && widths.len() > 1 && widths.len() < SNIFF_RECORDS {
            widths.pop();
        }
        let Some(&first) = widths.first() else {
            continue;
        };
        if first < 2 {
            continue;
        }
        let agree = widths.iter().filter(|&&width| width == first).count();
        let score = agree * 1_000 / widths.len();
        if (score, first) > (best.0, best.1) {
            best = (score, first, delimiter);
        }
    }
    best.2
}

struct Record {
    /// Fields up to [`MAX_COLUMNS`].
    fields: Vec<String>,
    /// Fields the record really has.
    width: usize,
    /// A column or part of a cell was left out.
    cut: bool,
}

/// Walks the records of `text` until `each` returns false. Blank lines are not
/// records.
fn records(
    text: &str,
    delimiter: char,
    quoting: bool,
    each: &mut dyn FnMut(Record) -> bool,
) -> Result<(), String> {
    let mut chars = text.chars().peekable();
    let mut line = 1usize;
    while chars.peek().is_some() {
        let mut record = Record {
            fields: Vec::new(),
            width: 0,
            cut: false,
        };
        let mut quoted_any = false;
        loop {
            let mut field = String::new();
            let mut length = 0usize;
            let keep = record.width < MAX_COLUMNS;
            let mut push = |c: char| {
                length += 1;
                if keep && length <= MAX_CELL_CHARS {
                    field.push(c);
                }
            };
            if quoting && chars.peek() == Some(&'"') {
                quoted_any = true;
                chars.next();
                let opened = line;
                loop {
                    match chars.next() {
                        None => {
                            return Err(format!(
                                "A quoted cell that opens on line {opened} is never closed."
                            ))
                        }
                        Some('"') if chars.peek() == Some(&'"') => {
                            chars.next();
                            push('"');
                        }
                        Some('"') => break,
                        Some(c) => {
                            line += usize::from(c == '\n');
                            push(c);
                        }
                    }
                }
            }
            // An unquoted cell, or stray text after a closing quote.
            let end = loop {
                match chars.next() {
                    None => break None,
                    Some(c) if c == delimiter => break Some(c),
                    Some('\r') => {
                        chars.next_if_eq(&'\n');
                        break Some('\n');
                    }
                    Some('\n') => break Some('\n'),
                    Some(c) => push(c),
                }
            };
            record.width += 1;
            if keep {
                if length > MAX_CELL_CHARS {
                    field.push('\u{2026}');
                    record.cut = true;
                }
                record.fields.push(field);
            } else {
                record.cut = true;
            }
            if end != Some(delimiter) {
                line += usize::from(end.is_some());
                break;
            }
        }
        let blank = record.width == 1 && !quoted_any && record.fields[0].is_empty();
        if !blank && !each(record) {
            return Ok(());
        }
    }
    Ok(())
}

fn parse(text: &str, delimiter: char, quoting: bool) -> Result<TablePreview, String> {
    let mut table = TablePreview {
        delimiter: delimiter.to_string(),
        header: Vec::new(),
        rows: Vec::new(),
        total_rows: 0,
        truncated: false,
        ragged_rows: 0,
    };
    let mut header_width = None;
    let mut cells = 0usize;
    records(text, delimiter, quoting, &mut |record| {
        let Some(width) = header_width else {
            header_width = Some(record.width);
            table.truncated |= record.cut;
            table.header = record.fields;
            return true;
        };
        table.total_rows += 1;
        table.ragged_rows += usize::from(record.width != width);
        cells += record.fields.len();
        if table.rows.len() < MAX_ROWS && cells <= MAX_CELLS {
            table.truncated |= record.cut;
            table.rows.push(record.fields);
        } else {
            table.truncated = true;
        }
        true
    })?;
    Ok(table)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn csv(text: &str) -> TablePreview {
        read(text.as_bytes(), None).unwrap()
    }

    #[test]
    fn quoting_follows_rfc_4180() {
        let table = csv("name,note\r\n\"Doe, J\",\"said \"\"hi\"\"\r\ntwice\"\r\nplain,\r\n");
        assert_eq!(table.header, ["name", "note"]);
        assert_eq!(table.rows[0], ["Doe, J", "said \"hi\"\r\ntwice"]);
        assert_eq!(table.rows[1], ["plain", ""]);
        assert_eq!((table.total_rows, table.ragged_rows), (2, 0));
        assert!(!table.truncated);
    }

    #[test]
    fn the_csv_delimiter_comes_from_the_content() {
        assert_eq!(csv("a;b\n1,5;2\n3,5;4\n").delimiter, ";");
        assert_eq!(csv("a\tb\n1\t2\n").delimiter, "\t");
        assert_eq!(csv("a|b|c\n1|2|3\n").delimiter, "|");
        // Commas inside quotes do not vote.
        assert_eq!(csv("a;b\n\"1,2,3\";x\n\"4,5,6\";y\n").delimiter, ";");
        assert_eq!(csv("single\nvalue\n").delimiter, ",");
        let declared = csv("sep=;\r\na;b,c\r\n");
        assert_eq!(
            (declared.delimiter.as_str(), declared.header.len()),
            (";", 2)
        );
    }

    #[test]
    fn tsv_and_psv_keep_stray_quotes_as_text() {
        let table = read(b"size\tname\n5\" \t\"open\n", Some('\t')).unwrap();
        assert_eq!(table.rows[0], ["5\" ", "\"open"]);
        let reason = read(b"a,b\n1,\"open\n2,3\n", None).unwrap_err();
        assert!(reason.contains("line 2"), "{reason}");
    }

    #[test]
    fn byte_order_marks_never_reach_the_first_cell() {
        assert_eq!(csv("\u{feff}a,b\n").header, ["a", "b"]);
        let mut utf16 = vec![0xff, 0xfe];
        for unit in "é\tb\n1\t2\n".encode_utf16() {
            utf16.extend(unit.to_le_bytes());
        }
        let table = read(&utf16, None).unwrap();
        assert_eq!(table.header, ["é", "b"]);
        assert_eq!(table.rows, [["1", "2"]]);
    }

    #[test]
    fn uneven_records_are_counted_and_blank_lines_are_not_records() {
        let table = csv("a,b\n1\n\n1,2,3\n4,5\n\n");
        assert_eq!((table.total_rows, table.ragged_rows), (3, 2));
        assert_eq!(csv("").header, Vec::<String>::new());
    }

    #[test]
    fn every_cap_sets_truncated_and_the_row_count_stays_true() {
        let rows = csv(&format!("a,b\n{}", "1,2\n".repeat(MAX_ROWS + 7)));
        assert_eq!(rows.rows.len(), MAX_ROWS);
        assert_eq!(rows.total_rows, MAX_ROWS + 7);
        assert!(rows.truncated);

        let wide = csv(&format!("{}\n", "x,".repeat(MAX_COLUMNS + 3)));
        assert_eq!(wide.header.len(), MAX_COLUMNS);
        assert!(wide.truncated);

        let long = csv(&format!("a,b\n{},2\n", "é".repeat(MAX_CELL_CHARS + 1)));
        assert!(long.truncated);
        assert!(long.rows[0][0].ends_with('\u{2026}'));
        assert_eq!(long.rows[0][0].chars().count(), MAX_CELL_CHARS + 1);

        let row = format!("{}\n", ["1"; 200].join(","));
        let many = csv(&row.repeat(1_500));
        assert_eq!(many.rows.len(), MAX_CELLS / 200);
        assert_eq!(many.total_rows, 1_499);
        assert!(many.truncated);
    }
}
