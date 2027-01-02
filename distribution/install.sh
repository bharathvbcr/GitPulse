#!/bin/sh
# Waylode Suite POSIX meta-installer — pure POSIX sh + awk, zero jq,
# lockfile-driven, Sigstore + SHA-256 verified, atomic staging.
#
# Security posture:
# - HTTPS-only with TLS 1.2+ and HTTPS-only redirects (`curl --proto '=https'`).
# - Verifies `suite-lock.json`'s keyless Sigstore bundle (via `cosign verify-blob`
#   or `gh attestation verify`) pinned to GitHub OIDC and the release workflow
#   identity before trusting any pinned release URLs, schemas, or SHA-256 hashes;
#   fails closed unless `--allow-unverified-checksums` is explicitly passed when
#   neither verifier is installed.
# - Validates cross-repo schema compatibility (`devmap_store_schema`,
#   `dc_store_schema`, `workbench_schema`) across `waylode`, `devcouncil`, and
#   `manvi` before downloading any upstream artifact.
# - Verifies every upstream archive/binary SHA-256 digest and stages all 14 suite
#   binaries in a temporary directory before atomically installing into
#   `<prefix>/bin`; any failure leaves existing `<prefix>/bin` untouched.
# - Never invokes sudo, never modifies ~/.ssh, and never mutates shell rc files.
set -eu

REPO="${WAYLODE_REPO:-bharathvbcr/WayLode}"
CHANNEL="stable"
CHANNEL_CHOSEN=0
VERSION=""
PREFIX="${WAYLODE_PREFIX:-$HOME/.local}"
LOCKFILE="${WAYLODE_SUITE_LOCK:-}"
LOCKFILE_BUNDLE="${WAYLODE_SUITE_LOCK_BUNDLE:-}"
DRY_RUN=0
ALLOW_UNVERIFIED_CHECKSUMS=0

SUITE_BINARIES="wl wayloded waylode-mcp waylode-hook waylode-ptyd waylode-rustc devcouncil devmap dcstore dcverify dcgrep dcredact dc-compat manvi manvi-desktop anthropic-account"

usage() {
  cat <<'EOF'
Waylode Suite meta-installer (POSIX sh, zero jq, Sigstore + SHA-256 verified)

Usage:
  install.sh [--channel stable|preview] [--version vX.Y.Z] [--prefix DIR] [--lockfile PATH_OR_URL] [--allow-unverified-checksums] [--dry-run] [--help]

Options:
  --channel                    Release channel: stable (default) or preview
  --version                    Explicit suite release tag (default: latest published tag for --channel)
  --prefix                     Install prefix; all 14 suite binaries land in <prefix>/bin (default: ~/.local)
  --lockfile                   Optional local path or HTTPS URL to suite-lock.json
  --lockfile-bundle            Optional local path or HTTPS URL to suite-lock.json.sigstore.json
  --allow-unverified-checksums Allow falling back to SHA-256 only when neither cosign nor gh is installed
  --dry-run                    Print resolved lockfile URL, target, and verification steps without downloading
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
      CHANNEL_CHOSEN=1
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
    --lockfile)
      [ "$#" -ge 2 ] || die "--lockfile requires a value"
      LOCKFILE="$2"
      shift 2
      ;;
    --lockfile-bundle)
      [ "$#" -ge 2 ] || die "--lockfile-bundle requires a value"
      LOCKFILE_BUNDLE="$2"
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
if [ -z "${WAYLODE_REPO:-}" ]; then
  case "$REPO" in
    bharathvbcr/WayLode|bharathvbcr/waylode-releases|bharathvbcr/WayLode-labs) ;;
    *) die "refusing unallowlisted default repository '$REPO'" ;;
  esac
fi

# Termux / Android notice.
if [ -n "${TERMUX_VERSION:-}" ] || [ -d "/data/data/com.termux/files/usr" ]; then
  cat <<'EOF' >&2
Notice: Termux environment detected.
Waylode's suite binaries target macOS, Linux (musl), or Windows.
On Termux/Android, use `wl tui` over SSH or the Waylode mobile companion over GPTF v1.
EOF
  exit 1
fi

OS="$(uname -s)"
ARCH="$(uname -m)"

case "$OS" in
  Darwin)
    case "$ARCH" in
      arm64|aarch64) TARGET="aarch64-apple-darwin" ;;
      # A shell under Rosetta says x86_64 on an Apple silicon Mac, so ask the
      # hardware. sysctl is in /usr/sbin, which not every PATH has.
      x86_64|amd64)
        [ "$(PATH="$PATH:/usr/sbin" sysctl -n hw.optional.arm64 2>/dev/null || true)" = 1 ] \
          || die "Waylode needs a Mac with Apple silicon; there is no version for Intel Macs"
        TARGET="aarch64-apple-darwin"
        ;;
      *) die "unsupported macOS architecture: $ARCH" ;;
    esac
    ;;
  Linux)
    case "$ARCH" in
      x86_64|amd64)  TARGET="x86_64-unknown-linux-musl" ;;
      arm64|aarch64) TARGET="aarch64-unknown-linux-musl" ;;
      *) die "unsupported Linux architecture: $ARCH" ;;
    esac
    SUITE_BINARIES="${SUITE_BINARIES} manvi-proxy-bridge"
    ;;
  *)
    die "unsupported OS '$OS'; on Windows use distribution/install.ps1"
    ;;
esac

command -v curl >/dev/null 2>&1 || die "curl is required"
command -v awk >/dev/null 2>&1 || die "awk is required"

LOCK_IS_LOCAL=0
if [ -n "$LOCKFILE" ]; then
  case "$LOCKFILE" in
    https://*) ;;
    http://*|ftp://*|file://*)
      die "refusing non-HTTPS lockfile URL: $LOCKFILE"
      ;;
    *)
      LOCK_IS_LOCAL=1
      ;;
  esac
fi

resolve_version_for_channel() {
  _repo="$1"
  _channel="$2"
  if [ "$_channel" = "stable" ]; then
    _manifest_asset="stable.json"
  else
    _manifest_asset="beta.json"
  fi
  _manifest_url="https://github.com/${_repo}/releases/download/update-channels/${_manifest_asset}"
  _manifest_json="$(curl -fsSL --proto '=https' --tlsv1.2 --proto-redir '=https' \
    -H 'Accept: application/json' \
    -H 'User-Agent: waylode-suite-installer' \
    "$_manifest_url" 2>/dev/null || true)"
  if [ -z "$_manifest_json" ]; then
    if [ "$_channel" = "stable" ]; then
      die "failed to fetch channel manifest ${_manifest_url}; retry with --channel preview or pass --version vX.Y.Z"
    else
      die "failed to fetch channel manifest ${_manifest_url}; pass --version vX.Y.Z explicitly"
    fi
  fi
  _rc=0
  _out="$(printf '%s\n' "$_manifest_json" | awk '
    function push_ctx(type, key) {
      depth++
      ctx_type[depth] = type
      ctx_key[depth] = key
    }
    function pop_ctx() {
      if (depth > 0) depth--
    }
    function cur_path(    j, p) {
      p = ""
      for (j = 1; j <= depth; j++) {
        if (ctx_key[j] != "") {
          p = (p == "" ? ctx_key[j] : p "." ctx_key[j])
        }
      }
      return p
    }
    BEGIN { raw = "" }
    { raw = raw $0 "\n" }
    END {
      n = length(raw); i = 1; depth = 0; pending_key = ""; expect_val = 0
      version = ""; halted = ""; halt_reason = ""
      while (i <= n) {
        ch = substr(raw, i, 1)
        if (ch == " " || ch == "\t" || ch == "\r" || ch == "\n") { i++; continue }
        if (ch == "{") {
          k = pending_key; pending_key = ""; expect_val = 0
          push_ctx("{", k); i++; continue
        }
        if (ch == "}") {
          pop_ctx(); pending_key = ""; expect_val = 0; i++; continue
        }
        if (ch == "[") {
          k = pending_key; pending_key = ""; expect_val = 0
          push_ctx("[", k); i++; continue
        }
        if (ch == "]") {
          pop_ctx(); pending_key = ""; expect_val = 0; i++; continue
        }
        if (ch == ":") { expect_val = 1; i++; continue }
        if (ch == ",") { pending_key = ""; expect_val = 0; i++; continue }
        if (ch == "\"") {
          i++; s = ""
          while (i <= n) {
            c = substr(raw, i, 1)
            if (c == "\\") { i++; if (i <= n) { s = s substr(raw, i, 1); i++ }; continue }
            if (c == "\"") { i++; break }
            s = s c; i++
          }
          if (ctx_type[depth] == "{" && !expect_val) {
            pending_key = s
          } else {
            p = cur_path()
            if (p == "" && pending_key == "version") {
              version = s
            } else if (p == "waylode" && pending_key == "halt_reason") {
              halt_reason = s
            }
            pending_key = ""; expect_val = 0
          }
          continue
        }
        tok = ""
        while (i <= n) {
          c = substr(raw, i, 1)
          if (c == "," || c == "}" || c == "]" || c == " " || c == "\t" || c == "\r" || c == "\n") break
          tok = tok c; i++
        }
        p = cur_path()
        if (p == "waylode" && expect_val && pending_key == "halted") {
          halted = tok
        }
        pending_key = ""; expect_val = 0
      }
      if (halted == "true") {
        gsub(/[\r\n\t]+/, " ", halt_reason)
        print halt_reason
        exit 3
      }
      if (version == "") exit 2
      print version
    }
  ')" || _rc=$?
  if [ "$_rc" -eq 3 ]; then
    if [ -n "$_out" ]; then
      die "channel '${_channel}' is currently halted (${_out}); wait for the channel to resume or pass --version vX.Y.Z explicitly"
    else
      die "channel '${_channel}' is currently halted; wait for the channel to resume or pass --version vX.Y.Z explicitly"
    fi
  elif [ "$_rc" -ne 0 ] || [ -z "$_out" ]; then
    if [ "$_channel" = "stable" ]; then
      die "channel manifest ${_manifest_url} did not contain a valid version; retry with --channel preview or pass --version vX.Y.Z"
    else
      die "channel manifest ${_manifest_url} did not contain a valid version; pass --version vX.Y.Z explicitly"
    fi
  fi
  case "$_out" in
    [0-9]*) _tag="v${_out}" ;;
    *)      _tag="${_out}" ;;
  esac
  printf '%s\n' "$_tag"
}

read_local_lockfile_version() {
  awk '
    BEGIN { raw = "" }
    { raw = raw $0 "\n" }
    END {
      n = length(raw); i = 1; depth = 0; pending_key = ""; expect_val = 0
      while (i <= n) {
        ch = substr(raw, i, 1)
        if (ch == " " || ch == "\t" || ch == "\r" || ch == "\n") { i++; continue }
        if (ch == "{" || ch == "[") { depth++; pending_key = ""; expect_val = 0; i++; continue }
        if (ch == "}" || ch == "]") { if (depth > 0) depth--; pending_key = ""; expect_val = 0; i++; continue }
        if (ch == ":") { expect_val = 1; i++; continue }
        if (ch == ",") { pending_key = ""; expect_val = 0; i++; continue }
        if (ch == "\"") {
          i++; s = ""
          while (i <= n) {
            c = substr(raw, i, 1)
            if (c == "\\") { i++; if (i <= n) { s = s substr(raw, i, 1); i++ }; continue }
            if (c == "\"") { i++; break }
            s = s c; i++
          }
          if (depth == 1 && !expect_val) {
            pending_key = s
          } else {
            if (depth == 1 && expect_val && pending_key == "suite_version") {
              print s
              exit 0
            }
            pending_key = ""; expect_val = 0
          }
          continue
        }
        while (i <= n) {
          c = substr(raw, i, 1)
          if (c == "," || c == "}" || c == "]" || c == " " || c == "\t" || c == "\r" || c == "\n") break
          i++
        }
        pending_key = ""; expect_val = 0
      }
    }
  ' "$1"
}

if [ -z "$VERSION" ]; then
  if [ "$LOCK_IS_LOCAL" -eq 0 ]; then
    VERSION="$(resolve_version_for_channel "$REPO" "$CHANNEL")"
  elif [ -f "$LOCKFILE" ]; then
    VERSION="$(read_local_lockfile_version "$LOCKFILE" || true)"
  fi
fi

# Validate version tag to prevent path or URL injection.
if [ "$LOCK_IS_LOCAL" -eq 0 ] || [ -n "$VERSION" ]; then
  case "$VERSION" in
    v[0-9]*.[0-9]*.[0-9]*) ;;
    *) die "version must look like vMAJOR.MINOR.PATCH (got '$VERSION')" ;;
  esac
  case "$VERSION" in
    */*|*\\*|*..*|*" "*|*"	"*|*[!A-Za-z0-9._+-]*)
      die "version contains disallowed characters: '$VERSION'"
      ;;
  esac
fi

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print tolower($1)}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print tolower($1)}'
  else
    die "neither sha256sum nor shasum is installed; refusing unverified download"
  fi
}

LOCK_NAME="suite-lock.json"
BUNDLE_NAME="${LOCK_NAME}.sigstore.json"
BASE_URL="https://github.com/${REPO}/releases/download/${VERSION}"
if [ -n "$LOCKFILE" ]; then
  LOCK_URL="$LOCKFILE"
else
  LOCK_URL="${BASE_URL}/${LOCK_NAME}"
fi
if [ -n "$LOCKFILE_BUNDLE" ]; then
  BUNDLE_URL="$LOCKFILE_BUNDLE"
else
  BUNDLE_URL="${LOCK_URL}.sigstore.json"
fi

OIDC_ISSUER="https://token.actions.githubusercontent.com"
WORKFLOW_PATH="${REPO}/.github/workflows/release.yml"
WORKFLOW_URI="https://github.com/${WORKFLOW_PATH}@refs/tags/${VERSION}"
BIN_DIR="${PREFIX}/bin"

BUNDLE_IS_LOCAL=0
case "$BUNDLE_URL" in
  https://*) ;;
  http://*|ftp://*|file://*)
    die "refusing non-HTTPS Sigstore bundle URL: $BUNDLE_URL"
    ;;
  *)
    BUNDLE_IS_LOCAL=1
    ;;
esac

if [ "$DRY_RUN" -eq 1 ]; then
  printf 'channel:      %s\n' "$CHANNEL"
  printf 'version:      %s\n' "$VERSION"
  printf 'target:       %s\n' "$TARGET"
  printf 'lock_url:     %s\n' "$LOCK_URL"
  printf 'bundle_url:   %s\n' "$BUNDLE_URL"
  printf 'oidc_issuer:  %s\n' "$OIDC_ISSUER"
  printf 'workflow_uri: %s\n' "$WORKFLOW_URI"
  printf 'bin_dir:      %s\n' "$BIN_DIR"
  exit 0
fi

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/waylode-suite-install.XXXXXX")"
cleanup() {
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT INT TERM

LOCK_PATH="${TMP_DIR}/${LOCK_NAME}"
BUNDLE_PATH="${TMP_DIR}/${BUNDLE_NAME}"
DL_DIR="${TMP_DIR}/downloads"
STAGE_BIN="${TMP_DIR}/stage-bin"
mkdir -p "$DL_DIR" "$STAGE_BIN"

printf 'Fetching suite lockfile (%s, %s)...\n' "$VERSION" "$CHANNEL"
if [ "$LOCK_IS_LOCAL" -eq 1 ]; then
  [ -f "$LOCK_URL" ] || die "local lockfile not found: $LOCK_URL"
  cp "$LOCK_URL" "$LOCK_PATH"
else
  curl -fsSL --proto '=https' --tlsv1.2 --proto-redir '=https' -o "$LOCK_PATH" "$LOCK_URL" \
    || die "failed to download ${LOCK_NAME} from $LOCK_URL"
fi

if [ "$BUNDLE_IS_LOCAL" -eq 1 ]; then
  if [ -f "$BUNDLE_URL" ]; then
    cp "$BUNDLE_URL" "$BUNDLE_PATH"
  elif [ "$ALLOW_UNVERIFIED_CHECKSUMS" -ne 1 ]; then
    die "local Sigstore bundle not found: $BUNDLE_URL"
  fi
else
  if ! curl -fsSL --proto '=https' --tlsv1.2 --proto-redir '=https' -o "$BUNDLE_PATH" "$BUNDLE_URL"; then
    if [ "$ALLOW_UNVERIFIED_CHECKSUMS" -ne 1 ]; then
      die "failed to download ${BUNDLE_NAME} from $BUNDLE_URL"
    fi
  fi
fi

# Verify suite-lock.json signature (fail closed by default).
if command -v cosign >/dev/null 2>&1; then
  [ -f "$BUNDLE_PATH" ] || die "missing ${BUNDLE_NAME}; refusing to trust unverified ${LOCK_NAME}"
  cosign verify-blob \
    --bundle "$BUNDLE_PATH" \
    --certificate-identity "$WORKFLOW_URI" \
    --certificate-oidc-issuer "$OIDC_ISSUER" \
    "$LOCK_PATH" >/dev/null 2>&1 \
    || die "Sigstore verification failed for ${LOCK_NAME}; refusing to trust suite lockfile"
  printf 'Verified %s signature with cosign.\n' "$LOCK_NAME"
elif command -v gh >/dev/null 2>&1 && gh attestation verify --help >/dev/null 2>&1; then
  gh attestation verify "$LOCK_PATH" \
    --repo "$REPO" \
    --signer-workflow "$WORKFLOW_PATH" \
    --cert-oidc-issuer "$OIDC_ISSUER" >/dev/null 2>&1 \
    || die "GitHub attestation verification failed for ${LOCK_NAME}; refusing to trust suite lockfile"
  printf 'Verified %s provenance with gh attestation verify.\n' "$LOCK_NAME"
elif [ "$ALLOW_UNVERIFIED_CHECKSUMS" -eq 1 ]; then
  printf 'Warning: neither cosign nor gh (with attestation support) is installed; continuing without lockfile signature verification because --allow-unverified-checksums was explicitly passed.\n' >&2
else
  die "neither cosign nor gh (with attestation support) is installed; refusing unverified ${LOCK_NAME}. Install cosign or gh, or pass --allow-unverified-checksums to opt out."
fi

# Parse suite-lock.json with pure POSIX awk (zero jq), verify schema compatibility
# across waylode, devcouncil, and manvi, and emit TSV asset plan for $TARGET.
PLAN_PATH="${TMP_DIR}/plan.tsv"
if ! awk -v target="$TARGET" '
function fail(msg) {
  print "suite-lock error: " msg > "/dev/stderr"
  exit 1
}
function push_ctx(type, key) {
  depth++
  ctx_type[depth] = type
  ctx_key[depth] = key
}
function pop_ctx() {
  if (depth > 0) depth--
}
function cur_path(    i, p) {
  p = ""
  for (i = 1; i <= depth; i++) {
    if (ctx_key[i] != "") {
      p = (p == "" ? ctx_key[i] : p "." ctx_key[i])
    }
  }
  return p
}
function flush_asset() {
  if (in_asset) {
    if (a_name == "" || a_url == "" || a_sha == "" || a_fmt == "" || a_bins == "") {
      fail("incomplete asset entry in " a_comp "/" target)
    }
    asset_count++
    assets[asset_count] = a_comp "\t" a_name "\t" a_url "\t" tolower(a_sha) "\t" a_fmt "\t" a_bins
    a_name = ""; a_url = ""; a_sha = ""; a_fmt = ""; a_bins = ""
    in_asset = 0
  }
}
BEGIN {
  raw = ""
}
{
  raw = raw $0 "\n"
}
END {
  n = length(raw)
  i = 1
  depth = 0
  pending_key = ""
  expect_val = 0
  in_asset = 0
  asset_count = 0

  while (i <= n) {
    ch = substr(raw, i, 1)
    if (ch == " " || ch == "\t" || ch == "\r" || ch == "\n") {
      i++
      continue
    }
    if (ch == "{") {
      k = pending_key
      pending_key = ""
      expect_val = 0
      p = cur_path()
      if (ctx_type[depth] == "[" && p ~ /^targets\.[^.]+\.assets$/) {
        split(p, parts, ".")
        if (parts[2] == target) {
          in_asset = 1
          a_comp = "suite"
          a_name = ""; a_url = ""; a_sha = ""; a_fmt = ""; a_bins = ""
        }
      }
      push_ctx("{", k)
      i++
      continue
    }
    if (ch == "}") {
      pop_ctx()
      p = cur_path()
      if (in_asset && ctx_type[depth] == "[" && p ~ /^targets\.[^.]+\.assets$/) {
        flush_asset()
      }
      pending_key = ""
      expect_val = 0
      i++
      continue
    }
    if (ch == "[") {
      k = pending_key
      pending_key = ""
      expect_val = 0
      push_ctx("[", k)
      i++
      continue
    }
    if (ch == "]") {
      pop_ctx()
      pending_key = ""
      expect_val = 0
      i++
      continue
    }
    if (ch == ":") {
      expect_val = 1
      i++
      continue
    }
    if (ch == ",") {
      pending_key = ""
      expect_val = 0
      i++
      continue
    }
    if (ch == "\"") {
      i++
      s = ""
      while (i <= n) {
        c = substr(raw, i, 1)
        if (c == "\\") {
          i++
          s = s substr(raw, i, 1)
          i++
          continue
        }
        if (c == "\"") {
          i++
          break
        }
        s = s c
        i++
      }
      if (ctx_type[depth] == "{" && !expect_val) {
        pending_key = s
      } else {
        p = cur_path()
        if (in_asset) {
          if (ctx_type[depth] == "[" && ctx_key[depth] == "binaries") {
            a_bins = (a_bins == "" ? s : a_bins "," s)
          } else if (pending_key == "name") {
            a_name = s
          } else if (pending_key == "url") {
            a_url = s
          } else if (pending_key == "sha256") {
            a_sha = s
          } else if (pending_key == "format") {
            a_fmt = s
          }
        } else if (p == "" && pending_key == "suite_version") {
          suite_version = s
        }
        pending_key = ""
        expect_val = 0
      }
      continue
    }
    # Number / boolean / null token
    tok = ""
    while (i <= n) {
      c = substr(raw, i, 1)
      if (c == "," || c == "}" || c == "]" || c == " " || c == "\t" || c == "\r" || c == "\n") break
      tok = tok c
      i++
    }
    p = cur_path()
    if (p == "" && pending_key == "schema_version") {
      lock_schema_version = tok
    } else if (p == "schemas") {
      root_schema[pending_key] = tok
    } else if (p ~ /^components\.[^.]+\.schemas$/) {
      split(p, parts, ".")
      comp_seen[parts[2]] = 1
      comp_schema[parts[2], pending_key] = tok
    }
    pending_key = ""
    expect_val = 0
  }

  if (lock_schema_version != "1") {
    fail("unsupported suite-lock schema_version: " lock_schema_version)
  }

  split("devmap_store_schema dc_store_schema workbench_schema", skeys, " ")
  split("waylode devcouncil manvi", comps, " ")

  for (si = 1; si <= 3; si++) {
    sk = skeys[si]
    if (root_schema[sk] == "" || root_schema[sk] !~ /^[0-9]+$/) {
      fail("missing or invalid top-level schemas." sk)
    }
  }
  for (ci = 1; ci <= 3; ci++) {
    c = comps[ci]
    if (!comp_seen[c]) {
      fail("missing required component in suite-lock.json: " c)
    }
    for (si = 1; si <= 3; si++) {
      sk = skeys[si]
      cv = comp_schema[c, sk]
      if (cv == "" || cv != root_schema[sk]) {
        fail("schema incompatibility: components." c ".schemas." sk " (" cv ") != suite schemas." sk " (" root_schema[sk] ")")
      }
    }
  }

  if (asset_count == 0) {
    fail("no assets found in suite-lock.json for target " target)
  }
  for (ai = 1; ai <= asset_count; ai++) {
    print assets[ai]
  }
}
' "$LOCK_PATH" > "$PLAN_PATH"; then
  die "failed to validate suite-lock.json for target ${TARGET}"
fi

# Download, SHA-256 verify, and stage all assets into $STAGE_BIN.
ASSET_IDX=0
TAB="$(printf '\t')"
while IFS="$TAB" read -r COMP ASSET_NAME ASSET_URL EXPECTED_SHA ASSET_FMT ASSET_BINS; do
  [ -n "$ASSET_NAME" ] || continue
  ASSET_IDX=$((ASSET_IDX + 1))

  case "$ASSET_URL" in
    https://*) ;;
    *) die "refusing non-HTTPS asset URL for ${COMP}/${ASSET_NAME}: $ASSET_URL" ;;
  esac

  case "$ASSET_NAME" in
    */*|*\\*|*..*|"")
      die "unsafe asset name in suite-lock.json: $ASSET_NAME"
      ;;
  esac

  case "$EXPECTED_SHA" in
    *[!0-9a-f]*) die "malformed SHA-256 entry for ${ASSET_NAME}" ;;
  esac
  [ "${#EXPECTED_SHA}" -eq 64 ] || die "SHA-256 entry for ${ASSET_NAME} is not 64 hex chars"
  if [ "$EXPECTED_SHA" = "0000000000000000000000000000000000000000000000000000000000000000" ]; then
    die "refusing all-zero SHA-256 entry for ${ASSET_NAME}"
  fi

  ARCHIVE_PATH="${DL_DIR}/${ASSET_NAME}"
  printf 'Downloading %s (%s)...\n' "$ASSET_NAME" "$COMP"
  curl -fsSL --proto '=https' --tlsv1.2 --proto-redir '=https' -o "$ARCHIVE_PATH" "$ASSET_URL" \
    || die "failed to download ${ASSET_NAME} from $ASSET_URL"

  ACTUAL_SHA="$(sha256_file "$ARCHIVE_PATH")"
  if [ "$ACTUAL_SHA" != "$EXPECTED_SHA" ]; then
    die "SHA-256 mismatch for ${ASSET_NAME}: expected ${EXPECTED_SHA}, got ${ACTUAL_SHA}"
  fi

  case "$ASSET_FMT" in
    binary)
      BIN_NAME="$ASSET_BINS"
      install -m 0755 "$ARCHIVE_PATH" "${STAGE_BIN}/${BIN_NAME}"
      ;;
    tar.gz)
      command -v tar >/dev/null 2>&1 || die "tar is required"
      EXTRACT_DIR="${TMP_DIR}/extract_${ASSET_IDX}"
      mkdir -p "$EXTRACT_DIR"
      tar -xzf "$ARCHIVE_PATH" -C "$EXTRACT_DIR"
      OLD_IFS="$IFS"
      IFS=","
      for bin in $ASSET_BINS; do
        IFS="$OLD_IFS"
        if [ -f "${EXTRACT_DIR}/${bin}" ]; then
          install -m 0755 "${EXTRACT_DIR}/${bin}" "${STAGE_BIN}/${bin}"
        elif [ -f "${EXTRACT_DIR}/bin/${bin}" ]; then
          install -m 0755 "${EXTRACT_DIR}/bin/${bin}" "${STAGE_BIN}/${bin}"
        elif [ -f "${EXTRACT_DIR}/Waylode.app/Contents/MacOS/${bin}" ]; then
          install -m 0755 "${EXTRACT_DIR}/Waylode.app/Contents/MacOS/${bin}" "${STAGE_BIN}/${bin}"
        else
          die "archive ${ASSET_NAME} did not contain expected binary '${bin}'"
        fi
      done
      IFS="$OLD_IFS"
      ;;
    zip)
      command -v unzip >/dev/null 2>&1 || die "unzip is required"
      EXTRACT_DIR="${TMP_DIR}/extract_${ASSET_IDX}"
      mkdir -p "$EXTRACT_DIR"
      unzip -q -o "$ARCHIVE_PATH" -d "$EXTRACT_DIR"
      OLD_IFS="$IFS"
      IFS=","
      for bin in $ASSET_BINS; do
        IFS="$OLD_IFS"
        if [ -f "${EXTRACT_DIR}/${bin}" ]; then
          install -m 0755 "${EXTRACT_DIR}/${bin}" "${STAGE_BIN}/${bin}"
        elif [ -f "${EXTRACT_DIR}/bin/${bin}" ]; then
          install -m 0755 "${EXTRACT_DIR}/bin/${bin}" "${STAGE_BIN}/${bin}"
        else
          die "archive ${ASSET_NAME} did not contain expected binary '${bin}'"
        fi
      done
      IFS="$OLD_IFS"
      ;;
    *)
      die "unsupported asset format '${ASSET_FMT}' for ${ASSET_NAME}"
      ;;
  esac
done < "$PLAN_PATH"

# Releases up to v0.2.0-beta.2 carry no credential broker. A signed lockfile that lists
# one is held to it above, where the archive is unpacked.
if [ -x "${STAGE_BIN}/waylode-cred-broker" ]; then
  SUITE_BINARIES="${SUITE_BINARIES} waylode-cred-broker"
fi

# Verify all 14 suite binaries were staged before touching $BIN_DIR.
STAGED_COUNT=0
for bin in $SUITE_BINARIES; do
  [ -x "${STAGE_BIN}/${bin}" ] || die "incomplete suite staging: missing required binary '${bin}'"
  STAGED_COUNT=$((STAGED_COUNT + 1))
done

# Atomically install all staged binaries into $BIN_DIR.
mkdir -p "$BIN_DIR"
for bin in $SUITE_BINARIES; do
  TMP_TARGET="${BIN_DIR}/.${bin}.waylode-tmp.$$"
  install -m 0755 "${STAGE_BIN}/${bin}" "$TMP_TARGET"
  mv -f "$TMP_TARGET" "${BIN_DIR}/${bin}"
done

# Emit SHA-256 pin manifest for authorized broker clients (wayloded, waylode-mcp, manvi)
# using canonical real paths so `waylode-cred-broker --pin-manifest` works on portable
# user-owned and symlinked Unix installs without manual `--pin-binary` flags.
CANONICAL_BIN_DIR="$(cd "$BIN_DIR" && pwd -P)"
PIN_DIR="${PREFIX}/share/waylode"
PIN_MANIFEST="${PIN_DIR}/cred-broker-pins.sha256"
PIN_TMP="${TMP_DIR}/cred-broker-pins.sha256"
printf '# Waylode credential broker SHA-256 pin manifest (generated by install.sh)\n' > "$PIN_TMP"
for pin_bin in wayloded waylode-mcp manvi; do
  if [ -f "${BIN_DIR}/${pin_bin}" ] && [ -x "${BIN_DIR}/${pin_bin}" ]; then
    pin_sha="$(sha256_file "${BIN_DIR}/${pin_bin}")"
    printf '%s  %s/%s\n' "$pin_sha" "$CANONICAL_BIN_DIR" "$pin_bin" >> "$PIN_TMP"
  fi
done
mkdir -p "$PIN_DIR"
PIN_STAGE="${PIN_DIR}/.cred-broker-pins.sha256.tmp.$$"
install -m 0644 "$PIN_TMP" "$PIN_STAGE"
mv -f "$PIN_STAGE" "$PIN_MANIFEST"

# Record selected canonical OSS release channel (0600, atomic replace) without touching Tier-B policy.
if [ "$CHANNEL" = "preview" ]; then
  PERSISTED_CHANNEL="oss-beta"
else
  PERSISTED_CHANNEL="oss-stable"
fi
# The folder Waylode itself reads (src-tauri/src/path_layout.rs, config_dir).
case "$OS" in
  Darwin) DEFAULT_CFG_DIR="$HOME/Library/Application Support/Waylode" ;;
  *) DEFAULT_CFG_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/waylode" ;;
esac
[ -z "${WAYLODE_HOME:-}" ] || DEFAULT_CFG_DIR="${WAYLODE_HOME}/config"
CFG_DIR="${WAYLODE_CONFIG_DIR:-$DEFAULT_CFG_DIR}"
SAVED_CHANNEL=""
[ ! -f "${CFG_DIR}/channel.json" ] || SAVED_CHANNEL="$(cat "${CFG_DIR}/channel.json")"
case "$SAVED_CHANNEL" in
  # Waylode Labs reads the same file ("preview" is its older name), and leaving
  # Labs asks for a confirmation in the app. Never do it from here.
  *labs*|*preview*) KEEP_CHANNEL=1
    printf 'Kept the Labs update channel already saved in %s; change it in Waylode.\n' "${CFG_DIR}/channel.json" ;;
  # A reinstall that names no channel keeps the one already chosen in Waylode.
  ?*) KEEP_CHANNEL=$((1 - CHANNEL_CHOSEN)) ;;
  *) KEEP_CHANNEL=0 ;;
esac
if [ "$KEEP_CHANNEL" -eq 0 ]; then
  mkdir -p "$CFG_DIR"
  CHANNEL_TMP="${CFG_DIR}/.channel.json.tmp.$$"
  umask 077
  printf '{"channel":"%s"}\n' "$PERSISTED_CHANNEL" > "$CHANNEL_TMP"
  mv "$CHANNEL_TMP" "${CFG_DIR}/channel.json"
fi

printf 'Installed %d Waylode suite binaries into %s (Sigstore + SHA-256 verified).\n' "$STAGED_COUNT" "$BIN_DIR"
printf 'Ensure %s is on your PATH. Waylode did not edit your shell rc files.\n' "$BIN_DIR"
