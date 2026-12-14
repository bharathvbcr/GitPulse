//! Shared audit hash-chaining, redaction, and local export formatting crate for Waylode.
//!
//! # Local vs Enterprise boundary
//! - The default feature set (`default = []`) has **zero** network, HTTP, or TLS dependencies
//!   and provides on-disk SHA-256 hash-chain computation/verification, secret redaction helpers,
//!   and local export formatters (`json`, `csv`, `ndjson`, `ocsf`, `cef`).
//! - Enterprise Space relay upload types and host-direct SIEM TLS/HTTP/S3 transport helpers live
//!   strictly behind the `enterprise-siem` Cargo feature, which remains disabled in Primary builds.

pub mod chain;
#[cfg(feature = "enterprise-siem")]
pub mod enterprise;
pub mod format;
pub mod redact;

pub use chain::{
    compute_audit_event_row_sha256, compute_event_row_sha256, hex_encode, sha256_hex,
    space_audit_event_hash, verify_local_chain, AuditEventRow, LocalChainVerification,
    CHAIN_GENESIS_PREV_SHA256,
};
pub use format::{
    format_cef, format_csv, format_export, format_json, format_ndjson, format_ocsf,
    AuditExportFormat, AuditExportRequest, FormattedAuditExport,
};
pub use redact::{redact_event, redact_event_with, redact_opt, redact_text, RedactedAuditEvent};
