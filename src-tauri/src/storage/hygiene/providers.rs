//! DevCouncil owns reusable eligibility and baseline agent guidance.
//! Waylode layers its local build-cache policy on top here so agents keep
//! per-lane isolated `CARGO_TARGET_DIR` folders while permitting Waylode-managed
//! compiler wrapping (`lease_wrapper`) without mutating global Cargo config.
pub use devmap_query::hygiene::{local_provider, protected_artifact, CACHE_ADVICE};

/// Cargo cache guidance tailored for Waylode's per-lane target isolation plus
/// Waylode-managed local CAS compiler wrapping.
pub const WAYLODE_CARGO_CACHE_ADVICE: &str = "Cargo 1.88+ expires unused global data during substantial online commands. Leave it enabled; target directories need separate review. Give each concurrent lane its own target directory and remove it when the lane ends; do not share one target directory across lanes. Waylode-managed compiler caching through the build-lease wrapper (RUSTC_WRAPPER / local CAS) is permitted; do not edit global ~/.cargo/config.toml.";

/// Agent hygiene rules derived from DevCouncil's baseline with Waylode's
/// build-lease compiler-wrapper rule layered on top.
#[must_use]
pub fn waylode_agent_rules() -> String {
    devmap_query::hygiene::AGENT_RULES.replace(
        "- Do not set `RUSTC_WRAPPER`, sccache or other machine-wide Cargo configuration.",
        "- Do not set machine-wide Cargo configuration (`~/.cargo/config.toml`) or ad-hoc compiler wrappers; Waylode-managed compiler caching (`RUSTC_WRAPPER`, `SCCACHE_DIR`, `CCACHE_DIR`) injected per-build by the build-lease wrapper is permitted while each lane keeps its own isolated `CARGO_TARGET_DIR`.",
    )
}
