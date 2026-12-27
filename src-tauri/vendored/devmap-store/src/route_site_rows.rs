//! Stored client call sites, held to the rule a fresh scan follows.

use devmap_extract::route_sites::{withhold_site_values, ScannedRouteSiteRow};
use rusqlite::{params, params_from_iter, Connection, Result, Row};

/// The columns [`site_of`] reads, in its order.
pub(crate) const COLUMNS: &str = "line, url, verb, response_var, keys_json, unreadable_count";

/// The site in `row`, whose [`COLUMNS`] start at `first`.
pub(crate) fn site_of(row: &Row<'_>, first: usize) -> Result<ScannedRouteSiteRow> {
    let count = |value: i64| usize::try_from(value.max(0)).unwrap_or(0);
    let keys: String = row.get(first + 4)?;
    Ok(ScannedRouteSiteRow {
        line: count(row.get(first)?),
        url: row.get(first + 1)?,
        verb: row.get(first + 2)?,
        response_var: row.get(first + 3)?,
        // What cannot be read as keys is still a text of the file.
        accessed_keys: serde_json::from_str(&keys).unwrap_or_else(|_| vec![keys]),
        unreadable_count: count(row.get(first + 5)?),
    })
}

/// Reads all sites, or those of the file bound to `?1`. The two are different
/// statements, because one that asks whether `?1` is null reads the whole table
/// for each file.
fn select(of_one_file: bool) -> String {
    let of = if of_one_file {
        " WHERE payload_id IN (SELECT payload_id FROM file_payloads WHERE file_id = ?1)"
    } else {
        ""
    };
    format!("SELECT payload_id, ord_in_file, {COLUMNS} FROM payload_route_sites{of}")
}

/// Take every site of `file`, or of all files, for one of a secret file, and
/// rewrite the rows that hold more than such a site keeps.
pub(crate) fn withhold(conn: &Connection, file: Option<i64>) -> Result<usize> {
    let sites = conn
        .prepare_cached(&select(file.is_some()))?
        .query_map(params_from_iter(file), |row| {
            Ok((row.get(0)?, row.get(1)?, site_of(row, 2)?))
        })?
        .collect::<Result<Vec<(i64, i64, ScannedRouteSiteRow)>>>()?;
    let mut write = conn.prepare_cached(
        "UPDATE payload_route_sites
            SET url = ?3, verb = ?4, response_var = ?5, keys_json = ?6
          WHERE payload_id = ?1 AND ord_in_file = ?2",
    )?;
    let mut changed = 0;
    for (payload, ord, mut site) in sites {
        if withhold_site_values(&mut site) {
            let keys = serde_json::Value::from(site.accessed_keys).to_string();
            changed += write.execute(params![
                payload,
                ord,
                site.url,
                site.verb,
                site.response_var,
                keys
            ])?;
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sites_of_one_file_are_looked_up() {
        let dir = crate::testdir::create("route-site-rows");
        let path = dir.join("devmap.sqlite");
        drop(crate::Store::open(&path).unwrap());
        let conn = Connection::open(&path).unwrap();
        let plan = |one: bool, bound: Option<i64>| -> Vec<String> {
            conn.prepare(&format!("EXPLAIN QUERY PLAN {}", select(one)))
                .unwrap()
                .query_map(params_from_iter(bound), |row| row.get(3))
                .unwrap()
                .collect::<Result<_>>()
                .unwrap()
        };
        let one = plan(true, Some(1));
        assert!(one.iter().all(|step| !step.starts_with("SCAN")), "{one:?}");
        let all = plan(false, None);
        assert!(all.iter().any(|step| step.starts_with("SCAN")), "{all:?}");
    }
}
