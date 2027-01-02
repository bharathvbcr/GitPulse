// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Fields another build wrote survive this build's rewrite of a coordination file.
//!
//! Several Waylode versions share one lanes directory: the app, the hooks and the MCP server are
//! updated at different times. Every write replaces a whole file, so a build that parsed a row
//! into its own struct and wrote it back would remove whatever a newer one had added.
//!
//! The unknown fields are carried from the old file to the new one at the moment of the write,
//! under the bus lock, and never enter a public struct. So nothing this build does not
//! understand is ever shown to an agent as if it had been checked, and a field this build knows
//! and cleared is not brought back: only names outside [`BusRow::KNOWN`] are carried.

use super::{
    AgentBusMessage, AgentLaneClaim, AgentWorkHandoff, ClaimsState, CommandError, HandoffsState,
    MessagesState, PeerRecord, PeersState,
};
use serde::ser::SerializeMap;
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::Path;

/// Most bytes of unknown fields carried for one row, and for the file's own fields.
pub(super) const MAX_EXTRA_BYTES: usize = 2048;
/// Most unknown fields carried for one row.
pub(super) const MAX_EXTRA_FIELDS: usize = 16;

/// A row of a coordination file.
pub(super) trait BusRow: Serialize {
    /// Every name this build reads or writes on the row, older spellings included. An older
    /// spelling left out here would be carried beside the new one and the row would not parse.
    const KNOWN: &'static [&'static str];
    /// The field that says which row this is in the file.
    const KEY: &'static str;
    fn key(&self) -> String;
}

/// A whole coordination file: its own scalar fields, then its rows.
pub(super) trait BusState: Serialize {
    type Row: BusRow;
    const LIST: &'static str;
    fn header(&self) -> Vec<(&'static str, u64)>;
    fn rows(&self) -> &[Self::Row];
    /// Rows this build could not read and keeps as they are.
    fn unread_rows(&self) -> &[Value] {
        &[]
    }
    /// The one other list of the file, written after its rows unless it is empty.
    fn footer(&self) -> Option<(&'static str, Vec<Value>)> {
        None
    }
}

impl BusRow for PeerRecord {
    const KNOWN: &'static [&'static str] = &[
        "peer_id",
        "provider",
        "surface",
        "provider_session_id",
        "terminal_session_id",
        "run_id",
        "worktree_path",
        "branch",
        "role",
        "callsign",
        "job_id",
        "former_ids",
        "turn_state",
        "end_reason",
        "auto_wake",
        "pid",
        "proc_start_ns",
        "proc_identity",
        "transcript_path",
        "skills",
        "status_note",
        "updated_at_ms",
        "capabilities",
        "model",
        "availability",
        "current_task_id",
        "current_task_summary",
        "workspace_paths",
        "artifact_dir",
    ];
    const KEY: &'static str = "peer_id";
    fn key(&self) -> String {
        self.peer_id.clone()
    }
}

impl BusRow for AgentBusMessage {
    const KNOWN: &'static [&'static str] = &[
        "seq",
        "from_agent",
        "from_role",
        "from_callsign",
        "to_agent",
        "kind",
        "body",
        "branch",
        "job_id",
        "created_at_ms",
        "thread_key",
        "msg_id",
        "read_by",
        "hop",
        "max_hops",
        "change_brief",
        "remote",
        "closes",
        "send_id",
        "caused_by",
    ];
    const KEY: &'static str = "seq";
    fn key(&self) -> String {
        self.seq.to_string()
    }
}

impl BusRow for AgentLaneClaim {
    const KNOWN: &'static [&'static str] = &[
        "agent_id",
        "branch",
        "worktree_path",
        "sparse_cone",
        "claimed_files",
        "claimed_symbols",
        "file_symbols",
        "updated_at_ms",
        "expires_at_ms",
        "owner_pid",
        "owner_proc_start_ns",
        "owner_proc_identity",
        "session_id",
        "handed_over_files",
        "handed_over_symbols",
    ];
    const KEY: &'static str = "agent_id";
    fn key(&self) -> String {
        self.agent_id.clone()
    }
}

impl BusRow for AgentWorkHandoff {
    const KNOWN: &'static [&'static str] = &[
        "handoff_id",
        "title",
        "summary",
        "from_peer",
        "to_peer",
        "status",
        "worktree_path",
        "branch",
        "base_commit",
        "head_commit",
        "files",
        "symbols",
        "acceptance",
        "acceptance_criteria",
        "verification_commands",
        "steps",
        "notes",
        "work_ref",
        "work_oid",
        "task_id",
        "job_id",
        "result_summary",
        "closed_by",
        "verified",
        "commits_ahead",
        "transfer_claims",
        "dirty_files_warning",
        "created_at_ms",
        "updated_at_ms",
        "expires_at_ms",
        "authority",
        "accepted_by",
        "accepted_session",
        "later_sessions",
        "accepted_pid",
        "accepted_proc_start_ns",
        "closed_by_peer",
        "closed_by_proven",
        "claims_moved",
        "moved_files",
        "moved_symbols",
        "lapsed",
        "thread_key",
        "seq",
    ];
    const KEY: &'static str = "handoff_id";
    fn key(&self) -> String {
        self.handoff_id.clone()
    }
}

impl BusState for PeersState {
    type Row = PeerRecord;
    const LIST: &'static str = "peers";
    fn header(&self) -> Vec<(&'static str, u64)> {
        vec![("version", u64::from(self.version))]
    }
    fn rows(&self) -> &[PeerRecord] {
        &self.peers
    }
}

impl BusState for ClaimsState {
    type Row = AgentLaneClaim;
    const LIST: &'static str = "lanes";
    fn header(&self) -> Vec<(&'static str, u64)> {
        vec![("version", u64::from(self.version))]
    }
    fn rows(&self) -> &[AgentLaneClaim] {
        &self.lanes
    }
}

impl BusState for MessagesState {
    type Row = AgentBusMessage;
    const LIST: &'static str = "messages";
    // In the order the struct writes them: the seq recovery of a damaged file reads the scalars
    // before the first list.
    fn header(&self) -> Vec<(&'static str, u64)> {
        vec![
            ("version", u64::from(self.version)),
            ("next_seq", self.next_seq),
            ("dropped_before_seq", self.dropped_before_seq),
        ]
    }
    fn rows(&self) -> &[AgentBusMessage] {
        &self.messages
    }
}

impl BusState for HandoffsState {
    type Row = AgentWorkHandoff;
    const LIST: &'static str = "handoffs";
    fn header(&self) -> Vec<(&'static str, u64)> {
        vec![("version", u64::from(self.version))]
    }
    fn footer(&self) -> Option<(&'static str, Vec<Value>)> {
        let row = |d| serde_json::to_value(d).ok();
        Some(("dropped", self.dropped.iter().filter_map(row).collect()))
    }
    fn rows(&self) -> &[AgentWorkHandoff] {
        &self.handoffs
    }
    fn unread_rows(&self) -> &[Value] {
        &self.unread
    }
}

/// The unknown fields of the file being replaced.
#[derive(Default)]
struct Extras {
    file: Map<String, Value>,
    rows: HashMap<String, Map<String, Value>>,
}

/// The fields of `object` outside `known`, within the bounds. A field that does not fit is left
/// out alone, so one large value cannot take the small ones with it.
fn unknown_fields(object: &Map<String, Value>, known: &[&str]) -> Map<String, Value> {
    let mut out = Map::new();
    let mut left = MAX_EXTRA_BYTES;
    for (name, value) in object {
        if known.contains(&name.as_str()) || out.len() >= MAX_EXTRA_FIELDS {
            continue;
        }
        let size = name.len() + value.to_string().len();
        if size > left {
            continue;
        }
        left -= size;
        out.insert(name.clone(), value.clone());
    }
    out
}

impl Extras {
    /// What the file at `path` holds that this build does not know. A file that is missing, over
    /// `cap` or not readable as this kind of state has nothing to carry.
    fn of<S: BusState>(path: &Path, cap: u64, state: &S) -> Self {
        let mut bytes = Vec::new();
        let read = fs::File::open(path).and_then(|f| f.take(cap + 1).read_to_end(&mut bytes));
        if read.is_err() || bytes.len() as u64 > cap {
            return Self::default();
        }
        let Ok(Value::Object(old)) = serde_json::from_slice::<Value>(&bytes) else {
            return Self::default();
        };
        let mut known: Vec<&str> = state.header().into_iter().map(|(name, _)| name).collect();
        known.push(S::LIST);
        known.extend(state.footer().map(|(name, _)| name));
        let rows = old
            .get(S::LIST)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_object)
            .filter_map(|row| {
                let key = match row.get(S::Row::KEY)? {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    _ => return None,
                };
                let extra = unknown_fields(row, S::Row::KNOWN);
                (!extra.is_empty()).then_some((key, extra))
            })
            .collect();
        Self {
            file: unknown_fields(&old, &known),
            rows,
        }
    }

    fn is_empty(&self) -> bool {
        self.file.is_empty() && self.rows.is_empty()
    }
}

#[derive(Serialize)]
struct RowOut<'a, R: Serialize> {
    #[serde(flatten)]
    row: &'a R,
    #[serde(flatten)]
    extra: Option<&'a Map<String, Value>>,
}

struct RowsOut<'a, S> {
    state: &'a S,
    extras: &'a Extras,
}

impl<S: BusState> Serialize for RowsOut<'_, S> {
    fn serialize<Z: serde::Serializer>(&self, out: Z) -> Result<Z::Ok, Z::Error> {
        use serde::ser::SerializeSeq;
        let (rows, unread) = (self.state.rows(), self.state.unread_rows());
        let mut seq = out.serialize_seq(Some(rows.len() + unread.len()))?;
        for row in rows {
            match self.extras.rows.get(&row.key()) {
                Some(extra) => seq.serialize_element(&RowOut {
                    row,
                    extra: Some(extra),
                })?,
                None => seq.serialize_element(row)?,
            }
        }
        for row in unread {
            seq.serialize_element(row)?;
        }
        seq.end()
    }
}

struct FileOut<'a, S>(RowsOut<'a, S>);

impl<S: BusState> Serialize for FileOut<'_, S> {
    fn serialize<Z: serde::Serializer>(&self, out: Z) -> Result<Z::Ok, Z::Error> {
        let mut map = out.serialize_map(None)?;
        for (name, value) in self.0.state.header() {
            map.serialize_entry(name, &value)?;
        }
        map.serialize_entry(S::LIST, &self.0)?;
        if let Some((name, rows)) = self.0.state.footer().filter(|(_, rows)| !rows.is_empty()) {
            map.serialize_entry(name, &rows)?;
        }
        for (name, value) in &self.0.extras.file {
            map.serialize_entry(name, value)?;
        }
        map.end()
    }
}

/// The refusal of a write that would make the file at `path` hold `bytes`, over its `cap`.
fn full(path: &Path, bytes: u64, cap: u64) -> CommandError {
    CommandError::from(format!(
        "bus_file_full: {} would hold {bytes} bytes and may hold {cap}; nothing was written to it, so release or finish what it no longer needs",
        path.display()
    ))
}

/// Bytes [`encode`] needs for `state` at the least: without the fields it carries over, which it
/// leaves out where they do not fit.
fn needed<S: BusState>(state: &S) -> Result<u64, CommandError> {
    let extras = &Extras::default();
    serde_json::to_vec_pretty(&FileOut(RowsOut { state, extras }))
        .map(|bytes| bytes.len() as u64)
        .map_err(|e| CommandError::from(format!("cannot serialize {}: {e}", S::LIST)))
}

/// Drops the oldest handoffs that have ended until `state` fits `cap`, and refuses it when those
/// are not enough: an open one is never dropped, and neither is `keep`, the one being written. Call
/// it before anything of the change is written, because [`encode`] would refuse it only after.
pub(super) fn make_handoffs_fit(
    path: &Path,
    cap: u64,
    state: &mut HandoffsState,
    keep: &str,
) -> Result<(), CommandError> {
    loop {
        let bytes = needed(state)?;
        let mut over = bytes.saturating_sub(cap);
        if over == 0 {
            return Ok(());
        }
        while over > 0 {
            let oldest = state
                .handoffs
                .iter()
                .enumerate()
                .filter(|(_, h)| h.status.is_terminal() && h.handoff_id != keep)
                .min_by_key(|(_, h)| h.updated_at_ms)
                .map(|(i, _)| i);
            let Some(i) = oldest else {
                return Err(full(path, bytes, cap));
            };
            let row = serde_json::to_vec_pretty(&state.drop_record(i)).unwrap_or_default();
            // In the file each line of a row is indented by four and rows are parted by a comma and
            // a line break. The loop above counts again, so this only has to be close.
            let lines = row.iter().filter(|b| **b == b'\n').count() + 1;
            over = over.saturating_sub((row.len() + 4 * lines + 2) as u64);
        }
    }
}

/// The bytes that replace the file at `path` with `state`, carrying the unknown fields of the
/// file they replace. Call it under the bus lock, just before the write. `renamed` maps the key
/// a row had in the old file to the one it has now. Unknown fields never keep a write from
/// fitting: when they would take the file over `cap`, they are left out and that is logged. A
/// `state` that is over `cap` by itself is refused: every reader refuses such a file, so writing it
/// would end all use of it, and the file that is there still works.
pub(super) fn encode<S: BusState>(
    path: &Path,
    cap: u64,
    state: &S,
    renamed: Option<(&str, &str)>,
) -> Result<Vec<u8>, CommandError> {
    let failed =
        |e: serde_json::Error| CommandError::from(format!("cannot serialize {}: {e}", S::LIST));
    let mut extras = Extras::of(path, cap, state);
    if let Some((old, new)) = renamed {
        if let Some(extra) = extras.rows.remove(old) {
            extras.rows.entry(new.to_string()).or_insert(extra);
        }
    }
    let out = |extras: &Extras| {
        serde_json::to_vec_pretty(&FileOut(RowsOut { state, extras })).map_err(failed)
    };
    let fits = |bytes: Vec<u8>| {
        if bytes.len() as u64 <= cap {
            return Ok(bytes);
        }
        Err(full(path, bytes.len() as u64, cap))
    };
    if extras.is_empty() && state.unread_rows().is_empty() {
        return fits(serde_json::to_vec_pretty(state).map_err(failed)?);
    }
    let bytes = out(&extras)?;
    if bytes.len() as u64 <= cap || extras.is_empty() {
        return fits(bytes);
    }
    log::warn!(
        target: "agent_bus",
        "left out the fields of {} this build does not know: with them the file would pass its {cap} byte cap",
        path.display()
    );
    fits(out(&Extras::default())?)
}

#[cfg(test)]
mod tests {
    use super::super::{
        DroppedHandoff, HandoffStatus, PeerCapabilities, AGENT_BUS_SCHEMA_VERSION,
        MAX_DROPPED_HANDOFFS,
    };
    use super::*;
    use serde_json::json;

    fn names<T: Serialize>(value: &T) -> Vec<String> {
        serde_json::to_value(value)
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect()
    }

    /// Every field filled, so a field added to a struct and not to its list fails here instead of
    /// being carried as unknown and coming back after it was cleared.
    #[test]
    fn the_known_names_are_the_fields_this_build_writes() {
        let s = || Some("x".to_string());
        let v = || vec!["x".to_string()];
        let peer = PeerRecord {
            peer_id: "p".into(),
            provider: "claude".into(),
            surface: "terminal".into(),
            provider_session_id: s(),
            terminal_session_id: s(),
            run_id: s(),
            worktree_path: "/r".into(),
            branch: s(),
            role: s(),
            callsign: s(),
            job_id: s(),
            former_ids: v(),
            turn_state: "idle".into(),
            end_reason: s(),
            auto_wake: true,
            pid: Some(1),
            proc_start_ns: Some(1),
            proc_identity: s(),
            transcript_path: s(),
            skills: v(),
            status_note: s(),
            updated_at_ms: 1,
            capabilities: Some(PeerCapabilities::default()),
            model: s(),
            availability: s(),
            current_task_id: s(),
            current_task_summary: s(),
            workspace_paths: v(),
            artifact_dir: s(),
        };
        let message = AgentBusMessage {
            seq: 1,
            from_agent: "a".into(),
            from_role: s(),
            from_callsign: s(),
            to_agent: s(),
            kind: "note".into(),
            body: "b".into(),
            branch: s(),
            job_id: s(),
            created_at_ms: 1,
            thread_key: s(),
            msg_id: s(),
            read_by: v(),
            hop: Some(1),
            max_hops: Some(1),
            change_brief: Some(Default::default()),
            remote: Some(crate::engine::agent_bus::remote::RemoteOrigin {
                host_id: "0123456789abcdef".into(),
                host_label: s(),
                peer_id: "claude:a".into(),
                msg_id: "m-1".into(),
                kind: "note".into(),
                sent_at_ms: 1,
                in_reply_to: s(),
            }),
            closes: Some(vec![1]),
            send_id: s(),
            caused_by: s(),
        };
        let lane = AgentLaneClaim {
            agent_id: "a".into(),
            branch: "b".into(),
            worktree_path: s(),
            sparse_cone: v(),
            claimed_files: v(),
            claimed_symbols: v(),
            file_symbols: [("f".to_string(), v())].into(),
            updated_at_ms: 1,
            expires_at_ms: Some(1),
            owner_pid: Some(1),
            owner_proc_start_ns: Some(1),
            owner_proc_identity: s(),
            session_id: s(),
            handed_over_files: v(),
            handed_over_symbols: v(),
        };
        let handoff = AgentWorkHandoff {
            handoff_id: "h".into(),
            title: "t".into(),
            summary: "s".into(),
            from_peer: "a".into(),
            to_peer: "b".into(),
            status: HandoffStatus::Offered,
            worktree_path: s(),
            branch: s(),
            base_commit: s(),
            head_commit: s(),
            files: v(),
            symbols: v(),
            acceptance: v(),
            verification_commands: v(),
            steps: v(),
            notes: s(),
            work_ref: s(),
            work_oid: s(),
            task_id: s(),
            job_id: s(),
            result_summary: s(),
            closed_by: s(),
            verified: Some(true),
            commits_ahead: Some(1),
            transfer_claims: true,
            dirty_files_warning: v(),
            created_at_ms: 1,
            updated_at_ms: 1,
            expires_at_ms: Some(1),
            authority: Some(Default::default()),
            accepted_by: s(),
            accepted_session: s(),
            later_sessions: v(),
            accepted_pid: Some(1),
            accepted_proc_start_ns: Some(1),
            closed_by_peer: s(),
            closed_by_proven: Some(true),
            claims_moved: true,
            moved_files: v(),
            moved_symbols: v(),
            lapsed: true,
            thread_key: "k".into(),
            seq: 1,
        };
        let check = |written: Vec<String>, known: &[&str], older: &[&str]| {
            let mut want: Vec<&str> = known
                .iter()
                .copied()
                .filter(|k| !older.contains(k))
                .collect();
            want.sort_unstable();
            let mut got = written;
            got.sort_unstable();
            assert_eq!(got, want);
        };
        check(names(&peer), PeerRecord::KNOWN, &[]);
        check(names(&message), AgentBusMessage::KNOWN, &[]);
        check(names(&lane), AgentLaneClaim::KNOWN, &[]);
        check(
            names(&handoff),
            AgentWorkHandoff::KNOWN,
            &["acceptance_criteria"],
        );
    }

    fn message(seq: u64) -> Value {
        json!({ "seq": seq, "from_agent": "a", "to_agent": null, "kind": "note", "body": "b",
                "branch": null, "created_at_ms": 1 })
    }

    fn file(dir: &tempfile::TempDir, value: &Value) -> std::path::PathBuf {
        let path = dir.path().join("messages.json");
        fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap();
        path
    }

    #[test]
    fn unknown_fields_survive_and_known_ones_are_what_the_state_says() {
        let dir = tempfile::tempdir().unwrap();
        let mut row = message(1);
        row["origin_host"] = json!({ "id": "h1" });
        row["thread_key"] = "old-thread".into();
        let path = file(
            &dir,
            &json!({ "version": 1, "next_seq": 1, "dropped_before_seq": 0, "epoch": "e1",
                     "messages": [row, message(2)] }),
        );
        let mut state: MessagesState = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        // Cleared by this build: it must not come back from the old file.
        state.messages[0].thread_key = None;
        let bytes = encode(&path, 1 << 20, &state, None).unwrap();
        let out: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(out["epoch"], "e1");
        assert_eq!(out["messages"][0]["origin_host"]["id"], "h1");
        assert!(out["messages"][0].get("thread_key").is_none());
        assert!(out["messages"][1].get("origin_host").is_none());
        // The scalars still come before the rows, where the seq recovery looks for them.
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.find("next_seq").unwrap() < text.find("\"messages\"").unwrap());
        assert!(serde_json::from_str::<MessagesState>(&text).is_ok());
    }

    #[test]
    fn what_is_carried_is_bounded_per_row_and_never_keeps_a_write_from_fitting() {
        let dir = tempfile::tempdir().unwrap();
        let mut row = message(1);
        row["huge"] = "x".repeat(MAX_EXTRA_BYTES + 1).into();
        row["small"] = 1.into();
        for n in 0..40 {
            row[format!("n{n:02}")] = n.into();
        }
        let path = file(
            &dir,
            &json!({ "version": 1, "next_seq": 1, "dropped_before_seq": 0, "messages": [row] }),
        );
        let state: MessagesState = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let out: Value =
            serde_json::from_slice(&encode(&path, 1 << 20, &state, None).unwrap()).unwrap();
        let row = out["messages"][0].as_object().unwrap();
        assert!(!row.contains_key("huge"));
        let carried = row
            .keys()
            .filter(|k| !AgentBusMessage::KNOWN.contains(&k.as_str()))
            .count();
        assert_eq!(carried, MAX_EXTRA_FIELDS);

        // A cap the old file is under and the new one, with the extras, is not.
        let plain = serde_json::to_vec_pretty(&state).unwrap();
        let cap = fs::metadata(&path).unwrap().len();
        let mut grown: MessagesState = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        grown.messages[0].body = "y".repeat(cap as usize - plain.len());
        let bytes = encode(&path, cap, &grown, None).unwrap();
        assert!(bytes.len() as u64 <= cap);
        assert!(!String::from_utf8(bytes).unwrap().contains("n00"));
    }

    /// What is remembered of dropped handoffs is this build's own list: written once, never carried
    /// over from the old file, bounded, and no reason to refuse a file when one is unreadable.
    #[test]
    fn dropped_handoffs_are_written_once_and_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let path = file(
            &dir,
            &json!({ "handoffs": [], "later": 1, "dropped": [
                { "handoff_id": "h-1", "status": "declined" },
                { "handoff_id": "h-2", "status": "a status of a later build" },
                { "handoff_id": "h-3", "status": "cancelled", "by_clock": true },
            ] }),
        );
        let mut state: HandoffsState = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(state.has_id("h-1") && state.has_id("h-3"));
        let read = |d: &DroppedHandoff| (d.thread(), d.status, d.by_clock);
        assert_eq!(
            state.dropped.iter().map(read).collect::<Vec<_>>(),
            [
                ("handoff-h-1".to_string(), HandoffStatus::Declined, false),
                ("handoff-h-3".to_string(), HandoffStatus::Cancelled, true),
            ]
        );
        let written = |state: &HandoffsState| -> Value {
            serde_json::from_slice(&encode(&path, 1 << 20, state, None).unwrap()).unwrap()
        };
        let out = written(&state);
        assert_eq!(out["later"], 1);
        assert_eq!(out["dropped"].as_array().unwrap().len(), 2, "{out}");
        state.dropped.clear();
        assert!(written(&state).get("dropped").is_none());

        for n in 0..=MAX_DROPPED_HANDOFFS {
            state.handoffs.push(
                serde_json::from_value(json!({
                    "handoff_id": format!("d-{n}"), "title": "t", "summary": "s",
                    "from_peer": "a", "to_peer": "b", "status": "failed", "created_at_ms": 1,
                    "updated_at_ms": 1, "thread_key": format!("handoff-d-{n}"), "seq": 1,
                }))
                .unwrap(),
            );
            state.drop_record(0);
        }
        assert_eq!(state.dropped.len(), MAX_DROPPED_HANDOFFS);
        assert!(!state.has_id("d-0") && state.has_id("d-1"));
        // One whose offer row is still on the bus would read as open again without it.
        state.offers_on_bus = ["handoff-d-1".to_string(), "handoff-d-2".to_string()].into();
        for n in 1..=2 {
            state.handoffs.push(
                serde_json::from_value(json!({
                    "handoff_id": format!("e-{n}"), "title": "t", "summary": "s",
                    "from_peer": "a", "to_peer": "b", "status": "failed", "created_at_ms": 1,
                    "updated_at_ms": 1, "thread_key": format!("handoff-e-{n}"), "seq": 1,
                }))
                .unwrap(),
            );
            state.drop_record(0);
        }
        assert_eq!(state.dropped.len(), MAX_DROPPED_HANDOFFS);
        assert!(state.has_id("d-1") && state.has_id("d-2"));
        assert!(!state.has_id("d-3") && !state.has_id("d-4") && state.has_id("d-5"));
    }

    #[test]
    fn a_renamed_row_keeps_its_unknown_fields() {
        let dir = tempfile::tempdir().unwrap();
        let peer = |id: &str| {
            json!({ "peer_id": id, "provider": "claude", "surface": "terminal",
                    "worktree_path": "/r", "turn_state": "idle", "updated_at_ms": 1 })
        };
        let mut old = peer("before");
        old["host_id"] = "h1".into();
        let path = file(&dir, &json!({ "peers": [old] }));
        let state = PeersState {
            version: AGENT_BUS_SCHEMA_VERSION,
            peers: vec![serde_json::from_value(peer("after")).unwrap()],
        };
        let out: Value = serde_json::from_slice(
            &encode(&path, 1 << 20, &state, Some(("before", "after"))).unwrap(),
        )
        .unwrap();
        assert_eq!(out["peers"][0]["host_id"], "h1");
    }
}
