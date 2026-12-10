//! Transport-agnostic dual-era MCP protocol negotiation.
//!
//! Both DevMap (`devmap-serve`) and Waylode (`waylode-mcp`) serve two MCP
//! protocol eras over the same server:
//!
//! * **Handshake era** (`2024-11-05` ..= `2025-11-25`): opens with an
//!   `initialize` handshake that negotiates a revision for the connection.
//! * **Modern era** (`2026-07-28`): stateless per-request envelope carrying
//!   `_meta["io.modelcontextprotocol/protocolVersion"]` and
//!   `_meta["io.modelcontextprotocol/clientCapabilities"]`, with
//!   `server/discover` replacing `initialize`.
//!
//! This crate owns the canonical version lists, `_meta` key names, era
//! classification, and `initialize` version selection, returning pure decision
//! values so each server maps outcomes onto its own JSON-RPC response types.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Protocol revisions negotiated over the legacy `initialize` handshake.
///
/// Ordered oldest to newest; the newest ([`LATEST_HANDSHAKE_VERSION`]) is
/// counter-offered when a client asks for an absent or unrecognised revision.
/// Deliberately excludes [`MODERN_PROTOCOL_VERSIONS`]: modern revisions use
/// stateless per-request `_meta` rather than a connection handshake.
pub const HANDSHAKE_PROTOCOL_VERSIONS: &[&str] =
    &["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];

/// The handshake revision counter-offered when a client's requested version is
/// absent or unrecognised.
pub const LATEST_HANDSHAKE_VERSION: &str = "2025-11-25";

/// Protocol revisions served under the modern, per-request `_meta` era.
pub const MODERN_PROTOCOL_VERSIONS: &[&str] = &["2026-07-28"];

/// The newest modern protocol revision this library serves.
pub const LATEST_MODERN_VERSION: &str = "2026-07-28";

/// `_meta` key carrying a modern request's protocol version.
///
/// Its presence selects the modern era on a dual-era server.
pub const META_PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";

/// `_meta` key carrying the client capabilities declared on a modern request.
pub const META_CLIENT_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";

/// `_meta` key carrying server identity on modern responses.
pub const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

/// JSON-RPC 2.0 and MCP error codes emitted during protocol negotiation.
pub mod codes {
    /// Method does not exist in the selected protocol era (e.g. `initialize`
    /// under a modern `_meta` envelope).
    pub const METHOD_NOT_FOUND: i64 = -32601;

    /// Invalid or missing negotiation parameters (e.g. non-string
    /// `_meta.io.modelcontextprotocol/protocolVersion` or missing
    /// `_meta.io.modelcontextprotocol/clientCapabilities`).
    pub const INVALID_PARAMS: i64 = -32602;

    /// `UnsupportedProtocolVersion`: the revision declared in per-request
    /// `_meta` is not one of [`super::MODERN_PROTOCOL_VERSIONS`].
    ///
    /// Carries `data: { "supported": [...], "requested": "..." }`.
    pub const UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;
}

/// Which of the two MCP protocol eras a request asked to be served under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProtocolEra {
    /// No per-request version declared in `_meta`. Handshake semantics apply.
    Handshake,
    /// Request carries valid per-request `_meta` (`protocolVersion` and
    /// `clientCapabilities`) for a supported modern revision.
    Modern,
}

/// Pure refusal describing why a request failed protocol negotiation.
///
/// Callers map this onto their native JSON-RPC error type (`RpcError`,
/// `JsonRpcResponse`, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NegotiationError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl NegotiationError {
    #[must_use]
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    #[must_use]
    pub fn with_data(code: i64, message: impl Into<String>, data: Value) -> Self {
        Self {
            code,
            message: message.into(),
            data: Some(data),
        }
    }
}

/// Pure decision produced by [`decide_request`] for a JSON-RPC request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestDecision {
    /// Legacy `initialize` handshake negotiated to `protocol_version`.
    Initialize { protocol_version: &'static str },
    /// Stateless `server/discover` probe. Allowed in both eras, including
    /// without `_meta` before any `initialize` handshake.
    Discover { era: ProtocolEra },
    /// Any other method cleared for normal dispatch under `era`.
    Dispatch { era: ProtocolEra },
}

fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Negotiate a legacy handshake protocol revision against the client's request.
///
/// Returns the requested revision when it is in [`HANDSHAKE_PROTOCOL_VERSIONS`],
/// otherwise counter-offers [`LATEST_HANDSHAKE_VERSION`].
#[must_use]
pub fn negotiate_handshake_version(requested: Option<&str>) -> &'static str {
    match requested {
        Some(asked) => HANDSHAKE_PROTOCOL_VERSIONS
            .iter()
            .find(|known| **known == asked)
            .copied()
            .unwrap_or(LATEST_HANDSHAKE_VERSION),
        None => LATEST_HANDSHAKE_VERSION,
    }
}

/// Extract `params.protocolVersion` (if present and a string) and negotiate a
/// legacy handshake revision via [`negotiate_handshake_version`].
#[must_use]
pub fn negotiate_initialize_params(params: Option<&Value>) -> &'static str {
    let requested = params
        .and_then(|p| p.get("protocolVersion"))
        .and_then(Value::as_str);
    negotiate_handshake_version(requested)
}

/// Classify a request's protocol era from its `params._meta`, refusing any
/// malformed or unsupported modern envelope.
///
/// Three distinct refusals:
/// * non-string `_meta.io.modelcontextprotocol/protocolVersion` -> `-32602`
/// * unsupported version in `_meta.io.modelcontextprotocol/protocolVersion` ->
///   `-32022` with `data: { "supported": MODERN_PROTOCOL_VERSIONS, "requested": ... }`
/// * missing `_meta.io.modelcontextprotocol/clientCapabilities` -> `-32602`
pub fn classify_era(params: Option<&Value>) -> Result<ProtocolEra, NegotiationError> {
    let meta = match params.and_then(|params| params.get("_meta")) {
        Some(meta) => meta,
        None => return Ok(ProtocolEra::Handshake),
    };
    let stated = match meta.get(META_PROTOCOL_VERSION) {
        None => return Ok(ProtocolEra::Handshake),
        Some(Value::String(stated)) => stated.as_str(),
        Some(other) => {
            return Err(NegotiationError::new(
                codes::INVALID_PARAMS,
                format!(
                    "_meta.{META_PROTOCOL_VERSION} must be a version string such as \"{}\", got {}",
                    MODERN_PROTOCOL_VERSIONS[0],
                    json_kind(other)
                ),
            ));
        }
    };

    if !MODERN_PROTOCOL_VERSIONS.contains(&stated) {
        let reachable = if HANDSHAKE_PROTOCOL_VERSIONS.contains(&stated) {
            format!(
                " {stated} is a handshake revision: it is reached by sending `initialize` with \
no per-request protocol version, not by declaring it in _meta."
            )
        } else {
            String::new()
        };
        return Err(NegotiationError::with_data(
            codes::UNSUPPORTED_PROTOCOL_VERSION,
            format!(
                "this server serves {} through per-request _meta; the request declared {stated}.\
{reachable}",
                MODERN_PROTOCOL_VERSIONS.join(", ")
            ),
            json!({
                "supported": MODERN_PROTOCOL_VERSIONS,
                "requested": stated,
            }),
        ));
    }

    if meta.get(META_CLIENT_CAPABILITIES).is_none() {
        return Err(NegotiationError::new(
            codes::INVALID_PARAMS,
            format!(
                "_meta.{META_CLIENT_CAPABILITIES} is required on every request of this revision. \
An empty object declares no optional capabilities; omitting it is a different statement, because \
a stateless server has no earlier request to infer them from."
            ),
        ));
    }

    Ok(ProtocolEra::Modern)
}

/// Classify a JSON-RPC request and produce a pure [`RequestDecision`].
///
/// Enforces:
/// * Modern `_meta` validation via [`classify_era`].
/// * `initialize` under a modern envelope is refused with `-32601`
///   (`Method not found`).
/// * Legacy `initialize` negotiates a revision from
///   [`HANDSHAKE_PROTOCOL_VERSIONS`].
/// * `server/discover` is always permitted statelessly in either era.
pub fn decide_request(
    method: &str,
    params: Option<&Value>,
) -> Result<RequestDecision, NegotiationError> {
    let era = classify_era(params)?;
    match (method, era) {
        ("initialize", ProtocolEra::Modern) => Err(NegotiationError::new(
            codes::METHOD_NOT_FOUND,
            format!(
                "'initialize' is not a method of {}: that revision replaced the handshake \
with per-request metadata. Use 'server/discover' to learn what this server supports. To \
handshake instead, send 'initialize' without a per-request _meta.{META_PROTOCOL_VERSION}; this \
server also serves {}.",
                MODERN_PROTOCOL_VERSIONS.join(", "),
                HANDSHAKE_PROTOCOL_VERSIONS.join(", ")
            ),
        )),
        ("initialize", ProtocolEra::Handshake) => Ok(RequestDecision::Initialize {
            protocol_version: negotiate_initialize_params(params),
        }),
        ("server/discover", era) => Ok(RequestDecision::Discover { era }),
        (_, era) => Ok(RequestDecision::Dispatch { era }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_versions_are_ordered_and_end_with_latest() {
        assert!(HANDSHAKE_PROTOCOL_VERSIONS
            .windows(2)
            .all(|pair| pair[0] < pair[1]));
        assert_eq!(
            HANDSHAKE_PROTOCOL_VERSIONS.last().copied(),
            Some(LATEST_HANDSHAKE_VERSION)
        );
    }

    #[test]
    fn negotiate_honours_every_supported_handshake_version() {
        for &version in HANDSHAKE_PROTOCOL_VERSIONS {
            assert_eq!(negotiate_handshake_version(Some(version)), version);
        }
        assert_eq!(
            negotiate_handshake_version(Some("1999-01-01")),
            LATEST_HANDSHAKE_VERSION
        );
        assert_eq!(
            negotiate_handshake_version(Some(LATEST_MODERN_VERSION)),
            LATEST_HANDSHAKE_VERSION
        );
        assert_eq!(negotiate_handshake_version(None), LATEST_HANDSHAKE_VERSION);
    }

    #[test]
    fn classify_era_rejects_non_string_version() {
        let params = json!({
            "_meta": {
                META_PROTOCOL_VERSION: 20260728,
                META_CLIENT_CAPABILITIES: {}
            }
        });
        let err = classify_era(Some(&params)).expect_err("must reject number");
        assert_eq!(err.code, codes::INVALID_PARAMS);
        assert!(err.message.contains("number"), "{}", err.message);
    }

    #[test]
    fn classify_era_notes_handshake_revision_in_meta() {
        let params = json!({
            "_meta": {
                META_PROTOCOL_VERSION: "2025-11-25",
                META_CLIENT_CAPABILITIES: {}
            }
        });
        let err = classify_era(Some(&params)).expect_err("must reject handshake in _meta");
        assert_eq!(err.code, codes::UNSUPPORTED_PROTOCOL_VERSION);
        assert!(
            err.message.contains("handshake revision"),
            "{}",
            err.message
        );
        let data = err.data.expect("data");
        assert_eq!(data["supported"], json!(MODERN_PROTOCOL_VERSIONS));
        assert_eq!(data["requested"], "2025-11-25");
    }

    #[test]
    fn decide_request_routes_discover_and_ping() {
        assert_eq!(
            decide_request("server/discover", Some(&json!({}))),
            Ok(RequestDecision::Discover {
                era: ProtocolEra::Handshake
            })
        );
        let modern = json!({
            "_meta": {
                META_PROTOCOL_VERSION: LATEST_MODERN_VERSION,
                META_CLIENT_CAPABILITIES: {}
            }
        });
        assert_eq!(
            decide_request("ping", Some(&modern)),
            Ok(RequestDecision::Dispatch {
                era: ProtocolEra::Modern
            })
        );
    }
}
