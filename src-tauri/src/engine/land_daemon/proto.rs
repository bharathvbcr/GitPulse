//! Wire protocol between land daemon clients (desktop / MCP) and the local
//! coordinator daemon.
//!
//! Frames are 4-byte big-endian length prefixes followed by UTF-8 JSON,
//! strictly bounded by [`MAX_FRAME_BYTES`]. Every connection begins with a
//! [`ClientFrame::Hello`] / [`ServerFrame::Hello`] protocol version handshake.

use std::io::{self, Read, Write};
use std::path::PathBuf;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::engine::land_queue::{LandError, LandOutcome, LandRequest};

/// Current wire protocol version. Mismatched clients are rejected during
/// handshake before any queue submission is accepted.
pub const PROTOCOL: u32 = 1;

/// Maximum serialized frame size (4 MiB).
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// Serializable representation of [`LandRequest`] sent over the local socket
/// and persisted in the SQLite WAL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireLandRequest {
    pub repo: PathBuf,
    pub branch: String,
    pub target_branch: String,
    pub source_oid: String,
    pub squash: bool,
    pub commit_message: Option<String>,
    pub allow_solo_hook_fallback: bool,
    pub hot_files: Vec<String>,
    pub branch_wide_ticket: bool,
    pub verify_in_scratch: bool,
}

impl From<&LandRequest> for WireLandRequest {
    fn from(req: &LandRequest) -> Self {
        Self {
            repo: req.repo.clone(),
            branch: req.branch.clone(),
            target_branch: req.target_branch.clone(),
            source_oid: req.source_oid.clone(),
            squash: req.squash,
            commit_message: req.commit_message.clone(),
            allow_solo_hook_fallback: req.allow_solo_hook_fallback,
            hot_files: req.hot_files.clone(),
            branch_wide_ticket: req.branch_wide_ticket,
            verify_in_scratch: req.verify_in_scratch,
        }
    }
}

impl WireLandRequest {
    pub fn into_land_request(
        self,
        cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    ) -> LandRequest {
        LandRequest {
            repo: self.repo,
            branch: self.branch,
            target_branch: self.target_branch,
            source_oid: self.source_oid,
            squash: self.squash,
            commit_message: self.commit_message,
            allow_solo_hook_fallback: self.allow_solo_hook_fallback,
            hot_files: self.hot_files,
            branch_wide_ticket: self.branch_wide_ticket,
            verify_in_scratch: self.verify_in_scratch,
            cancel,
        }
    }
}

/// Persisted/queried state of a single WAL job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobStatus {
    pub job_id: String,
    pub batch_id: String,
    pub batch_index: usize,
    pub branch: String,
    pub target_branch: String,
    pub state: String,
    pub outcome: Option<Result<LandOutcome, LandError>>,
}

/// Client -> coordinator frames.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ClientFrame {
    /// Mandatory first frame on every connection.
    Hello { protocol: u32, build: String },
    /// Submit a batch of land requests for durable execution.
    SubmitBatch {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        batch_id: Option<String>,
        requests: Vec<WireLandRequest>,
    },
    /// Forward cooperative cancellation for in-flight jobs.
    Cancel { job_ids: Vec<String> },
    /// Query persisted outcomes/status for a batch (e.g. after reconnecting).
    QueryBatch { batch_id: String },
    /// Query persisted outcomes/status for specific job ids.
    QueryOutcomes { job_ids: Vec<String> },
    /// Lightweight liveness & activity probe.
    Status,
    /// Ask an idle coordinator to shut down cleanly.
    Retire,
}

/// Coordinator -> client frames.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ServerFrame {
    Hello {
        ok: bool,
        protocol: u32,
        build: String,
        pid: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Sent immediately after WAL persistence and before outcomes stream back.
    Accepted {
        batch_id: String,
        job_ids: Vec<String>,
    },
    /// Streamed as each lane in a batch reaches a terminal outcome.
    Outcome {
        job_id: String,
        index: usize,
        result: Result<LandOutcome, LandError>,
    },
    /// Sent once every lane in `batch_id` has been streamed.
    BatchDone {
        batch_id: String,
    },
    JobStatuses {
        jobs: Vec<JobStatus>,
    },
    Status {
        protocol: u32,
        pid: u32,
        active_jobs: usize,
        active_connections: usize,
    },
    Retired {
        ok: bool,
        active_jobs: usize,
    },
    Error {
        message: String,
    },
}

pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, frame: &T) -> io::Result<()> {
    let bytes = serde_json::to_vec(frame)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("encode frame: {e}")))?;
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "frame size {} exceeds maximum {}",
                bytes.len(),
                MAX_FRAME_BYTES
            ),
        ));
    }
    let len = u32::try_from(bytes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "frame length overflows u32"))?;
    writer.write_all(&len.to_be_bytes())?;
    writer.write_all(&bytes)?;
    writer.flush()
}

pub fn read_frame<R: Read, T: DeserializeOwned>(reader: &mut R) -> io::Result<Option<T>> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid frame length {len} (max {MAX_FRAME_BYTES})"),
        ));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf)?;
    let frame = serde_json::from_slice(&buf)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("decode frame: {e}")))?;
    Ok(Some(frame))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_roundtrip_and_size_guard() {
        let mut buf = Vec::new();
        let req = ClientFrame::Hello {
            protocol: PROTOCOL,
            build: "test".into(),
        };
        write_frame(&mut buf, &req).expect("write");
        let mut cursor = io::Cursor::new(buf);
        let decoded: ClientFrame = read_frame(&mut cursor).expect("read").expect("some");
        assert_eq!(decoded, req);
        let eof: Option<ClientFrame> = read_frame(&mut cursor).expect("eof");
        assert!(eof.is_none());

        // Oversized length prefix is rejected before allocation.
        let bad_len = ((MAX_FRAME_BYTES + 1) as u32).to_be_bytes();
        let mut bad_cursor = io::Cursor::new(bad_len.to_vec());
        let err = read_frame::<_, ClientFrame>(&mut bad_cursor).expect_err("oversized");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}
