#!/usr/bin/env bash
set -euo pipefail

# Build Rust FFI native libraries (`src-tauri/crates/waylode-protocol`) for Waylode Mobile:
#   - host:    macOS/Linux host `staticlib` + `cdylib` verification build + Swift & Kotlin UniFFI bindings
#   - ios:     `WaylodeProtocol.xcframework` (exporting the `WaylodeProtocol` Swift module)
#              -> modules/waylode-crypto/ios/Frameworks/
#   - android: `libwaylode_protocol.so` (arm64-v8a, armeabi-v7a, x86_64) via `cargo ndk`
#              -> modules/waylode-crypto/android/src/main/jniLibs/
#              + UniFFI Kotlin bindings -> modules/waylode-crypto/android/src/main/generated/java/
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

HOST_BINDINGS_OUT="${TARGET_DIR}/uniffi-bindings"
HOST_SWIFT_BINDINGS_OUT="${HOST_BINDINGS_OUT}/swift"
HOST_KOTLIN_BINDINGS_OUT="${HOST_BINDINGS_OUT}/kotlin"

IOS_FRAMEWORKS_DIR="${MOBILE_ROOT}/modules/waylode-crypto/ios/Frameworks"
IOS_XCFRAMEWORK_OUT="${IOS_FRAMEWORKS_DIR}/WaylodeProtocol.xcframework"
IOS_STAGE_DIR="${TARGET_DIR}/xcframework-stage"
ANDROID_JNILIBS_OUT="${MOBILE_ROOT}/modules/waylode-crypto/android/src/main/jniLibs"
ANDROID_KOTLIN_OUT="${MOBILE_ROOT}/modules/waylode-crypto/android/src/main/generated/java"

PLATFORM="all"
PROFILE="release"
CHECK_ONLY=0
UNIFFI_BINDGEN_BIN=""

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
  grep -qx "${target}" < <(rustup target list --installed)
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

ensure_uniffi_bindgen() {
  if [[ -n "${UNIFFI_BINDGEN_BIN}" && -x "${UNIFFI_BINDGEN_BIN}" ]]; then
    return 0
  fi

  echo "=== Building pinned workspace uniffi-bindgen CLI ==="
  cargo build \
    --manifest-path "${CRATE_MANIFEST}" \
    --features uniffi-cli \
    --bin uniffi-bindgen \
    --locked

  UNIFFI_BINDGEN_BIN="${TARGET_DIR}/debug/uniffi-bindgen"
  if [[ ! -x "${UNIFFI_BINDGEN_BIN}" ]]; then
    echo "Failed to locate built workspace uniffi-bindgen binary at ${UNIFFI_BINDGEN_BIN}" >&2
    exit 1
  fi
}

verify_swift_bindings() {
  local out_dir="$1"
  local swift_file="${out_dir}/WaylodeProtocol.swift"
  local header_file="${out_dir}/WaylodeProtocolFFI.h"
  local modulemap_file="${out_dir}/WaylodeProtocolFFI.modulemap"

  for f in "${swift_file}" "${header_file}" "${modulemap_file}"; do
    if [[ ! -s "${f}" ]]; then
      echo "Missing or empty generated Swift UniFFI artifact: ${f}" >&2
      exit 1
    fi
  done

  for sym in \
    "public func hashCanonical(" \
    "public func renderCanonicalToolInput(" \
    "public func buildApprovalSigningBytes(" \
    "public func verifyApprovalDecision(" \
    "public func signRelayRequest(" \
    "public func sealPreview(" \
    "public func openPreview(" \
    "public func deriveEd25519Public(" \
    "public func deriveX25519Public(" \
    "public func tunnelInitiatorNew(" \
    "public func tunnelEncrypt(" \
    "public func tunnelDecrypt(" \
    "public struct RelayAuthHeaders" \
    "public enum ApprovalDecisionKind" \
    "public enum ProtocolError"; do
    if ! grep -Fq "${sym}" "${swift_file}"; then
      echo "Generated Swift bindings missing expected symbol '${sym}' in ${swift_file}" >&2
      exit 1
    fi
  done
}

verify_kotlin_bindings() {
  local out_dir="$1"
  local kotlin_file="${out_dir}/com/gitpulse/protocol/waylode_protocol.kt"

  if [[ ! -s "${kotlin_file}" ]]; then
    echo "Missing or empty generated Kotlin UniFFI artifact: ${kotlin_file}" >&2
    exit 1
  fi

  for sym in \
    "fun \`hashCanonical\`(" \
    "fun \`renderCanonicalToolInput\`(" \
    "fun \`buildApprovalSigningBytes\`(" \
    "fun \`verifyApprovalDecision\`(" \
    "fun \`signRelayRequest\`(" \
    "fun \`sealPreview\`(" \
    "fun \`openPreview\`(" \
    "fun \`deriveEd25519Public\`(" \
    "fun \`deriveX25519Public\`(" \
    "fun \`tunnelInitiatorNew\`(" \
    "fun \`tunnelEncrypt\`(" \
    "fun \`tunnelDecrypt\`(" \
    "data class RelayAuthHeaders" \
    "enum class ApprovalDecisionKind" \
    "sealed class ProtocolException"; do
    if ! grep -Fq "${sym}" "${kotlin_file}"; then
      echo "Generated Kotlin bindings missing expected symbol '${sym}' in ${kotlin_file}" >&2
      exit 1
    fi
  done
}

generate_swift_bindings() {
  local library_path="$1"
  local out_dir="$2"

  ensure_uniffi_bindgen
  rm -rf "${out_dir}"
  mkdir -p "${out_dir}"

  echo "Generating Swift UniFFI bindings from ${library_path}..."
  (
    cd "${CRATE_DIR}"
    "${UNIFFI_BINDGEN_BIN}" generate \
      --library "${library_path}" \
      --language swift \
      --config "${UNIFFI_CONFIG}" \
      --no-format \
      --out-dir "${out_dir}"
  )

  verify_swift_bindings "${out_dir}"
}

generate_kotlin_bindings() {
  local library_path="$1"
  local out_dir="$2"

  ensure_uniffi_bindgen
  rm -rf "${out_dir}"
  mkdir -p "${out_dir}"

  echo "Generating Kotlin UniFFI bindings from ${library_path}..."
  (
    cd "${CRATE_DIR}"
    "${UNIFFI_BINDGEN_BIN}" generate \
      --library "${library_path}" \
      --language kotlin \
      --config "${UNIFFI_CONFIG}" \
      --no-format \
      --out-dir "${out_dir}"
  )

  verify_kotlin_bindings "${out_dir}"
}

print_toolchain_inventory() {
  echo "=== Waylode Rust FFI Toolchain Inventory ==="
  echo "Repo root:        ${REPO_ROOT}"
  echo "Crate manifest:   ${CRATE_MANIFEST}"
  echo "UniFFI config:    ${UNIFFI_CONFIG}"
  echo "Cargo:            $(cargo --version 2>/dev/null || echo 'missing')"
  echo "Xcodebuild:       $(xcodebuild -version 2>/dev/null | head -n 1 || echo 'missing')"
  echo "uniffi-bindgen:   workspace binary (cargo --features uniffi-cli --bin uniffi-bindgen)"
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
  echo "=== Building waylode-protocol host staticlib + cdylib with UniFFI (${PROFILE}) ==="
  cargo build \
    --manifest-path "${CRATE_MANIFEST}" \
    --lib \
    --features uniffi \
    --locked \
    ${CARGO_PROFILE_ARGS[@]+"${CARGO_PROFILE_ARGS[@]}"}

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

  generate_swift_bindings "${dyn_lib}" "${HOST_SWIFT_BINDINGS_OUT}"
  generate_kotlin_bindings "${dyn_lib}" "${HOST_KOTLIN_BINDINGS_OUT}"

  echo "Built host artifacts and verified UniFFI bindings:"
  ls -lh "${static_lib}" "${dyn_lib}" \
    "${HOST_SWIFT_BINDINGS_OUT}/WaylodeProtocol.swift" \
    "${HOST_KOTLIN_BINDINGS_OUT}/com/gitpulse/protocol/waylode_protocol.kt"
}

package_ios_framework_slice() {
  local slice_name="$1"
  local sdk_name="$2"
  local rust_lib="$3"
  local swift_source="$4"
  local headers_dir="$5"
  shift 5
  local swift_targets=("$@")

  local sdk_path
  sdk_path="$(xcrun --sdk "${sdk_name}" --show-sdk-path)"
  local slice_dir="${IOS_STAGE_DIR}/${slice_name}"
  local fw_dir="${slice_dir}/WaylodeProtocol.framework"
  local swiftmodule_dir="${fw_dir}/Modules/WaylodeProtocol.swiftmodule"
  local obj_dir="${slice_dir}/obj"

  rm -rf "${slice_dir}"
  mkdir -p "${swiftmodule_dir}" "${obj_dir}"

  local arch_libs=()
  for triple in "${swift_targets[@]}"; do
    local arch="${triple%%-*}"
    local obj_file="${obj_dir}/WaylodeProtocol-${arch}.o"
    local module_name_prefix="${swiftmodule_dir}/${triple}"

    xcrun --sdk "${sdk_name}" swiftc \
      -parse-as-library \
      -enable-library-evolution \
      -emit-object \
      -emit-module \
      -emit-module-interface-path "${module_name_prefix}.swiftinterface" \
      -emit-module-path "${module_name_prefix}.swiftmodule" \
      -module-name WaylodeProtocol \
      -target "${triple}" \
      -sdk "${sdk_path}" \
      -I "${headers_dir}" \
      -Xcc "-fmodule-map-file=${headers_dir}/module.modulemap" \
      -O \
      -o "${obj_file}" \
      "${swift_source}"

    local thin_rust_lib="${rust_lib}"
    if [[ ${#swift_targets[@]} -gt 1 ]]; then
      thin_rust_lib="${obj_dir}/libwaylode_protocol-${arch}.a"
      lipo "${rust_lib}" -thin "${arch}" -output "${thin_rust_lib}"
    fi

    local arch_lib="${obj_dir}/WaylodeProtocol-${arch}.a"
    libtool -static -o "${arch_lib}" "${thin_rust_lib}" "${obj_file}"
    arch_libs+=("${arch_lib}")
  done

  if [[ ${#arch_libs[@]} -eq 1 ]]; then
    cp "${arch_libs[0]}" "${fw_dir}/WaylodeProtocol"
  else
    lipo -create "${arch_libs[@]}" -output "${fw_dir}/WaylodeProtocol"
  fi

  cat > "${fw_dir}/Info.plist" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleExecutable</key>
  <string>WaylodeProtocol</string>
  <key>CFBundleIdentifier</key>
  <string>com.gitpulse.mobile.WaylodeProtocol</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>WaylodeProtocol</string>
  <key>CFBundlePackageType</key>
  <string>FMWK</string>
  <key>CFBundleShortVersionString</key>
  <string>0.2.0</string>
  <key>CFBundleVersion</key>
  <string>1</string>
  <key>MinimumOSVersion</key>
  <string>16.4</string>
</dict>
</plist>
EOF
}

build_ios() {
  echo "=== Building iOS WaylodeProtocol.xcframework (${PROFILE}) ==="
  if ! command -v xcodebuild >/dev/null 2>&1; then
    echo "xcodebuild is required to build WaylodeProtocol.xcframework (macOS + Xcode)." >&2
    exit 1
  fi

  ensure_rust_targets aarch64-apple-ios aarch64-apple-ios-sim

  # iOS device slice (arm64)
  cargo build \
    --manifest-path "${CRATE_MANIFEST}" \
    --lib \
    --features uniffi \
    --locked \
    --target aarch64-apple-ios \
    ${CARGO_PROFILE_ARGS[@]+"${CARGO_PROFILE_ARGS[@]}"}
  local ios_device_lib="${TARGET_DIR}/aarch64-apple-ios/${PROFILE}/libwaylode_protocol.a"

  # iOS simulator slice (arm64, plus x86_64 universal lipo if installed)
  cargo build \
    --manifest-path "${CRATE_MANIFEST}" \
    --lib \
    --features uniffi \
    --locked \
    --target aarch64-apple-ios-sim \
    ${CARGO_PROFILE_ARGS[@]+"${CARGO_PROFILE_ARGS[@]}"}
  local ios_sim_arm64="${TARGET_DIR}/aarch64-apple-ios-sim/${PROFILE}/libwaylode_protocol.a"
  local ios_sim_lib="${ios_sim_arm64}"
  local sim_swift_targets=("arm64-apple-ios16.4-simulator")

  if has_rust_target x86_64-apple-ios; then
    cargo build \
      --manifest-path "${CRATE_MANIFEST}" \
      --lib \
      --features uniffi \
      --locked \
      --target x86_64-apple-ios \
      ${CARGO_PROFILE_ARGS[@]+"${CARGO_PROFILE_ARGS[@]}"}
    local ios_sim_x64="${TARGET_DIR}/x86_64-apple-ios/${PROFILE}/libwaylode_protocol.a"
    local ios_sim_fat_dir="${TARGET_DIR}/ios-sim-universal/${PROFILE}"
    mkdir -p "${ios_sim_fat_dir}"
    ios_sim_lib="${ios_sim_fat_dir}/libwaylode_protocol.a"
    lipo -create "${ios_sim_arm64}" "${ios_sim_x64}" -output "${ios_sim_lib}"
    sim_swift_targets+=("x86_64-apple-ios16.4-simulator")
  fi

  local swift_gen_dir="${IOS_STAGE_DIR}/generated"
  local ffi_headers_dir="${IOS_STAGE_DIR}/ffi-headers"
  generate_swift_bindings "${ios_device_lib}" "${swift_gen_dir}"

  rm -rf "${ffi_headers_dir}"
  mkdir -p "${ffi_headers_dir}"
  cp "${swift_gen_dir}/WaylodeProtocolFFI.h" "${ffi_headers_dir}/WaylodeProtocolFFI.h"
  cp "${swift_gen_dir}/WaylodeProtocolFFI.modulemap" "${ffi_headers_dir}/module.modulemap"

  package_ios_framework_slice \
    "ios-arm64" \
    "iphoneos" \
    "${ios_device_lib}" \
    "${swift_gen_dir}/WaylodeProtocol.swift" \
    "${ffi_headers_dir}" \
    "arm64-apple-ios16.4"

  package_ios_framework_slice \
    "ios-simulator" \
    "iphonesimulator" \
    "${ios_sim_lib}" \
    "${swift_gen_dir}/WaylodeProtocol.swift" \
    "${ffi_headers_dir}" \
    "${sim_swift_targets[@]}"

  mkdir -p "${IOS_FRAMEWORKS_DIR}"
  rm -rf "${IOS_XCFRAMEWORK_OUT}"
  xcodebuild -create-xcframework \
    -framework "${IOS_STAGE_DIR}/ios-arm64/WaylodeProtocol.framework" \
    -framework "${IOS_STAGE_DIR}/ios-simulator/WaylodeProtocol.framework" \
    -output "${IOS_XCFRAMEWORK_OUT}"
  echo "Built iOS XCFramework with WaylodeProtocol Swift module: ${IOS_XCFRAMEWORK_OUT}"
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
    latest_ndk="$(find "${ANDROID_HOME}/ndk" -mindepth 1 -maxdepth 1 -exec basename {} \; | sort -V | tail -n 1 || true)"
    if [[ -n "${latest_ndk}" ]]; then
      export ANDROID_NDK_HOME="${ANDROID_HOME}/ndk/${latest_ndk}"
    fi
  fi

  if [[ -z "${ANDROID_NDK_HOME:-}" || ! -d "${ANDROID_NDK_HOME}" ]]; then
    echo "ANDROID_NDK_HOME is not set (or no NDK found under ANDROID_HOME/ndk)." >&2
    exit 1
  fi

  mkdir -p "${ANDROID_JNILIBS_OUT}"
  cargo ndk \
    --manifest-path "${CRATE_MANIFEST}" \
    -t arm64-v8a \
    -t armeabi-v7a \
    -t x86_64 \
    -o "${ANDROID_JNILIBS_OUT}" \
    build --lib --features uniffi --locked ${CARGO_PROFILE_ARGS[@]+"${CARGO_PROFILE_ARGS[@]}"}

  local sample_so="${ANDROID_JNILIBS_OUT}/arm64-v8a/libwaylode_protocol.so"
  if [[ ! -f "${sample_so}" ]]; then
    echo "Expected ${sample_so} after cargo-ndk build" >&2
    exit 1
  fi

  generate_kotlin_bindings "${sample_so}" "${ANDROID_KOTLIN_OUT}"

  echo "Built Android jniLibs in: ${ANDROID_JNILIBS_OUT}"
  echo "Generated Kotlin UniFFI bindings in: ${ANDROID_KOTLIN_OUT}"
  find "${ANDROID_JNILIBS_OUT}" -name 'libwaylode_protocol.so' -exec ls -lh {} +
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
