// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Bounded length-prefixed JSON wire protocol for `waylode-cred-broker`.
//!
//! Transport is strictly POSIX Unix domain sockets (`AF_UNIX`, `SOCK_STREAM`)
//! or inherited `socketpair` file descriptors. Every frame is prefixed with a
//! 4-byte big-endian `u32` payload length, hard-capped at [`MAX_FRAME_BYTES`].

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{self, Read, Write};

/// Protocol version advertised in `ping` responses.
pub const PROTOCOL_VERSION: u32 = 1;

/// Maximum serialized JSON frame size (64 KiB).
pub const MAX_FRAME_BYTES: usize = 64 * 1024;

/// Maximum bundle payload size read from stdin or an inherited FD (256 KiB).
pub const MAX_BUNDLE_BYTES: usize = 256 * 1024;

/// Explicit authorization scopes served by the broker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    TrustAnchor,
    ClaudeKey,
    ForgeToken,
    ManviProvider,
}

impl Scope {
    pub const ALL: [Scope; 4] = [
        Scope::TrustAnchor,
        Scope::ClaudeKey,
        Scope::ForgeToken,
        Scope::ManviProvider,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Scope::TrustAnchor => "trust_anchor",
            Scope::ClaudeKey => "claude_key",
            Scope::ForgeToken => "forge_token",
            Scope::ManviProvider => "manvi_provider",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "trust_anchor" => Some(Self::TrustAnchor),
            "claude_key" => Some(Self::ClaudeKey),
            "forge_token" => Some(Self::ForgeToken),
            "manvi_provider" => Some(Self::ManviProvider),
            _ => None,
        }
    }
}

/// Incoming JSON credential bundle injected once at startup (stdin or FD) or
/// via an authorized in-memory `rotate` request. Never persisted to disk.
#[derive(Debug, Default, Deserialize)]
pub struct BundlePayload {
    /// 32-byte trust anchor values (base64 or 64-char hex) keyed by account name
    /// (`account-identity-ed25519-pub`, `host-device-ed25519-seed`,
    /// `host-noise-static-x25519`).
    #[serde(default)]
    pub trust_anchors: BTreeMap<String, String>,
    /// Claude API key and setup tokens keyed by `"api_key"`, `"setup_token"`,
    /// or `"setup_token:<account>"`.
    #[serde(default)]
    pub claude_keys: BTreeMap<String, String>,
    /// Forge / tracker tokens keyed by `"<service>/<account>"`.
    #[serde(default)]
    pub forge_tokens: BTreeMap<String, String>,
    /// Manvi provider credential maps keyed by provider name (e.g. `"anthropic"`,
    /// `"bedrock"`) -> map of `ENV_VAR -> secret`.
    #[serde(default)]
    pub manvi_providers: BTreeMap<String, BTreeMap<String, String>>,
    /// Optional per-scope role tokens (e.g. `"trust_anchor"`, `"claude_key"`,
    /// `"forge_token"`, `"manvi_provider"`, `"admin"`).
    #[serde(default)]
    pub role_tokens: BTreeMap<String, String>,
}

/// Client request frame.
#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// Non-blocking liveness probe. Never returns secret bytes.
    Ping,
    /// Retrieve a single secret or provider map for `(scope, key)`.
    Get {
        scope: Scope,
        key: String,
        #[serde(default)]
        role_token: Option<String>,
    },
    /// Check whether `(scope, key)` is provisioned without returning secret bytes.
    Exists {
        scope: Scope,
        key: String,
        #[serde(default)]
        role_token: Option<String>,
    },
    /// Atomically replace the in-memory credential bundle and zeroize the old one.
    Rotate {
        bundle: BundlePayload,
        #[serde(default)]
        role_token: Option<String>,
    },
}

/// Broker response frame.
#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub values: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub present: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rotated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Response {
    pub fn pong(scopes: Vec<String>) -> Self {
        Self {
            ok: true,
            version: Some(PROTOCOL_VERSION),
            scopes: Some(scopes),
            value: None,
            values: None,
            present: None,
            rotated: None,
            code: None,
            error: None,
        }
    }

    pub fn value(val: String) -> Self {
        Self {
            ok: true,
            version: None,
            scopes: None,
            value: Some(val),
            values: None,
            present: None,
            rotated: None,
            code: None,
            error: None,
        }
    }

    pub fn values(map: BTreeMap<String, String>) -> Self {
        Self {
            ok: true,
            version: None,
            scopes: None,
            value: None,
            values: Some(map),
            present: None,
            rotated: None,
            code: None,
            error: None,
        }
    }

    pub fn exists(present: bool) -> Self {
        Self {
            ok: true,
            version: None,
            scopes: None,
            value: None,
            values: None,
            present: Some(present),
            rotated: None,
            code: None,
            error: None,
        }
    }

    pub fn rotated() -> Self {
        Self {
            ok: true,
            version: None,
            scopes: None,
            value: None,
            values: None,
            present: None,
            rotated: Some(true),
            code: None,
            error: None,
        }
    }

    pub fn err(code: &str, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            version: None,
            scopes: None,
            value: None,
            values: None,
            present: None,
            rotated: None,
            code: Some(code.to_string()),
            error: Some(message.into()),
        }
    }
}

/// Reads a single 4-byte big-endian length-prefixed frame.
/// Returns `Ok(None)` on clean EOF before the length header.
pub fn read_frame<R: Read>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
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
            format!("frame length {len} outside 1..={MAX_FRAME_BYTES}"),
        ));
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;
    Ok(Some(payload))
}

/// Writes a single 4-byte big-endian length-prefixed frame.
pub fn write_frame<W: Write>(writer: &mut W, payload: &[u8]) -> io::Result<()> {
    if payload.is_empty() || payload.len() > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "frame length {} outside 1..={MAX_FRAME_BYTES}",
                payload.len()
            ),
        ));
    }
    let len = (payload.len() as u32).to_be_bytes();
    writer.write_all(&len)?;
    writer.write_all(payload)?;
    writer.flush()
}
