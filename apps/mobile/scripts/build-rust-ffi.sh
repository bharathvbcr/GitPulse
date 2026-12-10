#!/usr/bin/env bash
set -euo pipefail

# Build Rust FFI native libraries (`src-tauri/crates/waylode-protocol`) for Waylode Mobile:
#   - host:    macOS/Linux host `staticlib` + `cdylib` verification build + UniFFI bindgen check
#   - ios:     `WaylodeProtocol.xcframework` + Swift bindings -> modules/waylode-crypto/ios/
#   - android: `libwaylode_protocol.so` (arm64-v8a, armeabi-v7a, x86_64) via `cargo ndk`
#              + Kotlin JNA bindings -> modules/waylode-crypto/android/src/main/
#
# Usage:
#   ./scripts/build-rust-ffi.sh [--platform host|ios|android|all] [--debug|--release] [--check]

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
MOBILE_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
REPO_ROOT="$(cd "${MOBILE_ROOT}/../.." && pwd)"
CRATE_DIR="${REPO_ROOT}/src-tauri/crates/waylode-protocol"
CRATE_MANIFEST="${CRATE_DIR}/Cargo.toml"
UNIFFI_CONFIG="${CRATE_DIR}/uniffi.toml"
TARGET_DIR="${CRATE_DIR}/target"

IOS_MODULE_DIR="${MOBILE_ROOT}/modules/waylode-crypto/ios"
IOS_FRAMEWORKS_DIR="${IOS_MODULE_DIR}/Frameworks"
IOS_GENERATED_SWIFT_DIR="${IOS_MODULE_DIR}/Generated"
IOS_XCFRAMEWORK_OUT="${IOS_FRAMEWORKS_DIR}/WaylodeProtocol.xcframework"
IOS_BINDGEN_STAGE="${TARGET_DIR}/uniffi-swift-stage"
IOS_HEADERS_STAGE="${TARGET_DIR}/xcframework-headers"
HOST_BINDGEN_STAGE="${TARGET_DIR}/uniffi-host-stage"

ANDROID_MAIN_DIR="${MOBILE_ROOT}/modules/waylode-crypto/android/src/main"
ANDROID_JNILIBS_OUT="${ANDROID_MAIN_DIR}/jniLibs"
ANDROID_KOTLIN_OUT="${ANDROID_MAIN_DIR}/java"

PLATFORM="all"
PROFILE="release"
CHECK_ONLY=0

usage() {
  cat <<'EOF'
Usage: build-rust-ffi.sh [options]

Options:
  --platform <host|ios|android|all>  Target platform(s) to build (default: all)
  --release                          Build with --release (default)
  --debug                            Build debug profile
  --check                            Check installed toolchains/targets without building
  -h, --help                         Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --platform)
      PLATFORM="${2:-}"
      shift 2
      ;;
    --release)
      PROFILE="release"
      shift
      ;;
    --debug)
      PROFILE="debug"
      shift
      ;;
    --check)
      CHECK_ONLY=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

case "${PLATFORM}" in
  host|ios|android|all) ;;
  *)
    echo "Invalid --platform value: '${PLATFORM}' (expected host, ios, android, or all)" >&2
    exit 2
    ;;
esac

CARGO_PROFILE_ARGS=()
if [[ "${PROFILE}" == "release" ]]; then
  CARGO_PROFILE_ARGS=(--release)
fi

has_rust_target() {
  local target="$1"
  rustup target list --installed | grep -qx "${target}"
}

ensure_rust_targets() {
  local missing=()
  for t in "$@"; do
    if ! has_rust_target "$t"; then
      missing+=("$t")
    fi
  done
  if [[ ${#missing[@]} -gt 0 ]]; then
    echo "Missing Rust target(s): ${missing[*]}" >&2
    echo "Install with: rustup target add ${missing[*]}" >&2
    return 1
  fi
}

# Build and run the pinned in-crate `uniffi-bindgen` binary from `waylode-protocol`.
# Fails closed if compilation or code generation fails.
run_uniffi_bindgen() {
  local bindgen_bin="${TARGET_DIR}/debug/uniffi-bindgen"
  if [[ ! -x "${bindgen_bin}" ]]; then
    echo "Building pinned in-crate uniffi-bindgen binary..."
    cargo build --manifest-path "${CRATE_MANIFEST}" --features bindgen-cli --bin uniffi-bindgen --locked
  fi
  if [[ ! -x "${bindgen_bin}" ]]; then
    echo "FAIL-CLOSED: pinned uniffi-bindgen binary missing at ${bindgen_bin}" >&2
    exit 1
  fi
  (cd "${CRATE_DIR}" && "${bindgen_bin}" "$@")
}

verify_uniffi_symbols() {
  local lib_path="$1"
  if ! command -v nm >/dev/null 2>&1; then
    echo "FAIL-CLOSED: 'nm' is required to verify exported UniFFI FFI symbols." >&2
    exit 1
  fi

  local symbols
  if [[ "${lib_path}" == *.so ]]; then
    symbols="$(nm -D --defined-only "${lib_path}")"
  else
    symbols="$(nm -gU "${lib_path}")"
  fi

  local required_symbols=(
    "uniffi_waylode_protocol_fn_func_hash_canonical"
    "uniffi_waylode_protocol_fn_func_render_canonical_tool_input"
    "uniffi_waylode_protocol_fn_func_build_approval_signing_bytes"
    "uniffi_waylode_protocol_fn_func_verify_approval_decision"
    "uniffi_waylode_protocol_fn_func_hash_steering_text"
    "uniffi_waylode_protocol_fn_func_build_steering_signing_bytes"
    "uniffi_waylode_protocol_fn_func_verify_steering_confirm"
    "uniffi_waylode_protocol_fn_func_seal_preview"
    "uniffi_waylode_protocol_fn_func_open_preview"
    "uniffi_waylode_protocol_fn_func_sign_relay_request"
    "uniffi_waylode_protocol_fn_func_derive_ed25519_public"
    "uniffi_waylode_protocol_fn_func_derive_x25519_public"
    "uniffi_waylode_protocol_fn_func_tunnel_initiator_new"
    "uniffi_waylode_protocol_fn_func_tunnel_responder_new"
    "uniffi_waylode_protocol_fn_func_tunnel_encrypt"
    "uniffi_waylode_protocol_fn_func_tunnel_decrypt"
    "uniffi_waylode_protocol_fn_method_noisehandshake_write_message"
    "uniffi_waylode_protocol_fn_method_noisehandshake_read_message"
    "uniffi_waylode_protocol_fn_method_noisehandshake_into_transport"
    "uniffi_waylode_protocol_fn_method_tunnelsession_handshake_hash"
  )

  local missing=()
  for sym in "${required_symbols[@]}"; do
    if ! grep -q "${sym}" <<< "${symbols}"; then
      missing+=("${sym}")
    fi
  done

  if [[ ${#missing[@]} -gt 0 ]]; then
    echo "FAIL-CLOSED: missing exported UniFFI symbol(s) in ${lib_path}:" >&2
    printf '  - %s\n' "${missing[@]}" >&2
    exit 1
  fi
  echo "Verified ${#required_symbols[@]} exported UniFFI FFI symbols in ${lib_path}"
}

print_toolchain_inventory() {
  echo "=== Waylode Rust FFI Toolchain Inventory ==="
  echo "Repo root:        ${REPO_ROOT}"
  echo "Crate manifest:   ${CRATE_MANIFEST}"
  echo "UniFFI config:    ${UNIFFI_CONFIG}"
  echo "Cargo:            $(cargo --version 2>/dev/null || echo 'missing')"
  echo "Xcodebuild:       $(xcodebuild -version 2>/dev/null | head -n 1 || echo 'missing')"
  echo "uniffi-bindgen:   in-crate pinned binary (--features bindgen-cli --bin uniffi-bindgen)"
  echo "cargo-ndk:        $(command -v cargo-ndk 2>/dev/null || echo 'not installed')"
  echo "ANDROID_HOME:     ${ANDROID_HOME:-unset}"
  echo "ANDROID_NDK_HOME: ${ANDROID_NDK_HOME:-unset}"
  echo "Installed mobile targets:"
  for t in aarch64-apple-ios aarch64-apple-ios-sim x86_64-apple-ios \
           aarch64-linux-android armv7-linux-androideabi x86_64-linux-android; do
    if has_rust_target "$t"; then
      echo "  [installed] $t"
    else
      echo "  [missing]   $t"
    fi
  done
}

build_host() {
  echo "=== Building waylode-protocol host staticlib + cdylib (${PROFILE}) ==="
  cargo build --manifest-path "${CRATE_MANIFEST}" --lib --locked ${CARGO_PROFILE_ARGS[@]+"${CARGO_PROFILE_ARGS[@]}"}

  local out_dir="${TARGET_DIR}/${PROFILE}"
  local static_lib="${out_dir}/libwaylode_protocol.a"
  local dyn_lib=""
  if [[ -f "${out_dir}/libwaylode_protocol.dylib" ]]; then
    dyn_lib="${out_dir}/libwaylode_protocol.dylib"
  elif [[ -f "${out_dir}/libwaylode_protocol.so" ]]; then
    dyn_lib="${out_dir}/libwaylode_protocol.so"
  fi

  if [[ ! -f "${static_lib}" || -z "${dyn_lib}" ]]; then
    echo "FAIL-CLOSED: Expected both staticlib (.a) and cdylib (.dylib/.so) in ${out_dir}" >&2
    exit 1
  fi

  verify_uniffi_symbols "${dyn_lib}"

  echo "=== Verifying Swift & Kotlin UniFFI bindgen from host library ==="
  rm -rf "${HOST_BINDGEN_STAGE}"
  mkdir -p "${HOST_BINDGEN_STAGE}/swift" "${HOST_BINDGEN_STAGE}/kotlin"

  run_uniffi_bindgen generate \
    --library "${dyn_lib}" \
    --language swift \
    --config "${UNIFFI_CONFIG}" \
    --out-dir "${HOST_BINDGEN_STAGE}/swift"

  run_uniffi_bindgen generate \
    --library "${dyn_lib}" \
    --language kotlin \
    --config "${UNIFFI_CONFIG}" \
    --out-dir "${HOST_BINDGEN_STAGE}/kotlin"

  if [[ ! -s "${HOST_BINDGEN_STAGE}/swift/WaylodeProtocol.swift" || \
        ! -s "${HOST_BINDGEN_STAGE}/swift/WaylodeProtocolFFI.h" || \
        ! -s "${HOST_BINDGEN_STAGE}/swift/WaylodeProtocolFFI.modulemap" ]]; then
    echo "FAIL-CLOSED: Swift UniFFI bindgen did not produce WaylodeProtocol.swift, WaylodeProtocolFFI.h, and WaylodeProtocolFFI.modulemap" >&2
    exit 1
  fi

  if [[ ! -s "${HOST_BINDGEN_STAGE}/kotlin/uniffi/waylode_protocol/waylode_protocol.kt" ]]; then
    echo "FAIL-CLOSED: Kotlin UniFFI bindgen did not produce uniffi/waylode_protocol/waylode_protocol.kt" >&2
    exit 1
  fi

  echo "Built host artifacts and verified Swift + Kotlin UniFFI bindings:"
  ls -lh "${static_lib}" "${dyn_lib}" \
    "${HOST_BINDGEN_STAGE}/swift/WaylodeProtocol.swift" \
    "${HOST_BINDGEN_STAGE}/swift/WaylodeProtocolFFI.h" \
    "${HOST_BINDGEN_STAGE}/kotlin/uniffi/waylode_protocol/waylode_protocol.kt"
}

prepare_ios_bindings() {
  local sample_lib="$1"
  rm -rf "${IOS_BINDGEN_STAGE}" "${IOS_HEADERS_STAGE}"
  mkdir -p "${IOS_BINDGEN_STAGE}" "${IOS_HEADERS_STAGE}" "${IOS_GENERATED_SWIFT_DIR}" "${IOS_FRAMEWORKS_DIR}"

  echo "Generating Swift UniFFI bindings via pinned in-crate uniffi-bindgen..."
  run_uniffi_bindgen generate \
    --library "${sample_lib}" \
    --language swift \
    --config "${UNIFFI_CONFIG}" \
    --out-dir "${IOS_BINDGEN_STAGE}"

  local swift_file="${IOS_BINDGEN_STAGE}/WaylodeProtocol.swift"
  local header_file="${IOS_BINDGEN_STAGE}/WaylodeProtocolFFI.h"
  local modulemap_file="${IOS_BINDGEN_STAGE}/WaylodeProtocolFFI.modulemap"

  if [[ ! -s "${swift_file}" || ! -s "${header_file}" || ! -s "${modulemap_file}" ]]; then
    echo "FAIL-CLOSED: uniffi-bindgen failed to emit non-empty WaylodeProtocol.swift, WaylodeProtocolFFI.h, and WaylodeProtocolFFI.modulemap" >&2
    exit 1
  fi

  cp "${header_file}" "${IOS_HEADERS_STAGE}/WaylodeProtocolFFI.h"
  cp "${modulemap_file}" "${IOS_HEADERS_STAGE}/module.modulemap"
  cp "${swift_file}" "${IOS_GENERATED_SWIFT_DIR}/WaylodeProtocol.swift"
  cp "${swift_file}" "${IOS_FRAMEWORKS_DIR}/WaylodeProtocol.swift"
}

build_ios() {
  echo "=== Building iOS WaylodeProtocol.xcframework (${PROFILE}) ==="
  if ! command -v xcodebuild >/dev/null 2>&1; then
    echo "xcodebuild is required to build WaylodeProtocol.xcframework (macOS + Xcode)." >&2
    exit 1
  fi

  ensure_rust_targets aarch64-apple-ios aarch64-apple-ios-sim

  local xcframework_args=()

  # iOS device slice (arm64)
  cargo build --manifest-path "${CRATE_MANIFEST}" --lib --locked \
    --target aarch64-apple-ios ${CARGO_PROFILE_ARGS[@]+"${CARGO_PROFILE_ARGS[@]}"}
  local ios_device_lib="${TARGET_DIR}/aarch64-apple-ios/${PROFILE}/libwaylode_protocol.a"

  # iOS simulator slice (arm64, plus x86_64 universal lipo if installed)
  cargo build --manifest-path "${CRATE_MANIFEST}" --lib --locked \
    --target aarch64-apple-ios-sim ${CARGO_PROFILE_ARGS[@]+"${CARGO_PROFILE_ARGS[@]}"}
  local ios_sim_arm64="${TARGET_DIR}/aarch64-apple-ios-sim/${PROFILE}/libwaylode_protocol.a"
  local ios_sim_lib="${ios_sim_arm64}"

  if has_rust_target x86_64-apple-ios; then
    cargo build --manifest-path "${CRATE_MANIFEST}" --lib --locked \
      --target x86_64-apple-ios ${CARGO_PROFILE_ARGS[@]+"${CARGO_PROFILE_ARGS[@]}"}
    local ios_sim_x64="${TARGET_DIR}/x86_64-apple-ios/${PROFILE}/libwaylode_protocol.a"
    local ios_sim_fat_dir="${TARGET_DIR}/ios-sim-universal/${PROFILE}"
    mkdir -p "${ios_sim_fat_dir}"
    ios_sim_lib="${ios_sim_fat_dir}/libwaylode_protocol.a"
    lipo -create "${ios_sim_arm64}" "${ios_sim_x64}" -output "${ios_sim_lib}"
  fi

  prepare_ios_bindings "${ios_device_lib}"

  xcframework_args+=(
    -library "${ios_device_lib}" -headers "${IOS_HEADERS_STAGE}"
    -library "${ios_sim_lib}" -headers "${IOS_HEADERS_STAGE}"
  )

  mkdir -p "${IOS_FRAMEWORKS_DIR}"
  rm -rf "${IOS_XCFRAMEWORK_OUT}"
  xcodebuild -create-xcframework "${xcframework_args[@]}" -output "${IOS_XCFRAMEWORK_OUT}"
  echo "Built iOS XCFramework: ${IOS_XCFRAMEWORK_OUT}"
  echo "Generated Swift bindings: ${IOS_GENERATED_SWIFT_DIR}/WaylodeProtocol.swift"
}

build_android() {
  echo "=== Building Android libwaylode_protocol.so via cargo-ndk (${PROFILE}) ==="
  if ! command -v cargo-ndk >/dev/null 2>&1; then
    echo "cargo-ndk is required for Android .so builds. Install with: cargo install cargo-ndk" >&2
    exit 1
  fi

  ensure_rust_targets aarch64-linux-android armv7-linux-androideabi x86_64-linux-android

  if [[ -z "${ANDROID_NDK_HOME:-}" && -n "${ANDROID_HOME:-}" && -d "${ANDROID_HOME}/ndk" ]]; then
    local latest_ndk
    latest_ndk="$(ls -1 "${ANDROID_HOME}/ndk" | sort -V | tail -n 1 || true)"
    if [[ -n "${latest_ndk}" ]]; then
      export ANDROID_NDK_HOME="${ANDROID_HOME}/ndk/${latest_ndk}"
    fi
  fi

  if [[ -z "${ANDROID_NDK_HOME:-}" || ! -d "${ANDROID_NDK_HOME}" ]]; then
    echo "ANDROID_NDK_HOME is not set (or no NDK found under ANDROID_HOME/ndk)." >&2
    exit 1
  fi

  mkdir -p "${ANDROID_JNILIBS_OUT}" "${ANDROID_KOTLIN_OUT}"
  cargo ndk \
    --manifest-path "${CRATE_MANIFEST}" \
    -t arm64-v8a \
    -t armeabi-v7a \
    -t x86_64 \
    -o "${ANDROID_JNILIBS_OUT}" \
    build --lib --locked ${CARGO_PROFILE_ARGS[@]+"${CARGO_PROFILE_ARGS[@]}"}

  local android_arm64_so="${ANDROID_JNILIBS_OUT}/arm64-v8a/libwaylode_protocol.so"
  if [[ ! -f "${android_arm64_so}" ]]; then
    echo "FAIL-CLOSED: expected ${android_arm64_so} after cargo-ndk build" >&2
    exit 1
  fi

  echo "Generating Kotlin JNA UniFFI bindings via pinned in-crate uniffi-bindgen..."
  run_uniffi_bindgen generate \
    --library "${android_arm64_so}" \
    --language kotlin \
    --config "${UNIFFI_CONFIG}" \
    --out-dir "${ANDROID_KOTLIN_OUT}"

  local kotlin_out="${ANDROID_KOTLIN_OUT}/uniffi/waylode_protocol/waylode_protocol.kt"
  if [[ ! -s "${kotlin_out}" ]]; then
    echo "FAIL-CLOSED: Kotlin UniFFI bindgen did not produce ${kotlin_out}" >&2
    exit 1
  fi

  echo "Built Android jniLibs in: ${ANDROID_JNILIBS_OUT}"
  find "${ANDROID_JNILIBS_OUT}" -name 'libwaylode_protocol.so' -exec ls -lh {} +
  echo "Generated Kotlin JNA bindings: ${kotlin_out}"
}

if [[ "${CHECK_ONLY}" -eq 1 ]]; then
  print_toolchain_inventory
  exit 0
fi

case "${PLATFORM}" in
  host)
    build_host
    ;;
  ios)
    build_ios
    ;;
  android)
    build_android
    ;;
  all)
    build_host
    build_ios
    build_android
    ;;
esac
