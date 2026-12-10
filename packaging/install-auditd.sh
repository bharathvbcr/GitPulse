#!/bin/sh
# Enterprise / MDM installer for the privilege-separated Waylode audit daemon.
#
# Creates the dedicated `_waylode_audit` service account, provisions a `0700`
# ledger storage directory owned by `_waylode_audit`, and registers either the
# macOS `launchd` LaunchDaemon or Linux `systemd` service unit.
#
# Local developer installations that do not run this script continue to use
# Waylode's default local ledger without requiring root or a system service.
set -eu

SERVICE_USER="_waylode_audit"
SERVICE_GROUP="_waylode_audit"
ALLOWED_UIDS="${WAYLODE_AUDIT_ALLOWED_UIDS:-}"
BINARY_SRC="${WAYLODE_AUDITD_BIN:-/usr/local/bin/waylode-auditd}"
SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"

if [ "$(id -u)" -ne 0 ]; then
  echo "install-auditd.sh must be run as root (e.g. via MDM or sudo)." >&2
  exit 1
fi

OS="$(uname -s)"
case "$OS" in
  Linux)
    STORAGE_DIR="/var/lib/waylode-audit"
    RUN_DIR="/run/waylode-audit"
    if ! id "$SERVICE_USER" >/dev/null 2>&1; then
      useradd --system --no-create-home --shell /usr/sbin/nologin --user-group "$SERVICE_USER"
    fi
    install -d -m 0700 -o "$SERVICE_USER" -g "$SERVICE_GROUP" "$STORAGE_DIR"
    install -d -m 0750 -o "$SERVICE_USER" -g "$SERVICE_GROUP" "$RUN_DIR"
    install -d -m 0755 /etc/waylode
    if [ -n "$ALLOWED_UIDS" ]; then
      printf 'WAYLODE_AUDIT_ALLOWED_UIDS=%s\n' "$ALLOWED_UIDS" > /etc/waylode/auditd.env
      chmod 0640 /etc/waylode/auditd.env
      chown root:"$SERVICE_GROUP" /etc/waylode/auditd.env
    fi
    install -m 0644 "$SCRIPT_DIR/linux/waylode-auditd.service" /etc/systemd/system/waylode-auditd.service
    systemctl daemon-reload
    systemctl enable --now waylode-auditd.service
    ;;
  Darwin)
    STORAGE_DIR="/Library/Application Support/Waylode/audit"
    RUN_DIR="/var/run/waylode-audit"
    if ! dscl . -read "/Users/$SERVICE_USER" >/dev/null 2>&1; then
      dseditgroup -o create -r "Waylode Audit Service" "$SERVICE_GROUP" >/dev/null 2>&1 || true
      GID="$(dscl . -read "/Groups/$SERVICE_GROUP" PrimaryGroupID | awk '{print $2}')"
      NEXT_UID=450
      while dscl . -list /Users UniqueID | awk '{print $2}' | grep -qx "$NEXT_UID"; do
        NEXT_UID=$((NEXT_UID + 1))
      done
      dscl . -create "/Users/$SERVICE_USER"
      dscl . -create "/Users/$SERVICE_USER" UserShell /usr/bin/false
      dscl . -create "/Users/$SERVICE_USER" RealName "Waylode Audit Service"
      dscl . -create "/Users/$SERVICE_USER" UniqueID "$NEXT_UID"
      dscl . -create "/Users/$SERVICE_USER" PrimaryGroupID "$GID"
      dscl . -create "/Users/$SERVICE_USER" NFSHomeDirectory /var/empty
    fi
    install -d -m 0700 -o "$SERVICE_USER" -g "$SERVICE_GROUP" "$STORAGE_DIR"
    install -d -m 0750 -o "$SERVICE_USER" -g "$SERVICE_GROUP" "$RUN_DIR"
    install -m 0644 "$SCRIPT_DIR/macos/com.waylode.auditd.plist" /Library/LaunchDaemons/com.waylode.auditd.plist
    launchctl bootstrap system /Library/LaunchDaemons/com.waylode.auditd.plist 2>/dev/null \
      || launchctl load -w /Library/LaunchDaemons/com.waylode.auditd.plist
    ;;
  *)
    echo "Unsupported OS for waylode-auditd installer: $OS" >&2
    exit 1
    ;;
esac

echo "waylode-auditd installed using binary $BINARY_SRC"
