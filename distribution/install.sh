#!/bin/sh
# Waylode POSIX installer — pure POSIX sh + awk, zero jq, strict SHA-256 verification.
#
# Security posture:
# - HTTPS-only with TLS 1.2+ and HTTPS-only redirects (`curl --proto '=https'`).
# - Verifies SHA-256 against `Waylode_<version>_SHA256SUMS.txt`; fails closed if
#   verification fails or no SHA-256 tool is installed.
# - On macOS, verifies the extracted `Waylode.app` code signature with `codesign`
#   unless `--allow-unsigned-beta` is explicitly passed on a `-beta.` build.
# - Never invokes sudo, never modifies ~/.ssh, and never mutates shell rc files.
set -eu

REPO="${WAYLODE_REPO:-bharathvbcr/GitPulse}"
VERSION="v0.2.0-beta.2"
PREFIX="${WAYLODE_PREFIX:-$HOME/.local}"
DRY_RUN=0
ALLOW_UNSIGNED_BETA=0

usage() {
  cat <<'EOF'
Waylode installer (POSIX sh, zero jq, SHA-256 verified)

Usage:
  install.sh [--version vX.Y.Z] [--prefix DIR] [--allow-unsigned-beta] [--dry-run] [--help]

Options:
  --version              Explicit release tag (default: v0.2.0-beta.2)
  --prefix               Install prefix; binaries land in <prefix>/bin (default: ~/.local)
  --allow-unsigned-beta  Allow skipping macOS codesign verification on -beta. prereleases only
  --dry-run              Print resolved URLs and verification steps without downloading
  --help                 Show this help message
EOF
}

die() {
  printf 'waylode install error: %s\n' "$*" >&2
  exit 1
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --version)
      [ "$#" -ge 2 ] || die "--version requires a value"
      VERSION="$2"
      shift 2
      ;;
    --prefix)
      [ "$#" -ge 2 ] || die "--prefix requires a value"
      PREFIX="$2"
      shift 2
      ;;
    --allow-unsigned-beta)
      ALLOW_UNSIGNED_BETA=1
      shift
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
      die "unknown option: $1"
      ;;
  esac
done

# Validate repo slug to prevent path or URL injection.
case "$REPO" in
  */*/*|/*|*/|*..*|""|*[!A-Za-z0-9._/-]*)
    die "WAYLODE_REPO must be in owner/repo format (got '$REPO')"
    ;;
  */*) ;;
  *)
    die "WAYLODE_REPO must be in owner/repo format (got '$REPO')"
    ;;
esac

# Validate version tag to prevent path or URL injection.
case "$VERSION" in
  v[0-9]*.[0-9]*.[0-9]*) ;;
  *) die "version must look like vMAJOR.MINOR.PATCH (got '$VERSION')" ;;
esac
case "$VERSION" in
  */*|*\\*|*..*|*" "*|*"	"*)
    die "version contains disallowed characters: '$VERSION'"
    ;;
esac

CLEAN_VERSION="${VERSION#v}"
OS="$(uname -s)"
ARCH="$(uname -m)"

case "$OS" in
  Darwin)
    case "$ARCH" in
      arm64|aarch64) TARGET="aarch64-apple-darwin" ;;
      x86_64|amd64)  TARGET="x86_64-apple-darwin" ;;
      *) die "unsupported macOS architecture: $ARCH" ;;
    esac
    ASSET_NAME="Waylode_${CLEAN_VERSION}_universal.app.tar.gz"
    ;;
  Linux)
    case "$ARCH" in
      x86_64|amd64)
        TARGET="x86_64-unknown-linux-gnu"
        ASSET_NAME="Waylode_${CLEAN_VERSION}_amd64.AppImage"
        ;;
      arm64|aarch64)
        TARGET="aarch64-unknown-linux-gnu"
        ASSET_NAME="Waylode_${CLEAN_VERSION}_aarch64.AppImage"
        ;;
      *) die "unsupported Linux architecture: $ARCH" ;;
    esac
    ;;
  *)
    die "unsupported OS '$OS'; on Windows use distribution/install.ps1 or winget install vbcr.Waylode"
    ;;
esac

command -v curl >/dev/null 2>&1 || die "curl is required"
command -v awk >/dev/null 2>&1 || die "awk is required"

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print tolower($1)}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print tolower($1)}'
  else
    die "neither sha256sum nor shasum is installed; refusing unverified download"
  fi
}

SUMS_NAME="Waylode_${CLEAN_VERSION}_SHA256SUMS.txt"
BASE_URL="https://github.com/${REPO}/releases/download/${VERSION}"
ASSET_URL="${BASE_URL}/${ASSET_NAME}"
SUMS_URL="${BASE_URL}/${SUMS_NAME}"
BIN_DIR="${PREFIX}/bin"

case "$ASSET_URL" in
  https://*) ;;
  *) die "refusing non-HTTPS asset URL: $ASSET_URL" ;;
esac
case "$SUMS_URL" in
  https://*) ;;
  *) die "refusing non-HTTPS checksums URL: $SUMS_URL" ;;
esac

if [ "$DRY_RUN" -eq 1 ]; then
  printf 'version:   %s\n' "$VERSION"
  printf 'target:    %s\n' "$TARGET"
  printf 'asset_url: %s\n' "$ASSET_URL"
  printf 'sums_url:  %s\n' "$SUMS_URL"
  printf 'bin_dir:   %s\n' "$BIN_DIR"
  exit 0
fi

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/waylode-install.XXXXXX")"
cleanup() {
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT INT TERM

ARCHIVE_PATH="${TMP_DIR}/${ASSET_NAME}"
SUMS_PATH="${TMP_DIR}/${SUMS_NAME}"

printf 'Downloading %s and %s...\n' "$SUMS_NAME" "$ASSET_NAME"
curl -fsSL --proto '=https' --tlsv1.2 --proto-redir '=https' -o "$SUMS_PATH" "$SUMS_URL" \
  || die "failed to download ${SUMS_NAME} from $SUMS_URL"
curl -fsSL --proto '=https' --tlsv1.2 --proto-redir '=https' -o "$ARCHIVE_PATH" "$ASSET_URL" \
  || die "failed to download asset from $ASSET_URL"

EXPECTED_SHA="$(awk -v name="$ASSET_NAME" '
  {
    file = $2
    sub(/^\*/, "", file)
    if (file == name) {
      print tolower($1)
      exit
    }
  }
' "$SUMS_PATH")"

[ -n "$EXPECTED_SHA" ] || die "${SUMS_NAME} did not contain an entry for $ASSET_NAME"
case "$EXPECTED_SHA" in
  *[!0-9a-f]*) die "malformed SHA-256 entry in ${SUMS_NAME}" ;;
esac
[ "${#EXPECTED_SHA}" -eq 64 ] || die "SHA-256 entry is not 64 hex chars"

ACTUAL_SHA="$(sha256_file "$ARCHIVE_PATH")"
if [ "$ACTUAL_SHA" != "$EXPECTED_SHA" ]; then
  die "SHA-256 mismatch for $ASSET_NAME (expected $EXPECTED_SHA, got $ACTUAL_SHA)"
fi
printf 'SHA-256 verified: %s\n' "$ACTUAL_SHA"

mkdir -p "$BIN_DIR"

case "$OS" in
  Darwin)
    EXTRACT_DIR="${TMP_DIR}/extract"
    mkdir -p "$EXTRACT_DIR"
    tar -xzf "$ARCHIVE_PATH" -C "$EXTRACT_DIR"
    APP_SRC="${EXTRACT_DIR}/Waylode.app"
    [ -d "$APP_SRC" ] || die "archive did not contain Waylode.app"
    if ! codesign --verify --deep --strict "$APP_SRC" >/dev/null 2>&1; then
      case "$CLEAN_VERSION" in
        *-beta.*)
          if [ "$ALLOW_UNSIGNED_BETA" -eq 1 ]; then
            printf 'Warning: codesign verification failed; continuing for -beta. build because --allow-unsigned-beta was passed.\n' >&2
          else
            die "codesign verification failed for Waylode.app; pass --allow-unsigned-beta for unsigned -beta. builds only"
          fi
          ;;
        *)
          die "codesign verification failed for Waylode.app; refusing to install"
          ;;
      esac
    fi
    APPS_DIR="${HOME}/Applications"
    mkdir -p "$APPS_DIR"
    rm -rf "${APPS_DIR}/Waylode.app"
    mv "$APP_SRC" "${APPS_DIR}/Waylode.app"
    for helper in waylode-mcp waylode-hook waylode-ptyd; do
      if [ -x "${APPS_DIR}/Waylode.app/Contents/MacOS/${helper}" ]; then
        ln -sf "${APPS_DIR}/Waylode.app/Contents/MacOS/${helper}" "${BIN_DIR}/${helper}"
      fi
    done
    printf 'Installed Waylode %s to %s/Waylode.app\n' "$VERSION" "$APPS_DIR"
    ;;
  Linux)
    DEST="${BIN_DIR}/waylode.AppImage"
    cp "$ARCHIVE_PATH" "$DEST"
    chmod 0755 "$DEST"
    ln -sf "$DEST" "${BIN_DIR}/waylode"
    printf 'Installed Waylode %s to %s\n' "$VERSION" "$DEST"
    ;;
esac
