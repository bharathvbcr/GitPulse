#!/usr/bin/env bash
set -euo pipefail

# Native FFI verification script for `src-tauri/crates/waylode-protocol`:
#   1. Runs all Rust KAT vectors, UniFFI scaffolding, and key derivation tests.
#   2. Builds the host `staticlib` + `cdylib` and verifies all exported UniFFI FFI symbols.
#   3. Generates Swift and Kotlin JNA bindings via the pinned in-crate `uniffi-bindgen` binary
#      and verifies all expected protocol operations are present in both bindings.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
MOBILE_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
REPO_ROOT="$(cd "${MOBILE_ROOT}/../.." && pwd)"
CRATE_DIR="${REPO_ROOT}/src-tauri/crates/waylode-protocol"
CRATE_MANIFEST="${CRATE_DIR}/Cargo.toml"
HOST_STAGE="${CRATE_DIR}/target/uniffi-host-stage"

echo "=== [1/3] Running waylode-protocol KAT & UniFFI round-trip tests ==="
cargo test --manifest-path "${CRATE_MANIFEST}" --locked

echo "=== [2/3] Building host FFI library, verifying symbols, and running uniffi-bindgen ==="
bash "${SCRIPT_DIR}/build-rust-ffi.sh" --platform host --debug

echo "=== [3/3] Verifying generated Swift and Kotlin UniFFI bindings ==="
SWIFT_OUT="${HOST_STAGE}/swift/WaylodeProtocol.swift"
KOTLIN_OUT="${HOST_STAGE}/kotlin/uniffi/waylode_protocol/waylode_protocol.kt"

REQUIRED_SWIFT_SYMBOLS=(
  "public func hashCanonical("
  "public func renderCanonicalToolInput("
  "public func buildApprovalSigningBytes("
  "public func verifyApprovalDecision("
  "public func hashSteeringText("
  "public func buildSteeringSigningBytes("
  "public func verifySteeringConfirm("
  "public func sealPreview("
  "public func openPreview("
  "public func signRelayRequest("
  "public func deriveEd25519Public("
  "public func deriveX25519Public("
  "public func tunnelInitiatorNew("
  "public func tunnelResponderNew("
  "public func tunnelEncrypt("
  "public func tunnelDecrypt("
  "open class NoiseHandshake:"
  "open class TunnelSession:"
  "public struct RelayAuthHeaders"
  "public enum ApprovalDecisionKind"
)

for pattern in "${REQUIRED_SWIFT_SYMBOLS[@]}"; do
  if ! grep -Fq "${pattern}" "${SWIFT_OUT}"; then
    echo "FAIL-CLOSED: missing '${pattern}' in ${SWIFT_OUT}" >&2
    exit 1
  fi
done

REQUIRED_KOTLIN_SYMBOLS=(
  'fun `hashCanonical`('
  'fun `renderCanonicalToolInput`('
  'fun `buildApprovalSigningBytes`('
  'fun `verifyApprovalDecision`('
  'fun `hashSteeringText`('
  'fun `buildSteeringSigningBytes`('
  'fun `verifySteeringConfirm`('
  'fun `sealPreview`('
  'fun `openPreview`('
  'fun `signRelayRequest`('
  'fun `deriveEd25519Public`('
  'fun `deriveX25519Public`('
  'fun `tunnelInitiatorNew`('
  'fun `tunnelResponderNew`('
  'fun `tunnelEncrypt`('
  'fun `tunnelDecrypt`('
  'open class NoiseHandshake'
  'open class TunnelSession'
  'data class RelayAuthHeaders'
  'enum class ApprovalDecisionKind'
)

for pattern in "${REQUIRED_KOTLIN_SYMBOLS[@]}"; do
  if ! grep -Fq "${pattern}" "${KOTLIN_OUT}"; then
    echo "FAIL-CLOSED: missing '${pattern}' in ${KOTLIN_OUT}" >&2
    exit 1
  fi
done

echo "PASS: All 16 protocol operations verified across Rust tests, exported FFI symbols, Swift, and Kotlin bindings."
