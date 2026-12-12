//! Line-delimited JSON wire protocol for `waylode-browserd`.

use std::io::{BufRead, Write};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::browser::patch::BrowserPatchOps;
use crate::browser::BrowserElementPick;

/// Maximum single JSON line size over the local Unix socket (256 KiB).
pub const MAX_FRAME_BYTES: usize = 256 * 1024;

/// Greeting written by `waylode-browserd` immediately after accepting a same-UID connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u32,
    pub pid: u32,
}

/// Summary of an active headless browser session owned by the caller in a worktree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub session_id: String,
    pub repo_path: String,
    pub url: String,
    pub title: String,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub created_at_ms: u64,
}

/// Parameters for inspecting a DOM element in a daemon session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct InspectParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    #[serde(default)]
    pub stack_index: u32,
    #[serde(default)]
    pub ancestor_depth: u32,
}

/// Result of a viewport screenshot captured to an owner-only `0600` scratch PNG.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotResult {
    pub session_id: String,
    pub repo_path: String,
    pub url: String,
    pub path: String,
    pub bytes: usize,
    pub viewport_width: u32,
    pub viewport_height: u32,
}

/// Result of applying declarative DOM/CSS patches to an element.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchResult {
    pub session_id: String,
    pub repo_path: String,
    pub selector: String,
    pub applied_count: usize,
    pub styles_updated: usize,
    pub classes_updated: bool,
    pub text_updated: bool,
    pub attributes_updated: usize,
}

/// Result of inspecting an element in a session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InspectResult {
    pub session_id: String,
    pub repo_path: String,
    pub pick: BrowserElementPick,
}

/// Request sent by a client (`waylode-mcp` or desktop app) to `waylode-browserd`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DaemonRequest {
    Ping,
    Open {
        repo_path: String,
        owner_key: String,
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        viewport_width: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        viewport_height: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner_pid: Option<u32>,
    },
    List {
        repo_path: String,
        owner_key: String,
    },
    Inspect {
        repo_path: String,
        owner_key: String,
        session_id: String,
        params: InspectParams,
    },
    Snapshot {
        repo_path: String,
        owner_key: String,
        session_id: String,
    },
    Patch {
        repo_path: String,
        owner_key: String,
        session_id: String,
        selector: String,
        ops: BrowserPatchOps,
    },
    Close {
        repo_path: String,
        owner_key: String,
        session_id: String,
    },
    Shutdown,
}

/// Response returned by `waylode-browserd` for a single [`DaemonRequest`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DaemonResponse {
    Ok { payload: Value },
    Err { message: String },
}

/// Writes one bounded JSON line frame to `writer`.
pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, value: &T) -> Result<(), String> {
    let mut encoded = serde_json::to_vec(value).map_err(|e| format!("encode frame: {e}"))?;
    if encoded.len() + 1 > MAX_FRAME_BYTES {
        return Err(format!(
            "frame exceeds {MAX_FRAME_BYTES} bytes ({} bytes)",
            encoded.len()
        ));
    }
    encoded.push(b'\n');
    writer
        .write_all(&encoded)
        .map_err(|e| format!("write frame: {e}"))?;
    writer.flush().map_err(|e| format!("flush frame: {e}"))
}

/// Reads one bounded JSON line frame from `reader`.
pub fn read_frame<R: BufRead, T: for<'de> Deserialize<'de>>(reader: &mut R) -> Result<T, String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let available = reader.fill_buf().map_err(|e| format!("read frame: {e}"))?;
        if available.is_empty() {
            if buf.is_empty() {
                return Err("unexpected EOF reading frame".to_string());
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if buf.len() + pos > MAX_FRAME_BYTES {
                return Err(format!("frame exceeds {MAX_FRAME_BYTES} bytes"));
            }
            buf.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            break;
        }
        let take = available.len().min(chunk.len());
        if buf.len() + take > MAX_FRAME_BYTES {
            return Err(format!("frame exceeds {MAX_FRAME_BYTES} bytes"));
        }
        chunk[..take].copy_from_slice(&available[..take]);
        buf.extend_from_slice(&chunk[..take]);
        reader.consume(take);
    }
    serde_json::from_slice(&buf).map_err(|e| format!("decode frame: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn roundtrips_hello_and_requests() {
        let mut wire = Vec::new();
        let hello = Hello {
            protocol: 1,
            pid: 4242,
        };
        write_frame(&mut wire, &hello).expect("write hello");
        let req = DaemonRequest::Open {
            repo_path: "/tmp/repo".into(),
            owner_key: "mcp-123".into(),
            url: "http://127.0.0.1:5173/".into(),
            viewport_width: Some(1280),
            viewport_height: Some(800),
            owner_pid: Some(4242),
        };
        write_frame(&mut wire, &req).expect("write req");

        let mut cursor = Cursor::new(wire);
        let got_hello: Hello = read_frame(&mut cursor).expect("read hello");
        let got_req: DaemonRequest = read_frame(&mut cursor).expect("read req");
        assert_eq!(got_hello, hello);
        assert_eq!(got_req, req);
    }
}
