//! What the full-text indexes keep of a text that is gone.
//!
//! Deleting or emptying a row leaves its words in the index until a merge drops
//! them. `optimize` merges, but it can write the words of deleted rows out
//! again, as marks of what was deleted, and it does nothing about them the next
//! time. No query lists such a word, and a search through the bytes misses most
//! of them, because a page stores a word without the beginning it shares with
//! the one before. So whoever has to be rid of a text rebuilds the index from
//! its rows, and whoever has to know reads the pages.

use rusqlite::{Connection, Result};
use std::collections::BTreeSet;
use std::ops::Bound;

/// The full-text indexes of a store. Each holds its own rows.
pub const INDEXES: [&str; 3] = ["nodes_fts", "ask_fts", "ask_body_fts"];

/// Make every index anew from the rows it has, without a word of any other.
pub(crate) fn rebuild(conn: &Connection) -> Result<()> {
    for index in INDEXES {
        conn.execute(
            &format!("INSERT INTO {index}({index}) VALUES('rebuild')"),
            [],
        )?;
    }
    // Nothing deleted is left in them for a prune to compact. The table came
    // without a version of its own, so a snapshot of a store that no writer has
    // opened since may lack it.
    conn.execute_batch(crate::schema::FULL_TEXT_COMPACTION_TABLE)?;
    conn.execute("DELETE FROM full_text_compaction", [])?;
    Ok(())
}

/// The words that the pages of `index` hold and no row has.
pub fn words_of_deleted_rows(conn: &Connection, index: &str) -> Result<BTreeSet<Vec<u8>>> {
    let mut listed = BTreeSet::new();
    conn.execute_batch(&format!(
        "DROP TABLE IF EXISTS temp.listed_words;
         CREATE VIRTUAL TABLE temp.listed_words USING fts5vocab(main, {index}, row);"
    ))?;
    {
        let mut words = conn.prepare("SELECT term FROM temp.listed_words")?;
        let mut words = words.query([])?;
        while let Some(word) = words.next()? {
            listed.insert(word.get_ref(0)?.as_bytes()?.to_vec());
        }
    }
    conn.execute_batch("DROP TABLE temp.listed_words")?;

    // A page's number is its segment, a mark for another kind of page, its
    // height in the tree and its place. The words stand in those of height 0.
    let mut pages = conn.prepare(&format!(
        "SELECT id, block FROM {index}_data WHERE id >= (1 << 37) AND (id >> 31) & 63 = 0"
    ))?;
    let mut pages = pages.query([])?;
    let mut left = BTreeSet::new();
    while let Some(page) = pages.next()? {
        let id: i64 = page.get(0)?;
        let words = words_of_page(page.get_ref(1)?.as_blob()?).ok_or_else(|| {
            crate::db::refusal(format!(
                "page {id} of `{index}` is not laid out as expected"
            ))
        })?;
        left.extend(words.into_iter().filter(|word| !listed.contains(word)));
    }

    // Which page to look at for a word is told by the beginning of the first
    // word on it.
    let mut begins = conn.prepare(&format!("SELECT term FROM {index}_idx"))?;
    let mut begins = begins.query([])?;
    while let Some(begin) = begins.next()? {
        let begin = begin.get_ref(0)?.as_bytes()?.get(1..).unwrap_or_default();
        let begins_one_of = |words: &BTreeSet<Vec<u8>>| {
            words
                .range::<[u8], _>((Bound::Included(begin), Bound::Unbounded))
                .next()
                .is_some_and(|word| word.starts_with(begin))
        };
        if !begin.is_empty() && !begins_one_of(&listed) && !begins_one_of(&left) {
            left.insert(begin.to_vec());
        }
    }
    Ok(left)
}

/// The words of a leaf page, or `None` if it does not read as one.
///
/// Bytes 2 and 3 say where its content ends. The numbers after that are where
/// each word starts, counted from the one before. The first is stored whole,
/// the others as how much they share with the one before and what follows. All
/// begin with a byte that names the main index.
fn words_of_page(page: &[u8]) -> Option<Vec<Vec<u8>>> {
    let end = usize::from(u16::from_be_bytes([*page.get(2)?, *page.get(3)?]));
    let mut starts = page.get(end..)?;
    let content = &page[..end];
    let mut words = Vec::new();
    let (mut at, mut word) = (0usize, Vec::new());
    while !starts.is_empty() {
        at = at.checked_add(number(&mut starts)?)?;
        let mut rest = content.get(at..)?;
        let shared = if words.is_empty() {
            0
        } else {
            number(&mut rest)?
        };
        let more = number(&mut rest)?;
        if shared > word.len() {
            return None;
        }
        word.truncate(shared);
        word.extend_from_slice(rest.get(..more)?);
        words.push(word.get(1..)?.to_vec());
    }
    Some(words)
}

/// Take one of SQLite's variable-length numbers off the front of `bytes`. A
/// length or an offset within a page is far below what five bytes hold.
fn number(bytes: &mut &[u8]) -> Option<usize> {
    let mut value = 0usize;
    for _ in 0..5 {
        let (first, rest) = bytes.split_first()?;
        *bytes = rest;
        value = (value << 7) | usize::from(first & 0x7f);
        if first & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

/// Give every index of the store at `conn` the shape in which `optimize` keeps
/// the words of deleted rows: many small segments, merged once. Adds rows whose
/// text ends in `word`, far above the store's own, and deletes them again.
#[cfg(any(test, feature = "test-hooks"))]
pub fn leave_words_of_deleted_rows(conn: &Connection, word: &str) -> Result<()> {
    const FROM: i64 = 1 << 40;
    for index in INDEXES {
        let column: String = conn.query_row(
            &format!("SELECT name FROM pragma_table_info('{index}') LIMIT 1"),
            [],
            |row| row.get(0),
        )?;
        let optimize = format!("INSERT INTO {index}({index}) VALUES('optimize')");
        for row in 0..300 {
            conn.execute(
                &format!("INSERT INTO {index}(rowid, {column}) VALUES (?1, ?2)"),
                rusqlite::params![FROM + row, format!("shared{row}{word}")],
            )?;
        }
        conn.execute(&optimize, [])?;
        conn.execute(&format!("DELETE FROM {index} WHERE rowid >= ?1"), [FROM])?;
        conn.execute(&optimize, [])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(rows: &[&str]) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        for index in INDEXES {
            conn.execute_batch(&format!(
                "CREATE VIRTUAL TABLE {index} USING fts5(body, tokenize='unicode61')"
            ))
            .unwrap();
            for row in rows {
                conn.execute(&format!("INSERT INTO {index}(body) VALUES (?1)"), [row])
                    .unwrap();
            }
        }
        conn
    }

    /// The premise of the count: every word that a query can find is read from
    /// the pages, whatever it shares with its neighbours and however long.
    #[test]
    fn the_pages_are_read_as_they_are_written() {
        let long = "x".repeat(300);
        let mut rows: Vec<String> = (0..3000).map(|n| format!("word{n} wordy{n}")).collect();
        rows.push(format!("{long} \u{e4}rger \u{4e2d}\u{6587} a"));
        let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
        let conn = index(&rows);
        let mut read = BTreeSet::new();
        let mut pages = conn
            .prepare("SELECT block FROM ask_fts_data WHERE id >= (1 << 37) AND (id >> 31) & 63 = 0")
            .unwrap();
        let mut pages = pages.query([]).unwrap();
        while let Some(page) = pages.next().unwrap() {
            let words = words_of_page(page.get_ref(0).unwrap().as_blob().unwrap()).unwrap();
            read.extend(
                words
                    .into_iter()
                    .map(|word| String::from_utf8(word).unwrap()),
            );
        }
        assert_eq!(read.len(), 6004);
        for word in [
            "word0",
            "wordy2999",
            long.as_str(),
            "arger",
            "\u{4e2d}\u{6587}",
            "a",
        ] {
            assert!(read.contains(word), "{word}");
        }
        assert!(words_of_deleted_rows(&conn, "ask_fts").unwrap().is_empty());
    }

    /// Why nothing here relies on `optimize`.
    #[test]
    fn a_rebuild_drops_what_a_merge_keeps() {
        let conn = index(&["kept"]);
        leave_words_of_deleted_rows(&conn, "gone").unwrap();
        for index in INDEXES {
            assert_eq!(
                words_of_deleted_rows(&conn, index).unwrap().len(),
                300,
                "{index}"
            );
        }
        rebuild(&conn).unwrap();
        for index in INDEXES {
            assert_eq!(
                words_of_deleted_rows(&conn, index).unwrap().len(),
                0,
                "{index}"
            );
            let found: i64 = conn
                .query_row(
                    &format!("SELECT count(*) FROM {index} WHERE {index} MATCH 'kept'"),
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(found, 1, "{index}");
        }
    }

    /// The beginnings that lead to a page are words of a row, too.
    #[test]
    fn a_beginning_no_row_has_is_found() {
        let conn = index(&["kept"]);
        conn.execute("UPDATE nodes_fts_idx SET term = CAST('0gon' AS BLOB)", [])
            .unwrap();
        let left = words_of_deleted_rows(&conn, "nodes_fts").unwrap();
        assert_eq!(left, BTreeSet::from([b"gon".to_vec()]));
    }

    /// A page that cannot be read is not one without such words.
    #[test]
    fn a_page_of_another_layout_is_refused() {
        let conn = index(&["kept"]);
        conn.execute(
            "UPDATE ask_fts_data SET block = x'0000000901' WHERE id >= (1 << 37)",
            [],
        )
        .unwrap();
        assert!(words_of_deleted_rows(&conn, "ask_fts").is_err());
        for page in [&[][..], &[0, 0, 0], &[0, 0, 0, 9, 1], &[0, 0, 0, 5, 9, 4]] {
            assert_eq!(words_of_page(page), None, "{page:?}");
        }
    }
}
