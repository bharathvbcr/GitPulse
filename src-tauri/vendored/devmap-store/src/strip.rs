//! Taking the text of string literals out of a store before it is exported.
//!
//! What an archive must not carry is what a program says, not how it is built:
//! names, paths, spans and edges stay, and so do the paths code is wired by
//! (an import, a route), less any credential in them. Everything a literal
//! says goes, with the prose around it (docstrings, signatures, diagnostics).
//!
//! Every table has an entry in [`TABLES`]. One that has none stops the export:
//! a relation added later must be decided on before it can leave the machine.

use anyhow::{bail, Context, Result};
use devmap_extract::quoted::withhold_string_contents;
use devmap_extract::secret::{withhold_values_json, WITHHELD_LITERAL_VALUE};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use crate::db::{payload_digest, Store};
use crate::full_text;
use crate::payload_codec::{compress_document, decode_value};
use crate::seed::{sidecar, SQLITE_SIDECARS};

/// What a stripped document's extractor identity ends in. A build reads such a
/// file again instead of reusing its document; a reader does not mind.
pub(crate) const STRIPPED: &str = ":stripped";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fate {
    /// Names, paths, spans, counts and hashes.
    Kept,
    /// Rewritten without its literals by a function of this module.
    Rewritten,
    /// Holds literals, or could be read back into them, and is made again from
    /// the source when it is needed.
    Emptied,
}

/// Where a row stands once the generation it came from is gone. The clean-up
/// after an extractor withholds more goes by it: see `db/clean.rs`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Past {
    /// Deleted with its generation, or swept when nothing names it.
    Follows,
    /// Kept for a later run whatever its age, so the clean-up empties it.
    Outlives,
    /// Paths, commits and counts, which no rule withholds.
    Names,
}

use Fate::{Emptied, Kept, Rewritten};
use Past::{Follows, Names, Outlives};

/// What becomes of every table of the current schema: in an archive, and in a
/// store that is cleaned. The full-text indexes are named by their virtual
/// table; SQLite's own shadow tables follow it.
const TABLES: &[(&str, Fate, Past)] = &[
    ("ask_body_fts", Emptied, Follows),
    ("ask_fts", Rewritten, Follows),
    ("attribution_chunks", Emptied, Follows),
    ("breaking_file_decl_cache", Emptied, Outlives),
    ("breaking_range_verdict_cache", Emptied, Outlives),
    ("build_history", Kept, Names),
    ("clone_block_rows", Kept, Follows),
    ("dead_labels", Rewritten, Follows),
    ("dead_lists", Kept, Follows),
    ("dead_reports", Rewritten, Follows),
    ("delta_file_state", Emptied, Outlives),
    ("delta_patch_meta", Emptied, Outlives),
    ("delta_patch_prior_payloads", Emptied, Outlives),
    ("delta_resolution_meta", Emptied, Outlives),
    ("delta_resolver_patches", Emptied, Outlives),
    ("digest_rows", Kept, Follows),
    ("edge_facts", Kept, Follows),
    ("extraction_cache", Emptied, Outlives),
    ("extraction_retry", Emptied, Outlives),
    ("file_payloads", Rewritten, Follows),
    ("file_rows", Kept, Follows),
    ("fts_integrity_watermark", Kept, Names),
    ("full_text_compaction", Kept, Names),
    ("generation_analysis_meta", Kept, Follows),
    ("generation_coverage_gaps", Rewritten, Follows),
    ("generation_edge_snapshots", Kept, Follows),
    ("generation_file_coupling", Kept, Follows),
    ("generation_file_subsystems", Kept, Follows),
    ("generation_god_nodes", Kept, Follows),
    ("generation_import_cycles", Kept, Follows),
    ("generation_intel_meta", Kept, Follows),
    ("generation_layers", Kept, Follows),
    ("generation_package_deps", Kept, Follows),
    ("generation_package_members", Kept, Follows),
    ("generation_packages", Kept, Follows),
    ("generation_scoped_attribution_buckets", Emptied, Follows),
    ("generation_status_summary", Kept, Follows),
    ("generation_subsystem_edges", Kept, Follows),
    ("generation_subsystems", Kept, Follows),
    ("generation_summary_snapshots", Emptied, Follows),
    ("generations", Rewritten, Follows),
    ("ledger_rows", Rewritten, Follows),
    ("ledger_text_shapes", Rewritten, Follows),
    ("ledger_texts", Kept, Follows),
    ("literal_rows", Emptied, Follows),
    ("literal_values", Emptied, Follows),
    ("nodes_fts", Kept, Follows),
    ("nodes_fts_map", Kept, Follows),
    ("paths", Kept, Names),
    ("payload_nodes", Kept, Follows),
    ("payload_route_sites", Rewritten, Follows),
    ("payload_routes", Rewritten, Follows),
    ("pending_paths", Kept, Names),
    ("pending_state", Kept, Names),
    ("reader_compat", Kept, Names),
    ("seed_rebind", Kept, Names),
    ("symbol_text_sweep", Kept, Names),
    ("symbol_texts", Rewritten, Follows),
];

/// Take the text of string literals out of the staged snapshot at `staged`.
///
/// The rows are rewritten, and the file is then written anew, so no page keeps
/// what a row held. The finished file is gone through a second time: it
/// replaces the snapshot only if there was nothing left to take out.
pub fn strip_staged_literals(staged: &Path) -> Result<()> {
    let vacuumed = sidecar(staged, ".vacuumed");
    let _ = std::fs::remove_file(&vacuumed);
    let mut conn = Connection::open(staged).with_context(|| {
        format!(
            "cannot open staged store {} to strip literals",
            staged.display()
        )
    })?;
    conn.execute_batch("PRAGMA trusted_schema = OFF; PRAGMA secure_delete = ON;")?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut said = HashMap::new();
    rewrite(&tx, &mut said, None)?;
    // A literal relation that is no longer the tables above would still answer.
    for relation in ["payload_literals", "generation_literals"] {
        let answers: bool = tx.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM {relation})"),
            [],
            |row| row.get(0),
        )?;
        if answers {
            bail!("literal scrub left rows in `{relation}`; the archive was not written");
        }
    }
    if let Some(table) = undecided_table(&tx)? {
        bail!("table `{table}` is not known to be free of literals; the archive was not written");
    }
    Store::retire_symbol_texts(&tx, true)?;
    full_text::rebuild(&tx)?;
    tx.commit()?;
    let target = vacuumed
        .to_str()
        .context("vacuumed staged store path is not valid UTF-8")?;
    conn.execute("VACUUM INTO ?1", [target])
        .with_context(|| format!("VACUUM INTO {target} failed after literal scrubbing"))?;
    conn.close().map_err(|(_, error)| error)?;

    let mut places = BTreeSet::new();
    let left = {
        let mut finished = Connection::open(&vacuumed)?;
        let tx = finished.transaction()?;
        // Rolled back on drop: this pass only counts.
        let mut left = rewrite(&tx, &mut said, Some(&mut places))?;
        for index in full_text::INDEXES {
            let words = full_text::words_of_deleted_rows(&tx, index)?.len();
            if words > 0 {
                places.insert(format!("{index} (words of deleted rows)"));
            }
            left += words;
        }
        left
    };
    if left > 0 {
        let _ = std::fs::remove_file(&vacuumed);
        bail!(
            "{left} row(s) still held literals after the scrub, in {}; the archive was not written",
            Vec::from_iter(places).join("; ")
        );
    }

    for suffix in SQLITE_SIDECARS {
        let _ = std::fs::remove_file(sidecar(staged, suffix));
    }
    let _ = std::fs::remove_file(staged);
    std::fs::rename(&vacuumed, staged).with_context(|| {
        format!(
            "failed to replace staged store {} with vacuumed copy",
            staged.display()
        )
    })
}

/// A table that [`TABLES`] says nothing about.
fn undecided_table(conn: &Connection) -> Result<Option<String>> {
    let mut tables = conn.prepare(
        "SELECT name FROM sqlite_master
          WHERE type = 'table' AND name NOT LIKE 'sqlite!_%' ESCAPE '!'
          ORDER BY name",
    )?;
    let mut rows = tables.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(0)?;
        let shadowed = ["_data", "_idx", "_content", "_docsize", "_config"]
            .iter()
            .find_map(|suffix| name.strip_suffix(suffix))
            .filter(|index| index.ends_with("_fts"))
            .unwrap_or(&name);
        if !TABLES.iter().any(|(table, ..)| *table == shadowed) {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

/// Empty the tables whose rows outlive the generation they were made from. All
/// of them are caches; the next run that needs one makes it again.
pub(crate) fn empty_what_outlives_its_generation(conn: &Connection) -> rusqlite::Result<()> {
    for (table, _, past) in TABLES {
        if *past == Outlives {
            conn.execute(&format!("DELETE FROM {table}"), [])?;
        }
    }
    Ok(())
}

/// Apply [`TABLES`] and return how many rows changed: none, for a store that
/// has been through this. `said` maps each annotation that was changed to what
/// is kept of it. It is handed from one pass to the next, so that a verdict
/// that still repeats the first form is found by the second.
fn rewrite(
    conn: &Connection,
    said: &mut HashMap<String, String>,
    mut places: Option<&mut BTreeSet<String>>,
) -> Result<usize> {
    let mut changed = 0;
    let explain = places.is_some();
    let mut count = |place: &str, rows: usize| {
        if let (Some(places), true) = (places.as_deref_mut(), rows > 0) {
            places.insert(place.to_string());
        }
        changed += rows;
    };
    for (table, fate, _) in TABLES {
        if *fate == Emptied && *table != "ask_body_fts" {
            count(table, conn.execute(&format!("DELETE FROM {table}"), [])?);
        }
    }
    // Emptied by value: a symbol without a row here reads as a damaged index.
    let bodies = conn.execute("UPDATE ask_body_fts SET body = '' WHERE body <> ''", [])?;
    count("ask_body_fts.body", bodies);
    let docstrings = conn.execute(
        "UPDATE ask_fts SET docstring = '' WHERE docstring <> ''",
        [],
    )?;
    count("ask_fts.docstring", docstrings);
    let identities = conn.execute(
        "UPDATE file_payloads SET analyzer_version = analyzer_version || ?1
          WHERE substr(analyzer_version, -length(?1)) <> ?1",
        [STRIPPED],
    )?;
    count("file_payloads.analyzer_version", identities);
    let mut fields = explain.then(BTreeSet::new);
    let documents = rewrite_payloads(conn, said, fields.as_mut())?;
    let fields = Vec::from_iter(fields.unwrap_or_default()).join(", ");
    count(&format!("file_payloads ({fields})"), documents);
    count("payload_routes", rewrite_routes(conn)?);
    count("ledger_rows.receiver_id", rewrite_receivers(conn)?);
    count("ledger_text_shapes", rewrite_ledger_reasons(conn)?);
    count("dead_labels", rewrite_dead_reasons(conn, said)?);
    count("generation_coverage_gaps.reason", rewrite_gaps(conn)?);
    Ok(changed)
}

/// Every payload document, and in `said` each annotation whose text changed:
/// a verdict stored elsewhere may repeat it.
///
/// `fields` gets the language and the field of up to [`NAMED_FIELDS`] changes,
/// for a message that has to say where text was left and not what it says.
fn rewrite_payloads(
    conn: &Connection,
    said: &mut HashMap<String, String>,
    mut fields: Option<&mut BTreeSet<String>>,
) -> Result<usize> {
    const NAMED_FIELDS: usize = 5;
    let mut changed = 0;
    let ids = conn
        .prepare("SELECT payload_id FROM file_payloads")?
        .query_map([], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut read = conn.prepare(
        "SELECT parse_outcome_json, engine_json, extraction_json, entry_wiring_json
           FROM file_payloads WHERE payload_id = ?1",
    )?;
    let mut write = conn.prepare(
        "UPDATE file_payloads
            SET parse_outcome_json = ?2, extraction_json = ?3, payload_digest = ?4,
                entry_wiring_json = ?5
          WHERE payload_id = ?1",
    )?;
    for id in ids {
        let (outcome, engine, document, entries) = read.query_row([id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                decode_value(row.get_ref(2)?, "file_payloads.extraction_json")?.into_owned(),
                row.get::<_, Option<String>>(3)?,
            ))
        })?;
        let mut parsed: Value = serde_json::from_str(&document).with_context(|| {
            format!("failed to parse file_payloads row {id} during literal scrub")
        })?;
        let mut parsed_outcome: Value = serde_json::from_str(&outcome)?;
        // The entry points' annotations, repeated beside the document.
        let mut entries = entries
            .map(|entries| serde_json::from_str::<Value>(&entries))
            .transpose()?;
        let mut touched = withhold_document(&mut parsed, said)
            | withhold_strings(&mut parsed_outcome, &mut first_line);
        for entry in items_of(entries.as_mut()) {
            touched |= entry.get_mut("details").is_some_and(|details| {
                withhold_strings(details, &mut |text| said.get(text).cloned())
            });
        }
        if touched {
            if let Some(fields) = fields.as_mut().filter(|fields| fields.len() < NAMED_FIELDS) {
                let language = parsed["language"].as_str().unwrap_or("?").to_string();
                let before: Value = serde_json::from_str(&document)?;
                let field = changed_field(&before, &parsed).unwrap_or_default();
                fields.insert(format!("{language}: {field}"));
            }
            let document = serde_json::to_string(&parsed)?;
            let outcome = serde_json::to_string(&parsed_outcome)?;
            let digest = payload_digest(&outcome, &engine, &document);
            changed += write.execute(params![
                id,
                outcome,
                compress_document(&document)?,
                digest.as_slice(),
                entries.map(|entries| entries.to_string()),
            ])?;
        }
    }
    Ok(changed)
}

/// The first field that differs, as the names that lead to it.
fn changed_field(before: &Value, after: &Value) -> Option<String> {
    match (before, after) {
        (Value::Object(before), Value::Object(after)) => before.iter().find_map(|(name, value)| {
            let inner = match after.get(name) {
                Some(kept) => changed_field(value, kept)?,
                None => String::new(),
            };
            let dot = if inner.is_empty() { "" } else { "." };
            Some(format!("{name}{dot}{inner}"))
        }),
        (Value::Array(before), Value::Array(after)) if before.len() == after.len() => before
            .iter()
            .zip(after)
            .find_map(|(before, after)| changed_field(before, after)),
        _ => (before != after).then(String::new),
    }
}

/// Take the literals out of one extraction document, by the rule for a secret
/// file, and with them the prose that surrounds code.
fn withhold_document(document: &mut Value, said: &mut HashMap<String, String>) -> bool {
    let path = document["file_path"].as_str().unwrap_or("").to_string();
    let Some(fields) = document.as_object_mut() else {
        return false;
    };
    let mut changed = fields.remove("source_code").is_some();
    for list in ["literals", "diagnostics"] {
        if let Some(Value::Array(items)) = fields.get_mut(list) {
            changed |= !items.is_empty();
            items.clear();
        }
    }
    for symbol in items_of(fields.get_mut("symbols")) {
        if let Some(symbol) = symbol.as_object_mut() {
            changed |= symbol.remove("docstring").is_some();
            changed |= symbol.remove("signature").is_some();
        }
    }
    let details = |document: &mut Value| -> Vec<String> {
        items_of(document.get_mut("wiring"))
            .map(|note| note["details"].as_str().unwrap_or("").to_string())
            .collect()
    };
    let before = details(document);
    changed |= withhold_values_json(&path, document);
    for (old, kept) in before.into_iter().zip(details(document)) {
        if old != kept {
            said.insert(old, kept);
        }
    }
    changed
}

fn items_of(list: Option<&mut Value>) -> std::slice::IterMut<'_, Value> {
    list.and_then(Value::as_array_mut)
        .map(|items| items.iter_mut())
        .unwrap_or_default()
}

/// Replace every string value under `value` that `withhold` has another text
/// for.
fn withhold_strings(value: &mut Value, withhold: &mut impl FnMut(&str) -> Option<String>) -> bool {
    match value {
        Value::String(text) => match withhold(text) {
            Some(kept) => {
                *text = kept;
                true
            }
            None => false,
        },
        Value::Array(items) => items.iter_mut().fold(false, |changed, item| {
            withhold_strings(item, withhold) | changed
        }),
        Value::Object(fields) => fields.values_mut().fold(false, |changed, item| {
            withhold_strings(item, withhold) | changed
        }),
        _ => false,
    }
}

/// A message's first line, if there is more: parsers put the source line they
/// stopped at below it.
fn first_line(text: &str) -> Option<String> {
    let (first, _) = text.split_once('\n')?;
    Some(first.trim_end().to_string())
}

fn rewrite_routes(conn: &Connection) -> Result<usize> {
    let mut changed = crate::route_site_rows::withhold(conn, None)?;
    let chains = conn
        .prepare(
            "SELECT r.payload_id, r.ord_in_file, p.language, r.middleware_json
               FROM payload_routes r JOIN file_payloads p USING (payload_id)
              WHERE r.middleware_json IS NOT NULL",
        )?
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<rusqlite::Result<Vec<(i64, i64, String, String)>>>()?;
    let mut write = conn.prepare(
        "UPDATE payload_routes SET middleware_json = ?3
          WHERE payload_id = ?1 AND ord_in_file = ?2",
    )?;
    for (payload, ord, language, chain) in chains {
        let mut chain: Value = serde_json::from_str(&chain)?;
        if withhold_strings(&mut chain, &mut |text| withheld(&language, text)) {
            changed += write.execute(params![payload, ord, chain.to_string()])?;
        }
    }
    Ok(changed)
}

fn withheld(language: &str, text: &str) -> Option<String> {
    match withhold_string_contents(language, text) {
        Cow::Owned(kept) => Some(kept),
        Cow::Borrowed(_) => None,
    }
}

/// The receivers of the unresolved ledger. Their texts are shared with names,
/// so a changed one is stored beside the old and only these rows are pointed
/// at it.
fn rewrite_receivers(conn: &Connection) -> Result<usize> {
    conn.execute_batch(
        "DROP TABLE IF EXISTS temp.file_language;
         DROP TABLE IF EXISTS temp.kept_receiver;
         CREATE TEMP TABLE file_language (file_id INTEGER PRIMARY KEY, language TEXT NOT NULL);
         INSERT OR IGNORE INTO file_language
             SELECT file_id, language FROM file_payloads ORDER BY payload_id DESC;
         INSERT OR IGNORE INTO file_language SELECT DISTINCT source_file_id, '' FROM ledger_rows;
         CREATE TEMP TABLE kept_receiver (
             language TEXT NOT NULL, old_id INTEGER NOT NULL, new_id INTEGER NOT NULL,
             PRIMARY KEY (language, old_id)) WITHOUT ROWID;",
    )?;
    let receivers = conn
        .prepare(
            "SELECT DISTINCT f.language, u.receiver_id, t.text
               FROM ledger_rows u
               JOIN file_language f ON f.file_id = u.source_file_id
               JOIN symbol_texts t ON t.id = u.receiver_id",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<Vec<(String, i64, String)>>>()?;
    let mut point = conn.prepare("INSERT INTO kept_receiver VALUES (?1, ?2, ?3)")?;
    for (language, old, text) in receivers {
        let Some(kept) = withheld(&language, &text) else {
            continue;
        };
        point.execute(params![language, old, symbol_id(conn, &kept)?])?;
    }
    let changed = conn.execute(
        "UPDATE ledger_rows SET receiver_id = k.new_id
           FROM file_language f, kept_receiver k
          WHERE f.file_id = ledger_rows.source_file_id
            AND k.language = f.language AND k.old_id = ledger_rows.receiver_id",
        [],
    )?;
    conn.execute_batch("DROP TABLE temp.file_language; DROP TABLE temp.kept_receiver;")?;
    Ok(changed)
}

/// The ledger reasons that quote an expression of the source, and the callee of
/// those that are named after a literal. Each keeps a text of its own, so no
/// two become one row.
fn rewrite_ledger_reasons(conn: &Connection) -> Result<usize> {
    /// Reasons made of an expression or a literal, by how they begin.
    const DISPATCH: &str = "dynamic_dispatch: ";
    const MIDDLEWARE: &str = "route middleware ";
    const KEPT: &str = "<withheld ";
    let shapes = conn
        .prepare("SELECT id, head FROM ledger_text_shapes")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(i64, String)>>>()?;
    let mut write =
        conn.prepare("UPDATE ledger_text_shapes SET head = ?2, mid = '', tail = '' WHERE id = ?1")?;
    let mut rename = conn.prepare(
        "UPDATE ledger_rows SET callee_id = ?2
          WHERE callee_id <> ?2
            AND reason_id IN (SELECT id FROM ledger_texts WHERE shape_id = ?1)",
    )?;
    let mut changed = 0;
    for (id, head) in shapes {
        let says = |family: &str| head.find(family).map(|at| at + family.len());
        // A quoted text with a quoted text in it is an expression, too.
        let nested = || head.find(r#"\\\""#).and(says("reason: \""));
        let Some(at) = says(DISPATCH).or_else(|| says(MIDDLEWARE)).or_else(nested) else {
            continue;
        };
        if head[at..].starts_with(KEPT) {
            continue;
        }
        changed += write.execute(params![id, format!("{}{KEPT}{id}>\" }}", &head[..at])])?;
        if head.contains(DISPATCH) {
            rename.execute(params![id, symbol_id(conn, WITHHELD_LITERAL_VALUE)?])?;
        }
    }
    Ok(changed)
}

/// The dictionary's id for `text`, added if it is new.
fn symbol_id(conn: &Connection, text: &str) -> rusqlite::Result<i64> {
    let known = conn
        .prepare_cached("SELECT id FROM symbol_texts WHERE text = ?1")?
        .query_row([text], |row| row.get(0))
        .optional()?;
    match known {
        Some(id) => Ok(id),
        None => conn
            .prepare_cached("INSERT INTO symbol_texts (text) VALUES (?1)")?
            .insert([text]),
    }
}

/// Verdicts that repeat an annotation, in their rows and in the analysis
/// document beside them.
fn rewrite_dead_reasons(conn: &Connection, said: &HashMap<String, String>) -> Result<usize> {
    // The longest first: a shorter one can be part of it.
    let mut said: Vec<_> = said.iter().collect();
    said.sort_by_key(|(old, _)| (std::cmp::Reverse(old.len()), *old));
    let mut withhold = |reason: &str| {
        let mut kept = Cow::Borrowed(reason);
        for (old, new) in &said {
            if kept.contains(old.as_str()) {
                kept = Cow::Owned(replace_unless_kept(&kept, old, new));
            }
        }
        (kept != reason).then(|| kept.into_owned())
    };
    let mut changed = 0;
    let reasons = conn
        .prepare(
            "SELECT id, text FROM dead_labels
              WHERE id IN (SELECT exemption_reason_id FROM dead_reports)",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(i64, String)>>>()?;
    for (id, reason) in reasons {
        if let Some(kept) = withhold(&reason) {
            // Two reasons can become one, and a label is stored once: the rows
            // are pointed at the kept text, and the old label goes below.
            conn.execute(
                "INSERT OR IGNORE INTO dead_labels (text) VALUES (?1)",
                [&kept],
            )?;
            changed += conn.execute(
                "UPDATE dead_reports
                    SET exemption_reason_id = (SELECT id FROM dead_labels WHERE text = ?2)
                  WHERE exemption_reason_id = ?1",
                params![id, kept],
            )?;
        }
    }
    // Whether or not this pass changed one: a label nothing names would leave
    // with the archive unread.
    changed += conn.execute(crate::db::RETIRE_DEAD_LABELS, [])?;
    let analyses = conn
        .prepare("SELECT id, analysis_json FROM generations")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(i64, String)>>>()?;
    for (id, analysis) in analyses {
        let mut analysis: Value = serde_json::from_str(&analysis)?;
        let mut touched = false;
        for dead in items_of(analysis.get_mut("dead_symbols")) {
            touched |= withhold_strings(dead, &mut withhold);
        }
        if touched {
            changed += conn.execute(
                "UPDATE generations SET analysis_json = ?2 WHERE id = ?1",
                params![id, analysis.to_string()],
            )?;
        }
    }
    Ok(changed)
}

/// `text` with every `old` replaced by `new`, which can itself start with `old`:
/// where it stands already, it stays.
fn replace_unless_kept(text: &str, old: &str, new: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(old).filter(|_| !old.is_empty()) {
        out.push_str(&rest[..at]);
        let here = &rest[at..];
        out.push_str(new);
        rest = here.strip_prefix(new).unwrap_or(&here[old.len()..]);
    }
    out.push_str(rest);
    out
}

fn rewrite_gaps(conn: &Connection) -> Result<usize> {
    let mut changed = 0;
    let reasons = conn
        .prepare("SELECT DISTINCT reason FROM generation_coverage_gaps")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    for reason in reasons {
        if let Some(kept) = first_line(&reason) {
            changed += conn.execute(
                "UPDATE generation_coverage_gaps SET reason = ?2 WHERE reason = ?1",
                params![reason, kept],
            )?;
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFTOVER: &str = "qzleftover9k";

    /// A new store in a directory of its own.
    fn fresh(tag: &str) -> (std::path::PathBuf, Connection) {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "devmap-strip-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        drop(Store::open(dir.join("store.sqlite")).unwrap());
        let conn = Connection::open(dir.join("store.sqlite")).unwrap();
        (dir, conn)
    }

    /// The columns of `table` that can hold text.
    fn text_columns(conn: &Connection, table: &str) -> Vec<String> {
        conn.prepare(&format!(
            "SELECT name FROM pragma_table_info('{table}') WHERE type NOT IN ('INTEGER', 'REAL')"
        ))
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    }

    /// A table nobody decided about is what lets text through, in an archive
    /// and in a cleaned store alike. A new one fails here until it is listed.
    #[test]
    fn every_table_is_listed_and_every_listed_one_exists() {
        let (dir, conn) = fresh("listed");
        assert_eq!(undecided_table(&conn).unwrap(), None);
        for (table, ..) in TABLES {
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = ?1)",
                    [table],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(exists, "{table} is listed and not in the schema");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A verdict can repeat several annotations, one of them part of another.
    /// None may stay, in either place, and the pass that checks has to see one
    /// that did.
    #[test]
    fn every_annotation_a_verdict_repeats_is_replaced() {
        let (dir, conn) = fresh("verdicts");
        let mut said: HashMap<String, String> = [
            ("@a('one')", "@a('<w>')"),
            ("@a('one') @b('two')", "@a('<w>') @b('<w>')"),
            ("@c('three')", "@c('<w>')"),
            ("@d('", "@d('<w>"),
        ]
        .map(|(old, new)| (old.to_string(), new.to_string()))
        .into();
        let reason = "by @c('three'), @a('one') @b('two'), @a('one') and @d('";
        let kept = "by @c('<w>'), @a('<w>') @b('<w>'), @a('<w>') and @d('<w>";
        conn.execute(
            "INSERT INTO dead_labels (id, text) VALUES (1, ?1), (2, ?2), (3, 'nothing names it')",
            [reason, kept],
        )
        .unwrap();
        // The second row already says what the first one comes to.
        conn.execute_batch(
            "INSERT INTO paths (id, path) VALUES (1, 'a.py');
             INSERT INTO dead_lists (generation_id, list_id) VALUES (1, 1);
             INSERT INTO dead_reports
                 (list_id, ordinal, file_id, symbol_name, confidence, is_exempt,
                  exemption_reason_id)
             VALUES (1, 0, 1, 'f', 0.9, 1, 1), (1, 1, 1, 'g', 0.9, 1, 2);",
        )
        .unwrap();
        let mut places = BTreeSet::new();
        assert!(rewrite(&conn, &mut said, Some(&mut places)).unwrap() >= 1);
        assert!(places.contains("dead_labels"), "{places:?}");
        let texts = |sql: &str| -> Vec<String> {
            conn.prepare(sql)
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        let stored = texts("SELECT exemption_reason FROM generation_dead_symbols ORDER BY ordinal");
        assert_eq!(stored, [kept, kept]);
        assert_eq!(texts("SELECT text FROM dead_labels"), [kept]);
        assert_eq!(rewrite(&conn, &mut said, None).unwrap(), 0, "it is stable");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_change_is_named_by_its_field_and_not_by_its_text() {
        let before = serde_json::json!({"a": 1, "wiring": [{"k": 1}, {"details": "secret"}]});
        let after = serde_json::json!({"a": 1, "wiring": [{"k": 1}, {"details": "kept"}]});
        assert_eq!(
            changed_field(&before, &after).as_deref(),
            Some("wiring.details")
        );
        assert_eq!(changed_field(&before, &before), None);
    }

    /// A table that is neither emptied nor deleted from holds these texts, and
    /// a further column needs a reason to join them.
    #[test]
    fn a_table_that_is_left_alone_has_no_column_for_source_text() {
        let (dir, conn) = fresh("listed");
        let mut found = Vec::new();
        for (table, _, past) in TABLES {
            if *past == Names {
                for column in text_columns(&conn, table) {
                    found.push(format!("{table}.{column}"));
                }
            }
        }
        assert_eq!(
            found,
            [
                "build_history.head_sha",
                "paths.path",
                "pending_paths.path",
                "pending_state.epoch",
                "pending_state.repo_root",
                "seed_rebind.seeded_repo_root",
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_clean_up_empties_every_table_that_outlives_its_generation() {
        let (dir, conn) = fresh("outlives");
        drop(conn);
        let db = dir.join("store.sqlite");
        let store = Store::open(&db).unwrap();
        let mut planted = 0;
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch("PRAGMA foreign_keys = OFF; PRAGMA ignore_check_constraints = ON;")
                .unwrap();
            for (table, _, past) in TABLES {
                if *past != Outlives {
                    continue;
                }
                let columns = conn
                    .prepare(&format!(
                        "SELECT name, type FROM pragma_table_info('{table}')"
                    ))
                    .unwrap()
                    .query_map([], |row| {
                        let kind: String = row.get(1)?;
                        let value = match kind.as_str() {
                            "INTEGER" | "REAL" => "1".to_string(),
                            _ => format!("'{LEFTOVER}'"),
                        };
                        Ok((row.get::<_, String>(0)?, value))
                    })
                    .unwrap()
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .unwrap();
                let (names, values): (Vec<_>, Vec<_>) = columns.into_iter().unzip();
                planted += conn
                    .execute(
                        &format!(
                            "INSERT INTO {table} ({}) VALUES ({})",
                            names.join(", "),
                            values.join(", ")
                        ),
                        [],
                    )
                    .unwrap_or_else(|error| panic!("{table}: {error}"));
            }
        }
        assert!(planted > 5);
        let holds = |what: &str| {
            [db.clone(), sidecar(&db, "-wal")]
                .iter()
                .filter_map(|path| std::fs::read(path).ok())
                .any(|bytes| {
                    bytes
                        .windows(what.len())
                        .any(|here| here == what.as_bytes())
                })
        };
        assert!(holds(LEFTOVER));
        assert_eq!(store.take_out_older_text().unwrap(), None);
        assert!(!holds(LEFTOVER), "the cleaned file still holds it");
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
