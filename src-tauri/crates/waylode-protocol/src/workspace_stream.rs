//! Resumable, chunked transfer of large workspace inspection payloads over
//! [`crate::wire::FrameClass::Workspace`].
//!
//! Every emitted [`WorkspaceStreamChunk`] obeys [`MAX_WORKSPACE_CHUNK_RAW_BYTES`]
//! and is verified to serialize inside [`MAX_TUNNEL_PLAINTEXT_BYTES`] so arbitrarily
//! large multi-file diffs and DevMap impact graphs transfer cleanly across Noise `IK`
//! transport frames without truncation.

use crate::canonical::{hex_encode, validate_non_empty_id, validate_sha256_hex};
use crate::crypto::MAX_TUNNEL_PLAINTEXT_BYTES;
use crate::error::{ProtocolError, Result};
use crate::wire::{
    ControlPlaneEvent, WorkspaceInspectionPayload, WorkspaceStreamChunk, WorkspaceStreamKind,
    MAX_WORKSPACE_CHUNK_RAW_BYTES,
};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Maximum total reassembled workspace payload accepted by [`WorkspaceStreamAssembler`]
/// (16 MiB) to bound memory usage on mobile clients.
pub const MAX_WORKSPACE_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;

/// Splits a [`WorkspaceInspectionPayload`] into resumable [`WorkspaceStreamChunk`]
/// frames obeying [`MAX_WORKSPACE_CHUNK_RAW_BYTES`] and [`MAX_TUNNEL_PLAINTEXT_BYTES`].
///
/// If `resume_after_chunk` is `Some(last_idx)`, only chunks with `chunk_index > last_idx`
/// are returned so interrupted transfers resume without re-sending verified chunks.
pub fn chunk_workspace_payload(
    stream_id: &str,
    request_id: &str,
    kind: WorkspaceStreamKind,
    payload: &WorkspaceInspectionPayload,
    resume_after_chunk: Option<u32>,
) -> Result<Vec<WorkspaceStreamChunk>> {
    let raw = serde_json::to_vec(payload).map_err(|e| ProtocolError::Json(e.to_string()))?;
    chunk_workspace_bytes(
        stream_id,
        request_id,
        &payload.session_key,
        kind,
        &raw,
        resume_after_chunk,
    )
}

/// Low-level chunker splitting raw UTF-8 JSON bytes into [`WorkspaceStreamChunk`]s.
pub fn chunk_workspace_bytes(
    stream_id: &str,
    request_id: &str,
    session_key: &str,
    kind: WorkspaceStreamKind,
    raw_bytes: &[u8],
    resume_after_chunk: Option<u32>,
) -> Result<Vec<WorkspaceStreamChunk>> {
    validate_non_empty_id(stream_id, "stream_id", 128)?;
    validate_non_empty_id(request_id, "request_id", 128)?;
    validate_non_empty_id(session_key, "session_key", 128)?;
    if raw_bytes.len() > MAX_WORKSPACE_PAYLOAD_BYTES {
        return Err(ProtocolError::TooLarge(format!(
            "workspace payload {} bytes exceeds {} byte limit",
            raw_bytes.len(),
            MAX_WORKSPACE_PAYLOAD_BYTES
        )));
    }

    let payload_sha256 = hex_encode(&Sha256::digest(raw_bytes));
    let slices: Vec<&[u8]> = if raw_bytes.is_empty() {
        vec![&[]]
    } else {
        raw_bytes.chunks(MAX_WORKSPACE_CHUNK_RAW_BYTES).collect()
    };
    let total_chunks = u32::try_from(slices.len())
        .map_err(|_| ProtocolError::TooLarge("too many workspace chunks".to_string()))?;
    let total_bytes = u64::try_from(raw_bytes.len())
        .map_err(|_| ProtocolError::TooLarge("workspace payload size overflow".to_string()))?;

    let mut out = Vec::with_capacity(slices.len());
    for (idx, slice) in slices.into_iter().enumerate() {
        let chunk_index = u32::try_from(idx)
            .map_err(|_| ProtocolError::TooLarge("chunk index overflow".to_string()))?;
        if let Some(after) = resume_after_chunk {
            if chunk_index <= after {
                continue;
            }
        }
        let chunk_sha256 = hex_encode(&Sha256::digest(slice));
        let chunk = WorkspaceStreamChunk {
            stream_id: stream_id.to_string(),
            request_id: request_id.to_string(),
            session_key: session_key.to_string(),
            kind,
            chunk_index,
            total_chunks,
            total_bytes,
            payload_sha256: payload_sha256.clone(),
            chunk_sha256,
            data_b64: STANDARD.encode(slice),
        };
        let encoded_event = serde_json::to_vec(&ControlPlaneEvent::WorkspaceStreamChunk {
            chunk: chunk.clone(),
        })
        .map_err(|e| ProtocolError::Json(e.to_string()))?;
        if encoded_event.len() > MAX_TUNNEL_PLAINTEXT_BYTES {
            return Err(ProtocolError::TooLarge(format!(
                "serialized workspace chunk {} bytes exceeds MAX_TUNNEL_PLAINTEXT_BYTES ({})",
                encoded_event.len(),
                MAX_TUNNEL_PLAINTEXT_BYTES
            )));
        }
        out.push(chunk);
    }

    Ok(out)
}

/// Stateful reassembler for a single resumable [`FrameClass::Workspace`] stream.
///
/// Enforces per-chunk SHA-256 verification, duplicate/replay chunk rejection,
/// consistent stream metadata across chunks, and full-payload SHA-256 verification.
#[derive(Debug, Clone)]
pub struct WorkspaceStreamAssembler {
    stream_id: String,
    session_key: String,
    kind: WorkspaceStreamKind,
    total_chunks: u32,
    total_bytes: u64,
    payload_sha256: String,
    chunks: BTreeMap<u32, Vec<u8>>,
    received_bytes: usize,
}

impl WorkspaceStreamAssembler {
    /// Creates a new assembler initialized from the first received [`WorkspaceStreamChunk`].
    pub fn from_first_chunk(chunk: &WorkspaceStreamChunk) -> Result<Self> {
        validate_non_empty_id(&chunk.stream_id, "stream_id", 128)?;
        validate_non_empty_id(&chunk.session_key, "session_key", 128)?;
        validate_sha256_hex(&chunk.payload_sha256)?;
        if chunk.total_chunks == 0 {
            return Err(ProtocolError::Malformed(
                "workspace stream total_chunks must be >= 1".to_string(),
            ));
        }
        if chunk.total_bytes as usize > MAX_WORKSPACE_PAYLOAD_BYTES {
            return Err(ProtocolError::TooLarge(format!(
                "workspace stream total_bytes {} exceeds {} limit",
                chunk.total_bytes, MAX_WORKSPACE_PAYLOAD_BYTES
            )));
        }
        let mut assembler = Self {
            stream_id: chunk.stream_id.clone(),
            session_key: chunk.session_key.clone(),
            kind: chunk.kind,
            total_chunks: chunk.total_chunks,
            total_bytes: chunk.total_bytes,
            payload_sha256: chunk.payload_sha256.clone(),
            chunks: BTreeMap::new(),
            received_bytes: 0,
        };
        assembler.push_chunk(chunk)?;
        Ok(assembler)
    }

    /// Validates and stores a received [`WorkspaceStreamChunk`].
    ///
    /// Rejects duplicate/replayed `chunk_index`, mismatched stream metadata,
    /// oversized raw chunks, or SHA-256 mismatches.
    pub fn push_chunk(&mut self, chunk: &WorkspaceStreamChunk) -> Result<()> {
        if chunk.stream_id != self.stream_id
            || chunk.session_key != self.session_key
            || chunk.kind != self.kind
            || chunk.total_chunks != self.total_chunks
            || chunk.total_bytes != self.total_bytes
            || chunk.payload_sha256 != self.payload_sha256
        {
            return Err(ProtocolError::BindingMismatch(
                "workspace chunk metadata does not match active stream".to_string(),
            ));
        }
        if chunk.chunk_index >= self.total_chunks {
            return Err(ProtocolError::Malformed(format!(
                "chunk_index {} out of range (total_chunks={})",
                chunk.chunk_index, self.total_chunks
            )));
        }
        if self.chunks.contains_key(&chunk.chunk_index) {
            return Err(ProtocolError::ReplayDetected {
                got: u64::from(chunk.chunk_index),
                high_water: u64::from(self.highest_contiguous_chunk().unwrap_or(0)),
            });
        }
        validate_sha256_hex(&chunk.chunk_sha256)?;
        let raw = STANDARD
            .decode(chunk.data_b64.trim())
            .map_err(|e| ProtocolError::Malformed(format!("chunk data_b64: {e}")))?;
        if raw.len() > MAX_WORKSPACE_CHUNK_RAW_BYTES {
            return Err(ProtocolError::TooLarge(format!(
                "workspace chunk raw length {} exceeds {}",
                raw.len(),
                MAX_WORKSPACE_CHUNK_RAW_BYTES
            )));
        }
        let actual_sha = hex_encode(&Sha256::digest(&raw));
        if actual_sha != chunk.chunk_sha256 {
            return Err(ProtocolError::BindingMismatch(format!(
                "chunk {} sha256 mismatch",
                chunk.chunk_index
            )));
        }
        let next_bytes = self.received_bytes.saturating_add(raw.len());
        if next_bytes > self.total_bytes as usize {
            return Err(ProtocolError::TooLarge(
                "reassembled workspace chunk bytes exceed declared total_bytes".to_string(),
            ));
        }
        self.received_bytes = next_bytes;
        self.chunks.insert(chunk.chunk_index, raw);
        Ok(())
    }

    /// Returns true once every chunk `0..total_chunks` has been received.
    pub fn is_complete(&self) -> bool {
        self.chunks.len() == self.total_chunks as usize
    }

    /// Returns the highest contiguous 0-based chunk index received starting at 0,
    /// suitable for [`crate::wire::WorkspaceInspectReq::resume_after_chunk`].
    pub fn highest_contiguous_chunk(&self) -> Option<u32> {
        let mut highest: Option<u32> = None;
        for expected in 0..self.total_chunks {
            if self.chunks.contains_key(&expected) {
                highest = Some(expected);
            } else {
                break;
            }
        }
        highest
    }

    /// Reassembles the complete payload bytes and verifies `payload_sha256`.
    pub fn finish_bytes(&self) -> Result<Vec<u8>> {
        if !self.is_complete() {
            return Err(ProtocolError::Malformed(format!(
                "workspace stream incomplete: {}/{} chunks",
                self.chunks.len(),
                self.total_chunks
            )));
        }
        let mut assembled = Vec::with_capacity(self.total_bytes as usize);
        for idx in 0..self.total_chunks {
            let slice = self.chunks.get(&idx).ok_or_else(|| {
                ProtocolError::Malformed(format!("missing workspace chunk {idx}"))
            })?;
            assembled.extend_from_slice(slice);
        }
        if assembled.len() as u64 != self.total_bytes {
            return Err(ProtocolError::BindingMismatch(format!(
                "reassembled byte count {} != declared total_bytes {}",
                assembled.len(),
                self.total_bytes
            )));
        }
        let actual_sha = hex_encode(&Sha256::digest(&assembled));
        if actual_sha != self.payload_sha256 {
            return Err(ProtocolError::BindingMismatch(
                "reassembled workspace payload_sha256 mismatch".to_string(),
            ));
        }
        Ok(assembled)
    }

    /// Reassembles, verifies, and parses the [`WorkspaceInspectionPayload`].
    pub fn finish_payload(&self) -> Result<WorkspaceInspectionPayload> {
        let bytes = self.finish_bytes()?;
        serde_json::from_slice(&bytes).map_err(|e| ProtocolError::Json(e.to_string()))
    }
}
