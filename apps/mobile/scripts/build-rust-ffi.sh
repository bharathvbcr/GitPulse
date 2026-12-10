#!/usr/bin/env bash
set -euo pipefail

# Build Rust FFI native libraries (`src-tauri/crates/waylode-protocol`) for Waylode Mobile:
#   - host:    macOS/Linux host `staticlib` + `cdylib` verification build
#   - ios:     `WaylodeProtocol.xcframework` -> modules/waylode-crypto/ios/Frameworks/
#   - android: `libwaylode_protocol.so` (arm64-v8a, armeabi-v7a, x86_64) via `cargo ndk`
#              -> modules/waylode-crypto/android/src/main/jniLibs/
#
# Usage:
#   ./scripts/build-rust-ffi.sh [--platform host|ios|android|all] [--debug|--release] [--check]

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
MOBILE_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
REPO_ROOT="$(cd "${MOBILE_ROOT}/../.." && pwd)"
CRATE_DIR="${REPO_ROOT}/src-tauri/crates/waylode-protocol"
CRATE_MANIFEST="${CRATE_DIR}/Cargo.toml"
TARGET_DIR="${CRATE_DIR}/target"

IOS_FRAMEWORKS_DIR="${MOBILE_ROOT}/modules/waylode-crypto/ios/Frameworks"
IOS_XCFRAMEWORK_OUT="${IOS_FRAMEWORKS_DIR}/WaylodeProtocol.xcframework"
IOS_GENERATED_SWIFT_DIR="${MOBILE_ROOT}/modules/waylode-crypto/ios/Generated"
IOS_HEADERS_STAGE="${TARGET_DIR}/xcframework-headers"
ANDROID_JNILIBS_OUT="${MOBILE_ROOT}/modules/waylode-crypto/android/src/main/jniLibs"
ANDROID_KOTLIN_OUT="${MOBILE_ROOT}/modules/waylode-crypto/android/src/main/java"
JSI_CPP_OUT="${MOBILE_ROOT}/modules/waylode-crypto/cpp/generated"
JSI_TS_OUT="${MOBILE_ROOT}/modules/waylode-crypto/src/generated"
UBRN_CONFIG="${MOBILE_ROOT}/modules/waylode-crypto/ubrn.config.yaml"

JSI_FORBIDDEN_SYMBOLS=(
  "sign_relay_request"
  "open_preview"
  "seal_preview"
  "tunnel_initiator_new"
  "tunnel_responder_accept"
  "tunnel_handshake_complete"
  "verify_approval_decision"
  "verify_steering_confirm"
  "derive_ed25519_public"
  "derive_x25519_public"
  "build_approval_signing_bytes"
  "build_steering_signing_bytes"
)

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

print_toolchain_inventory() {
  echo "=== Waylode Rust FFI Toolchain Inventory ==="
  echo "Repo root:        ${REPO_ROOT}"
  echo "Crate manifest:   ${CRATE_MANIFEST}"
  echo "Cargo:            $(cargo --version 2>/dev/null || echo 'missing')"
  echo "Xcodebuild:       $(xcodebuild -version 2>/dev/null | head -n 1 || echo 'missing')"
  echo "uniffi-bindgen:   $(command -v uniffi-bindgen 2>/dev/null || echo 'via cargo --features uniffi-cli')"
  echo "ubrn (JSI):       $(command -v uniffi-bindgen-react-native 2>/dev/null || command -v ubrn 2>/dev/null || echo 'not installed')"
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

run_uniffi_bindgen() {
  if command -v uniffi-bindgen >/dev/null 2>&1; then
    (cd "${CRATE_DIR}" && uniffi-bindgen "$@")
  else
    (cd "${CRATE_DIR}" && cargo run --locked --features uniffi-cli --bin uniffi-bindgen -- "$@")
  fi
}

verify_jsi_symbol_partition() {
  local jsi_lib="$1"
  if ! command -v nm >/dev/null 2>&1; then
    echo "Warning: nm not found; skipping binary symbol partition audit." >&2
    return 0
  fi

  local syms
  syms="$(nm -g "${jsi_lib}" 2>/dev/null || true)"
  if ! grep -q "uniffi_waylode_protocol_fn_func_hash_canonical" <<< "${syms}"; then
    echo "SECURITY/BUILD FAILURE: JSI library missing expected uniffi_waylode_protocol_fn_func_hash_canonical symbol." >&2
    exit 1
  fi
  if ! grep -q "uniffi_waylode_protocol_fn_func_tunnel_encrypt" <<< "${syms}"; then
    echo "SECURITY/BUILD FAILURE: JSI library missing expected uniffi_waylode_protocol_fn_func_tunnel_encrypt symbol." >&2
    exit 1
  fi

  for forbidden in "${JSI_FORBIDDEN_SYMBOLS[@]}"; do
    if grep -q "uniffi_waylode_protocol_fn_func_${forbidden}" <<< "${syms}"; then
      echo "SECURITY VIOLATION (Opus M2): Key-bearing symbol '${forbidden}' leaked into JSI-only library!" >&2
      exit 1
    fi
  done
  echo "Verified JSI-only symbol partition: zero key-bearing functions exported."
}

generate_jsi_bindings() {
  echo "=== Generating C++/JSI TurboModule bindings via uniffi-bindgen-react-native ==="
  local ubrn_bin=""
  if command -v uniffi-bindgen-react-native >/dev/null 2>&1; then
    ubrn_bin="uniffi-bindgen-react-native"
  elif command -v ubrn >/dev/null 2>&1; then
    ubrn_bin="ubrn"
  else
    echo "ERROR: uniffi-bindgen-react-native (ubrn) is required to generate JSI TurboModule bindings." >&2
    echo "Install with: cargo install uniffi-bindgen-react-native (or npm i -D uniffi-bindgen-react-native)." >&2
    exit 1
  fi

  local jsi_target_dir="${TARGET_DIR}/jsi-metadata"
  cargo build --manifest-path "${CRATE_MANIFEST}" --lib --locked \
    --no-default-features --features jsi-ffi \
    --target-dir "${jsi_target_dir}" \
    ${CARGO_PROFILE_ARGS[@]+"${CARGO_PROFILE_ARGS[@]}"}

  local jsi_out_dir="${jsi_target_dir}/${PROFILE}"
  local jsi_lib=""
  if [[ -f "${jsi_out_dir}/libwaylode_protocol.dylib" ]]; then
    jsi_lib="${jsi_out_dir}/libwaylode_protocol.dylib"
  elif [[ -f "${jsi_out_dir}/libwaylode_protocol.so" ]]; then
    jsi_lib="${jsi_out_dir}/libwaylode_protocol.so"
  else
    echo "ERROR: Expected JSI-only cdylib in ${jsi_out_dir}" >&2
    exit 1
  fi

  verify_jsi_symbol_partition "${jsi_lib}"

  rm -rf "${JSI_CPP_OUT}" "${JSI_TS_OUT}"
  mkdir -p "${JSI_CPP_OUT}" "${JSI_TS_OUT}"

  "${ubrn_bin}" generate jsi bindings \
    --library \
    --ts-dir "${JSI_TS_OUT}" \
    --cpp-dir "${JSI_CPP_OUT}" \
    --config "${UBRN_CONFIG}" \
    "${jsi_lib}"

  # Fail closed if any key-bearing symbol appears in generated JSI TypeScript surface.
  for forbidden in "${JSI_FORBIDDEN_SYMBOLS[@]}"; do
    if grep -rn "${forbidden}" "${JSI_TS_OUT}" >/dev/null 2>&1; then
      echo "SECURITY VIOLATION (Opus M2): Key-bearing symbol '${forbidden}' found in generated JSI TS bindings!" >&2
      exit 1
    fi
  done
  echo "Generated JSI C++ and TypeScript bindings cleanly (zero key-bearing exports)."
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
    echo "Expected both staticlib (.a) and cdylib (.dylib/.so) in ${out_dir}" >&2
    exit 1
  fi

  echo "Built host artifacts:"
  ls -lh "${static_lib}" "${dyn_lib}"

  # Verify JSI-only feature build excludes key-bearing symbols.
  local jsi_target_dir="${TARGET_DIR}/jsi-metadata"
  cargo build --manifest-path "${CRATE_MANIFEST}" --lib --locked \
    --no-default-features --features jsi-ffi \
    --target-dir "${jsi_target_dir}" \
    ${CARGO_PROFILE_ARGS[@]+"${CARGO_PROFILE_ARGS[@]}"}
  local jsi_dyn=""
  if [[ -f "${jsi_target_dir}/${PROFILE}/libwaylode_protocol.dylib" ]]; then
    jsi_dyn="${jsi_target_dir}/${PROFILE}/libwaylode_protocol.dylib"
  else
    jsi_dyn="${jsi_target_dir}/${PROFILE}/libwaylode_protocol.so"
  fi
  verify_jsi_symbol_partition "${jsi_dyn}"

  # Verify Swift & Kotlin UniFFI binding generation succeeds on host.
  local host_stage="${TARGET_DIR}/uniffi-host-check"
  rm -rf "${host_stage}"
  mkdir -p "${host_stage}/swift" "${host_stage}/kotlin"
  run_uniffi_bindgen generate --library "${dyn_lib}" --language swift --out-dir "${host_stage}/swift" --no-format
  run_uniffi_bindgen generate --library "${dyn_lib}" --language kotlin --out-dir "${host_stage}/kotlin" --no-format
  if [[ ! -f "${host_stage}/swift/waylode_protocol.swift" || ! -f "${host_stage}/kotlin/uniffi/waylode_protocol/waylode_protocol.kt" ]]; then
    echo "ERROR: UniFFI Swift/Kotlin binding generation failed on host." >&2
    exit 1
  fi
  echo "Verified UniFFI Swift & Kotlin host bindgen output in ${host_stage}."
}

prepare_ios_headers() {
  local sample_lib="$1"
  rm -rf "${IOS_HEADERS_STAGE}" "${IOS_GENERATED_SWIFT_DIR}"
  mkdir -p "${IOS_HEADERS_STAGE}" "${IOS_GENERATED_SWIFT_DIR}"

  echo "Generating Swift UniFFI bindings and C headers via uniffi-bindgen..."
  run_uniffi_bindgen generate \
    --library "${sample_lib}" \
    --language swift \
    --out-dir "${IOS_HEADERS_STAGE}" \
    --no-format

  if [[ ! -f "${IOS_HEADERS_STAGE}/waylode_protocol.swift" || ! -f "${IOS_HEADERS_STAGE}/waylode_protocolFFI.h" || ! -f "${IOS_HEADERS_STAGE}/waylode_protocolFFI.modulemap" ]]; then
    echo "ERROR: uniffi-bindgen did not emit required Swift/C header files in ${IOS_HEADERS_STAGE}." >&2
    exit 1
  fi

  mv "${IOS_HEADERS_STAGE}/waylode_protocol.swift" "${IOS_GENERATED_SWIFT_DIR}/waylode_protocol.swift"
  mv "${IOS_HEADERS_STAGE}/waylode_protocolFFI.modulemap" "${IOS_HEADERS_STAGE}/module.modulemap"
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

  prepare_ios_headers "${ios_device_lib}"

  xcframework_args+=(
    -library "${ios_device_lib}" -headers "${IOS_HEADERS_STAGE}"
    -library "${ios_sim_lib}" -headers "${IOS_HEADERS_STAGE}"
  )

  mkdir -p "${IOS_FRAMEWORKS_DIR}"
  rm -rf "${IOS_XCFRAMEWORK_OUT}"
  xcodebuild -create-xcframework "${xcframework_args[@]}" -output "${IOS_XCFRAMEWORK_OUT}"
  echo "Built iOS XCFramework: ${IOS_XCFRAMEWORK_OUT}"

  # Generate JSI TurboModule bindings for the React Native app (NEVER linked into NSE).
  generate_jsi_bindings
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

  echo "Generating Kotlin UniFFI bindings via uniffi-bindgen..."
  local sample_so="${ANDROID_JNILIBS_OUT}/arm64-v8a/libwaylode_protocol.so"
  if [[ ! -f "${sample_so}" ]]; then
    echo "ERROR: Expected ${sample_so} after cargo-ndk build." >&2
    exit 1
  fi
  run_uniffi_bindgen generate \
    --library "${sample_so}" \
    --language kotlin \
    --out-dir "${ANDROID_KOTLIN_OUT}" \
    --no-format

  if [[ ! -f "${ANDROID_KOTLIN_OUT}/uniffi/waylode_protocol/waylode_protocol.kt" ]]; then
    echo "ERROR: Kotlin UniFFI bindings were not generated." >&2
    exit 1
  fi

  echo "Built Android jniLibs in: ${ANDROID_JNILIBS_OUT}"
  find "${ANDROID_JNILIBS_OUT}" -name 'libwaylode_protocol.so' -exec ls -lh {} +

  # Generate JSI TurboModule bindings for React Native New Architecture.
  generate_jsi_bindings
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
