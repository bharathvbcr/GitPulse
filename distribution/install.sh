#!/bin/sh
# Waylode POSIX installer — pure POSIX sh + awk, zero jq, strict SHA-256 verification.
#
# Security posture:
# - HTTPS-only with TLS 1.2+ and HTTPS-only redirects (`curl --proto '=https'`).
# - Verifies the checksum manifest's keyless Sigstore bundle (via `cosign verify-blob`
#   or `gh attestation verify`) pinned to GitHub OIDC and the release workflow identity
#   before trusting any SHA-256 hash; fails closed unless `--allow-unverified-checksums`
#   is explicitly passed when neither verifier is installed.
# - Refuses installation if SHA-256 checksum verification fails or no SHA-256 tool exists.
# - Never invokes sudo, never modifies ~/.ssh, and never mutates shell rc files.
set -eu

REPO="${WAYLODE_REPO:-bharathvbcr/GitPulse}"
CHANNEL="stable"
VERSION="v0.2.0-beta.2"
PREFIX="${WAYLODE_PREFIX:-$HOME/.local}"
DRY_RUN=0
ALLOW_UNVERIFIED_CHECKSUMS=0

usage() {
  cat <<'EOF'
Waylode installer (POSIX sh, zero jq, Sigstore + SHA-256 verified)

Usage:
  install.sh [--channel stable|preview] [--version vX.Y.Z] [--prefix DIR] [--allow-unverified-checksums] [--dry-run] [--help]

Options:
  --channel                    Release channel: stable (default) or preview
  --version                    Explicit release tag (default: v0.2.0-beta.2)
  --prefix                     Install prefix; binaries land in <prefix>/bin (default: ~/.local)
  --allow-unverified-checksums Allow falling back to SHA-256 only when neither cosign nor gh is installed
  --dry-run                    Print resolved URLs and verification steps without downloading
  --help                       Show this help message
EOF
}

die() {
  printf 'waylode install error: %s\n' "$*" >&2
  exit 1
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --channel)
      [ "$#" -ge 2 ] || die "--channel requires a value"
      CHANNEL="$2"
      shift 2
      ;;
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
    --allow-unverified-checksums)
      ALLOW_UNVERIFIED_CHECKSUMS=1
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

case "$CHANNEL" in
  stable|preview) ;;
  *) die "unsupported channel '$CHANNEL' (expected stable or preview)" ;;
esac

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

# Termux / Android notice (no desktop GUI runtime on Termux).
if [ -n "${TERMUX_VERSION:-}" ] || [ -d "/data/data/com.termux/files/usr" ]; then
  cat <<'EOF' >&2
Notice: Termux environment detected.
Waylode's desktop app requires macOS, Linux desktop (GTK/WebKitGTK), or Windows.
On Termux/Android, use `wl tui` over SSH or the Waylode mobile companion over GPTF v1.
EOF
  exit 1
fi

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
BUNDLE_NAME="${SUMS_NAME}.sigstore.json"
BASE_URL="https://github.com/${REPO}/releases/download/${VERSION}"
ASSET_URL="${BASE_URL}/${ASSET_NAME}"
SUMS_URL="${BASE_URL}/${SUMS_NAME}"
BUNDLE_URL="${BASE_URL}/${BUNDLE_NAME}"
OIDC_ISSUER="https://token.actions.githubusercontent.com"
WORKFLOW_PATH="${REPO}/.github/workflows/release.yml"
WORKFLOW_URI="https://github.com/${WORKFLOW_PATH}@refs/tags/${VERSION}"
BIN_DIR="${PREFIX}/bin"

case "$ASSET_URL" in
  https://*) ;;
  *) die "refusing non-HTTPS asset URL: $ASSET_URL" ;;
esac
case "$SUMS_URL" in
  https://*) ;;
  *) die "refusing non-HTTPS checksums URL: $SUMS_URL" ;;
esac
case "$BUNDLE_URL" in
  https://*) ;;
  *) die "refusing non-HTTPS Sigstore bundle URL: $BUNDLE_URL" ;;
esac

if [ "$DRY_RUN" -eq 1 ]; then
  printf 'channel:      %s\n' "$CHANNEL"
  printf 'version:      %s\n' "$VERSION"
  printf 'target:       %s\n' "$TARGET"
  printf 'asset_url:    %s\n' "$ASSET_URL"
  printf 'sums_url:     %s\n' "$SUMS_URL"
  printf 'bundle_url:   %s\n' "$BUNDLE_URL"
  printf 'oidc_issuer:  %s\n' "$OIDC_ISSUER"
  printf 'workflow_uri: %s\n' "$WORKFLOW_URI"
  printf 'bin_dir:      %s\n' "$BIN_DIR"
  exit 0
fi

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/waylode-install.XXXXXX")"
cleanup() {
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT INT TERM

ARCHIVE_PATH="${TMP_DIR}/${ASSET_NAME}"
SUMS_PATH="${TMP_DIR}/${SUMS_NAME}"
BUNDLE_PATH="${TMP_DIR}/${BUNDLE_NAME}"

printf 'Downloading %s (%s)...\n' "$ASSET_NAME" "$CHANNEL"
curl -fsSL --proto '=https' --tlsv1.2 --proto-redir '=https' -o "$SUMS_PATH" "$SUMS_URL" \
  || die "failed to download ${SUMS_NAME} from $SUMS_URL"
curl -fsSL --proto '=https' --tlsv1.2 --proto-redir '=https' -o "$BUNDLE_PATH" "$BUNDLE_URL" \
  || die "failed to download ${BUNDLE_NAME} from $BUNDLE_URL"

if command -v cosign >/dev/null 2>&1; then
  cosign verify-blob \
    --bundle "$BUNDLE_PATH" \
    --certificate-identity "$WORKFLOW_URI" \
    --certificate-oidc-issuer "$OIDC_ISSUER" \
    "$SUMS_PATH" >/dev/null 2>&1 \
    || die "Sigstore verification failed for ${SUMS_NAME}; refusing to trust checksums"
  printf 'Verified %s signature with cosign.\n' "$SUMS_NAME"
elif command -v gh >/dev/null 2>&1 && gh attestation verify --help >/dev/null 2>&1; then
  gh attestation verify "$SUMS_PATH" \
    --repo "$REPO" \
    --signer-workflow "$WORKFLOW_PATH" \
    --cert-oidc-issuer "$OIDC_ISSUER" >/dev/null 2>&1 \
    || die "GitHub attestation verification failed for ${SUMS_NAME}; refusing to trust checksums"
  printf 'Verified %s provenance with gh attestation verify.\n' "$SUMS_NAME"
elif [ "$ALLOW_UNVERIFIED_CHECKSUMS" -eq 1 ]; then
  printf 'Warning: neither cosign nor gh (with attestation support) is installed; continuing without signature verification because --allow-unverified-checksums was explicitly passed.\n' >&2
else
  die "neither cosign nor gh (with attestation support) is installed; refusing unverified ${SUMS_NAME}. Install cosign or gh, or pass --allow-unverified-checksums to opt out."
fi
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
  die "SHA-256 mismatch for ${ASSET_NAME}: expected ${EXPECTED_SHA}, got ${ACTUAL_SHA}"
fi

INSTALLED=0
mkdir -p "$BIN_DIR"
case "$ASSET_NAME" in
  *.tar.gz)
    command -v tar >/dev/null 2>&1 || die "tar is required"
    EXTRACT_DIR="${TMP_DIR}/extract"
    mkdir -p "$EXTRACT_DIR"
    tar -xzf "$ARCHIVE_PATH" -C "$EXTRACT_DIR"
    for bin in waylode wayloded waylode-mcp waylode-hook waylode-ptyd; do
      if [ -f "${EXTRACT_DIR}/Waylode.app/Contents/MacOS/${bin}" ]; then
        install -m 0755 "${EXTRACT_DIR}/Waylode.app/Contents/MacOS/${bin}" "${BIN_DIR}/${bin}"
        INSTALLED=$((INSTALLED + 1))
      elif [ -f "${EXTRACT_DIR}/${bin}" ]; then
        install -m 0755 "${EXTRACT_DIR}/${bin}" "${BIN_DIR}/${bin}"
        INSTALLED=$((INSTALLED + 1))
      fi
    done
    ;;
  *.AppImage)
    install -m 0755 "$ARCHIVE_PATH" "${BIN_DIR}/waylode"
    INSTALLED=1
    EXTRACT_DIR="${TMP_DIR}/extract"
    mkdir -p "$EXTRACT_DIR"
    if (cd "$EXTRACT_DIR" && "${BIN_DIR}/waylode" --appimage-extract >/dev/null 2>&1); then
      for bin in wayloded waylode-mcp waylode-hook waylode-ptyd; do
        if [ -f "${EXTRACT_DIR}/squashfs-root/usr/bin/${bin}" ]; then
          install -m 0755 "${EXTRACT_DIR}/squashfs-root/usr/bin/${bin}" "${BIN_DIR}/${bin}"
          INSTALLED=$((INSTALLED + 1))
        fi
      done
    fi
    ;;
  *)
    die "unsupported asset format: $ASSET_NAME"
    ;;
esac

[ "$INSTALLED" -gt 0 ] || die "asset ${ASSET_NAME} contained no Waylode binaries"

# Record selected release channel (0600, atomic replace) without touching Tier-B policy.
CFG_DIR="${WAYLODE_CONFIG_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/waylode}"
mkdir -p "$CFG_DIR"
CHANNEL_TMP="${CFG_DIR}/.channel.json.tmp.$$"
umask 077
printf '{"channel":"%s"}\n' "$CHANNEL" > "$CHANNEL_TMP"
mv "$CHANNEL_TMP" "${CFG_DIR}/channel.json"

printf 'Installed %d Waylode binary(ies) into %s (SHA-256 verified).\n' "$INSTALLED" "$BIN_DIR"
printf 'Ensure %s is on your PATH. Waylode did not edit your shell rc files.\n' "$BIN_DIR"
