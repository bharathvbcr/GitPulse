#!/usr/bin/env bash
set -euo pipefail

# Waylode desktop installer for macOS and Linux.
# Downloads the published GitHub Release asset and verifies its SHA-256 digest
# against Waylode_<version>_SHA256SUMS.txt before installing.
#
# Signing notice:
#   - macOS beta builds are currently ad-hoc signed (not Developer ID notarized).
#   - Linux desktop builds are CI-built and have not been hand-tested; betas ship
#     .deb and .AppImage only (.rpm ships on stable vX.Y.Z releases).

REPO="bharathvbcr/GitPulse"
DEFAULT_VERSION="0.2.0-beta.2"
VERSION="${WAYLODE_VERSION:-$DEFAULT_VERSION}"
TARGET_OS=""
TARGET_ARCH=""
FORMAT=""
DRY_RUN=0

usage() {
  cat <<EOF
Usage: install.sh [OPTIONS]

Download and verify a published Waylode desktop release asset against
Waylode_<version>_SHA256SUMS.txt.

Options:
  --version <ver>     Release version without leading 'v' (default: ${DEFAULT_VERSION})
  --os <macos|linux>  Override detected OS
  --arch <x64|arm64>  Override detected architecture
  --format <fmt>      Asset format: dmg (macOS), deb|appimage|rpm (Linux)
  --dry-run           Print resolved asset and checksum URLs without downloading
  -h, --help          Show this help message and exit
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --version)
      [ $# -ge 2 ] || { echo "Error: --version requires a value" >&2; exit 2; }
      VERSION="${2#v}"
      shift 2
      ;;
    --os)
      [ $# -ge 2 ] || { echo "Error: --os requires a value" >&2; exit 2; }
      TARGET_OS="$2"
      shift 2
      ;;
    --arch)
      [ $# -ge 2 ] || { echo "Error: --arch requires a value" >&2; exit 2; }
      TARGET_ARCH="$2"
      shift 2
      ;;
    --format)
      [ $# -ge 2 ] || { echo "Error: --format requires a value" >&2; exit 2; }
      FORMAT="$2"
      shift 2
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Error: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

detect_os() {
  case "$(uname -s)" in
    Darwin) echo "macos" ;;
    Linux) echo "linux" ;;
    *)
      echo "Error: unsupported OS '$(uname -s)'. Use distribution/install.ps1 on Windows." >&2
      exit 1
      ;;
  esac
}

detect_arch() {
  case "$(uname -m)" in
    x86_64|amd64) echo "x64" ;;
    arm64|aarch64) echo "arm64" ;;
    *)
      echo "Error: unsupported architecture '$(uname -m)'." >&2
      exit 1
      ;;
  esac
}

OS="${TARGET_OS:-$(detect_os)}"
ARCH="${TARGET_ARCH:-$(detect_arch)}"

case "$OS" in
  macos)
    FORMAT="${FORMAT:-dmg}"
    if [ "$FORMAT" != "dmg" ]; then
      echo "Error: unsupported macOS format '$FORMAT' (expected 'dmg')." >&2
      exit 2
    fi
    ASSET_NAME="Waylode_${VERSION}_universal.dmg"
    ;;
  linux)
    if [ -z "$FORMAT" ]; then
      if command -v dpkg >/dev/null 2>&1; then
        FORMAT="deb"
      else
        FORMAT="appimage"
      fi
    fi
    case "$FORMAT" in
      deb)
        case "$ARCH" in
          x64) ASSET_NAME="Waylode_${VERSION}_amd64.deb" ;;
          arm64) ASSET_NAME="Waylode_${VERSION}_arm64.deb" ;;
          *) echo "Error: unsupported arch '$ARCH' for deb" >&2; exit 2 ;;
        esac
        ;;
      appimage)
        case "$ARCH" in
          x64) ASSET_NAME="Waylode_${VERSION}_amd64.AppImage" ;;
          arm64) ASSET_NAME="Waylode_${VERSION}_aarch64.AppImage" ;;
          *) echo "Error: unsupported arch '$ARCH' for appimage" >&2; exit 2 ;;
        esac
        ;;
      rpm)
        case "$VERSION" in
          *-beta.*)
            echo "Error: RPM packages are not published for beta releases (${VERSION}); use --format deb or --format appimage." >&2
            exit 2
            ;;
        esac
        case "$ARCH" in
          x64) ASSET_NAME="Waylode-${VERSION}-1.x86_64.rpm" ;;
          arm64) ASSET_NAME="Waylode-${VERSION}-1.aarch64.rpm" ;;
          *) echo "Error: unsupported arch '$ARCH' for rpm" >&2; exit 2 ;;
        esac
        ;;
      *)
        echo "Error: unsupported Linux format '$FORMAT' (expected deb, appimage, or rpm)." >&2
        exit 2
        ;;
    esac
    ;;
  *)
    echo "Error: unsupported OS '$OS' (expected macos or linux)." >&2
    exit 2
    ;;
esac

TAG="v${VERSION}"
BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"
CHECKSUMS_NAME="Waylode_${VERSION}_SHA256SUMS.txt"
ASSET_URL="${BASE_URL}/${ASSET_NAME}"
CHECKSUMS_URL="${BASE_URL}/${CHECKSUMS_NAME}"

if [ "$DRY_RUN" -eq 1 ]; then
  echo "VERSION=${VERSION}"
  echo "OS=${OS}"
  echo "ARCH=${ARCH}"
  echo "FORMAT=${FORMAT}"
  echo "ASSET_NAME=${ASSET_NAME}"
  echo "ASSET_URL=${ASSET_URL}"
  echo "CHECKSUMS_NAME=${CHECKSUMS_NAME}"
  echo "CHECKSUMS_URL=${CHECKSUMS_URL}"
  exit 0
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

echo "Downloading ${CHECKSUMS_NAME}..."
curl -fsSL "$CHECKSUMS_URL" -o "${TMP_DIR}/${CHECKSUMS_NAME}"

echo "Downloading ${ASSET_NAME}..."
curl -fsSL "$ASSET_URL" -o "${TMP_DIR}/${ASSET_NAME}"

echo "Verifying SHA-256 digest against ${CHECKSUMS_NAME}..."
EXPECTED_HASH="$(awk -v name="$ASSET_NAME" '$2 == name { print $1 }' "${TMP_DIR}/${CHECKSUMS_NAME}")"
if [ -z "$EXPECTED_HASH" ]; then
  echo "Error: ${ASSET_NAME} not found in ${CHECKSUMS_NAME}" >&2
  exit 1
fi

if command -v sha256sum >/dev/null 2>&1; then
  ACTUAL_HASH="$(sha256sum "${TMP_DIR}/${ASSET_NAME}" | awk '{ print $1 }')"
elif command -v shasum >/dev/null 2>&1; then
  ACTUAL_HASH="$(shasum -a 256 "${TMP_DIR}/${ASSET_NAME}" | awk '{ print $1 }')"
else
  echo "Error: neither sha256sum nor shasum is available to verify downloads." >&2
  exit 1
fi

if [ "$ACTUAL_HASH" != "$EXPECTED_HASH" ]; then
  echo "Error: SHA-256 mismatch for ${ASSET_NAME} (expected ${EXPECTED_HASH}, got ${ACTUAL_HASH})." >&2
  exit 1
fi

DEST_DIR="${WAYLODE_DOWNLOAD_DIR:-$PWD}"
mkdir -p "$DEST_DIR"
cp "${TMP_DIR}/${ASSET_NAME}" "${DEST_DIR}/${ASSET_NAME}"
echo "Verified and saved ${DEST_DIR}/${ASSET_NAME}."

if [ "$OS" = "macos" ]; then
  echo "Note: Beta macOS builds are ad-hoc signed. Open ${ASSET_NAME}, drag Waylode.app to /Applications,"
  echo "and if Gatekeeper prompts after verification, use Privacy & Security -> Open Anyway."
elif [ "$FORMAT" = "appimage" ]; then
  chmod +x "${DEST_DIR}/${ASSET_NAME}"
  echo "Run: ${DEST_DIR}/${ASSET_NAME}"
elif [ "$FORMAT" = "deb" ]; then
  echo "Install with: sudo apt install '${DEST_DIR}/${ASSET_NAME}'"
elif [ "$FORMAT" = "rpm" ]; then
  echo "Install with: sudo dnf install '${DEST_DIR}/${ASSET_NAME}'"
fi
