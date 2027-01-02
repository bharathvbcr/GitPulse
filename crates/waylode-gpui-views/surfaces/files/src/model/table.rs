// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A delimited file as a table that sorts and filters. Ported from
//! `src/lib/files/preview/tableModel.ts`.

use std::cmp::Ordering;

use waylode_explorer::formats::TablePreview;

use super::file_tree::compare_names;

pub const MIN_COLUMN_WIDTH: f32 = 48.;
pub const MAX_COLUMN_WIDTH: f32 = 1200.;
const MAX_FIRST_WIDTH: f32 = 360.;
const SAMPLE_ROWS: usize = 200;
/// A longer cell is cut when drawn; copying gives all of it.
pub const MAX_CELL_CHARS: usize = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sort {
    pub column: usize,
    pub descending: bool,
}

/// A record by its place; with the header row off the header is record 0.
pub fn record(table: &TablePreview, header: bool, index: usize) -> &[String] {
    if header || table.header.is_empty() {
        &table.rows[index]
    } else if index == 0 {
        &table.header
    } else {
        &table.rows[index - 1]
    }
}

pub fn record_count(table: &TablePreview, header: bool) -> usize {
    table.rows.len() + usize::from(!header && !table.header.is_empty())
}

pub fn column_count(table: &TablePreview) -> usize {
    let rows = table.rows.iter().map(Vec::len).max().unwrap_or(0);
    rows.max(table.header.len())
}

pub fn column_label(table: &TablePreview, column: usize, header: bool) -> String {
    let name = table
        .header
        .get(column)
        .map(|it| it.trim())
        .filter(|it| header && !it.is_empty());
    name.map_or_else(|| format!("Column {}", column + 1), str::to_string)
}

/// A plain decimal. `1,000`, `0x1f` and `Infinity` are text.
pub fn number(cell: &str) -> Option<f64> {
    let cell = cell.trim();
    let plain = |it: u8| it.is_ascii_digit() || matches!(it, b'+' | b'-' | b'.' | b'e' | b'E');
    if cell.is_empty() || !cell.bytes().all(plain) {
        return None;
    }
    cell.parse().ok().filter(|it: &f64| it.is_finite())
}

/// The records a filter keeps, in the order asked for.
pub fn view(table: &TablePreview, header: bool, filter: &str, sort: Option<Sort>) -> Vec<usize> {
    let needle = filter.trim().to_lowercase();
    let cells = |i| record(table, header, i);
    let mut view: Vec<usize> = (0..record_count(table, header))
        .filter(|&i| {
            needle.is_empty()
                || cells(i)
                    .iter()
                    .any(|it| it.to_lowercase().contains(&needle))
        })
        .collect();
    let Some(Sort { column, descending }) = sort else {
        return view;
    };
    let cell = |i: usize| cells(i).get(column).map_or("", |it| it.trim());
    let mut keyed: Vec<(usize, Option<f64>)> = view.iter().map(|&i| (i, number(cell(i)))).collect();
    // The sort is stable, so equal cells keep the order of the file.
    keyed.sort_by(|(a, x), (b, y)| {
        let (left, right) = (cell(*a), cell(*b));
        // Empty cells stay last either way.
        match (left.is_empty(), right.is_empty()) {
            (true, true) => return Ordering::Equal,
            (true, false) => return Ordering::Greater,
            (false, true) => return Ordering::Less,
            _ => {}
        }
        let order = match (x, y) {
            (Some(x), Some(y)) => x.total_cmp(y),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => compare_names(left, right),
        };
        if descending {
            order.reverse()
        } else {
            order
        }
    });
    view.clear();
    view.extend(keyed.into_iter().map(|(i, _)| i));
    view
}

/// Ascending, descending, then the order of the file.
pub fn next_sort(current: Option<Sort>, column: usize) -> Option<Sort> {
    match current {
        Some(it) if it.column == column => (!it.descending).then_some(Sort {
            column,
            descending: true,
        }),
        _ => Some(Sort {
            column,
            descending: false,
        }),
    }
}

pub fn clamp_width(width: f32) -> f32 {
    if width.is_finite() {
        width.round().clamp(MIN_COLUMN_WIDTH, MAX_COLUMN_WIDTH)
    } else {
        MIN_COLUMN_WIDTH
    }
}

pub fn first_widths(table: &TablePreview) -> Vec<f32> {
    (0..column_count(table))
        .map(|column| {
            let length = |row: &Vec<String>| row.get(column).map_or(0, |it| it.chars().count());
            let rows = table.rows.iter().take(SAMPLE_ROWS).map(length).max();
            let chars = rows.unwrap_or(0).max(length(&table.header) + 3);
            clamp_width(chars as f32 * 7.5 + 20.).min(MAX_FIRST_WIDTH)
        })
        .collect()
}

/// A row as spreadsheets paste it: a cell is quoted only when it must be.
pub fn joined_row<S: AsRef<str>>(cells: &[S], delimiter: &str) -> String {
    let quoted = |cell: &str| {
        if cell.contains(delimiter) || cell.contains(['"', '\r', '\n']) {
            format!("\"{}\"", cell.replace('"', "\"\""))
        } else {
            cell.to_string()
        }
    };
    let cells: Vec<String> = cells.iter().map(|it| quoted(it.as_ref())).collect();
    cells.join(delimiter)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(header: &[&str], rows: &[&[&str]]) -> TablePreview {
        let owned = |row: &[&str]| row.iter().map(|it| it.to_string()).collect::<Vec<_>>();
        TablePreview {
            delimiter: ",".into(),
            header: owned(header),
            rows: rows.iter().map(|it| owned(it)).collect(),
            total_rows: rows.len(),
            truncated: false,
            ragged_rows: 0,
        }
    }

    #[test]
    fn the_first_record_is_data_when_the_header_is_off() {
        let data = table(&["name", ""], &[&["a", "1"], &["b", "2", "extra"]]);
        assert_eq!(
            (record_count(&data, true), record_count(&data, false)),
            (2, 3)
        );
        assert_eq!(record(&data, false, 0), ["name", ""]);
        assert_eq!(record_count(&table(&[], &[]), false), 0);
        assert_eq!(column_count(&data), 3);
        let labels =
            [(0, true), (1, true), (2, true), (0, false)].map(|(c, h)| column_label(&data, c, h));
        assert_eq!(labels, ["name", "Column 2", "Column 3", "Column 1"]);
    }

    #[test]
    fn sorts_numbers_by_value_before_text_and_empty_cells_last() {
        let rows: Vec<Vec<&str>> = ["10", "9", "", "apple", "-1.5", "Banana", "9"]
            .map(|it| vec![it])
            .into();
        let rows: Vec<&[&str]> = rows.iter().map(Vec::as_slice).collect();
        let data = table(&["v"], &rows);
        let by = |descending| {
            view(
                &data,
                true,
                "",
                Some(Sort {
                    column: 0,
                    descending,
                }),
            )
        };
        assert_eq!(by(false), [4, 1, 6, 0, 3, 5, 2]);
        assert_eq!(by(true), [5, 3, 0, 1, 6, 4, 2]);
    }

    #[test]
    fn filters_on_any_cell_ignoring_case() {
        let people = table(
            &["n", "c"],
            &[&["Zoe", "Paris"], &["Al", "paris"], &["Bo", "Rome"]],
        );
        assert_eq!(view(&people, true, " PARIS ", None), [0, 1]);
        let sort = Some(Sort {
            column: 0,
            descending: false,
        });
        assert_eq!(view(&people, true, "paris", sort), [1, 0]);
        assert!(view(&people, true, "x", None).is_empty());
    }

    #[test]
    fn reads_only_plain_decimals_as_numbers() {
        assert_eq!(number(" 1e3 "), Some(1000.));
        for cell in ["1.", "1.5", ".5", "-12.0e-3", "+7"] {
            assert!(number(cell).is_some(), "{cell}");
        }
        for cell in [
            "", "0x1f", "1,000", "1a", "Infinity", ".", "1..2", "e3", "1.e", "5.5.5",
        ] {
            assert_eq!(number(cell), None, "{cell}");
        }
    }

    #[test]
    fn cycles_the_sort_and_bounds_the_widths() {
        let up = next_sort(None, 1);
        let down = next_sort(up, 1);
        assert_eq!(
            (up.unwrap().descending, down.unwrap().descending),
            (false, true)
        );
        assert_eq!(next_sort(down, 1), None);
        assert_eq!(
            next_sort(down, 2),
            Some(Sort {
                column: 2,
                descending: false
            })
        );
        assert_eq!(clamp_width(1.), MIN_COLUMN_WIDTH);
        assert_eq!(clamp_width(1e9), MAX_COLUMN_WIDTH);
        assert_eq!(clamp_width(f32::NAN), MIN_COLUMN_WIDTH);
        let long = "x".repeat(5000);
        let widths = first_widths(&table(&["a", "b"], &[&["1", &long]]));
        assert!(widths[0] < widths[1] && widths[1] <= 360.);
    }

    #[test]
    fn quotes_only_what_would_break_the_row() {
        assert_eq!(joined_row(&["a", "b c", "1"], "\t"), "a\tb c\t1");
        assert_eq!(
            joined_row(&["say \"hi\"", "two\nlines", "a\tb"], "\t"),
            "\"say \"\"hi\"\"\"\t\"two\nlines\"\t\"a\tb\""
        );
    }
}
