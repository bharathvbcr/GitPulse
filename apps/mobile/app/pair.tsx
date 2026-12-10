import { useEffect, useState } from "react";
import { Pressable, ScrollView, StyleSheet, Text, TextInput, View } from "react-native";
import { CameraView, useCameraPermissions } from "expo-camera";
import { claimDesktopPairing } from "@/client/pairingClaim";
import {
  parsePairingQrPayload,
  type PairingQrPayload,
} from "@/protocol/types";
import { useControlPlane } from "@/state/ControlPlaneContext";
import { colors, radii, spacing } from "@/theme/tokens";

function formatRemainingTime(expiresAtMs: number, nowMs: number): string {
  const remainingSec = Math.max(0, Math.floor((expiresAtMs - nowMs) / 1000));
  if (remainingSec <= 0) {
    return "Expired";
  }
  const mins = Math.floor(remainingSec / 60);
  const secs = remainingSec % 60;
  return `${mins}m ${String(secs).padStart(2, "0")}s`;
}

function connectionStatusMeta(connectionState: string): { label: string; dotColor: string; textColor: string } {
  switch (connectionState) {
    case "connected":
      return {
        label: "Noise IK Tunnel Connected",
        dotColor: colors.success,
        textColor: colors.success,
      };
    case "connecting":
    case "handshaking":
      return {
        label: "Establishing Noise IK Tunnel…",
        dotColor: colors.accent,
        textColor: colors.accent,
      };
    case "revoked":
      return {
        label: "Device Revoked",
        dotColor: colors.danger,
        textColor: colors.danger,
      };
    default:
      return {
        label: "Tunnel Disconnected",
        dotColor: colors.textDim,
        textColor: colors.textMuted,
      };
  }
}

export default function PairAndDevicesScreen() {
  const {
    state,
    deviceKeys,
    pairedHost,
    setPairedHost,
    clearPairedHost,
    connect,
    disconnect,
    revokeDevice,
  } = useControlPlane();
  const [permission, requestPermission] = useCameraPermissions();
  const [scannerOpen, setScannerOpen] = useState(false);
  const [manualInput, setManualInput] = useState("");
  const [pendingPair, setPendingPair] = useState<PairingQrPayload | null>(null);
  const [claiming, setClaiming] = useState(false);
  const [hwKeysExpanded, setHwKeysExpanded] = useState(true);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [statusMessage, setStatusMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!pendingPair) return;
    setNowMs(Date.now());
    const interval = setInterval(() => {
      setNowMs(Date.now());
    }, 1000);
    return () => clearInterval(interval);
  }, [pendingPair]);

  const handleParsedQr = (raw: string) => {
    setError(null);
    setStatusMessage(null);
    try {
      const parsed = parsePairingQrPayload(raw);
      setPendingPair(parsed);
      setNowMs(Date.now());
      setScannerOpen(false);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const handleConfirmPairing = async () => {
    if (!pendingPair) return;
    if (!deviceKeys) {
      setError("Hardware device keys are still initializing. Please try again in a moment.");
      return;
    }
    if (pendingPair.expires_at_ms <= Date.now()) {
      setError("Pairing QR code has expired. Generate a fresh QR code on Desktop.");
      return;
    }

    setClaiming(true);
    setError(null);
    setStatusMessage(null);
    try {
      const claimedHost = await claimDesktopPairing({
        qr: pendingPair,
        deviceKeys,
      });
      await setPairedHost(claimedHost);
      setStatusMessage(
        `Paired with ${claimedHost.hostLabel ?? claimedHost.hostId} (safety code ${pendingPair.safety_code}). Opening encrypted Noise IK tunnel…`,
      );
      setPendingPair(null);
      setManualInput("");
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setClaiming(false);
    }
  };

  const handleUnpair = async () => {
    setError(null);
    setStatusMessage(null);
    try {
      await clearPairedHost();
      setStatusMessage("Unpaired desktop host and closed encrypted tunnel.");
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const handleOpenScanner = async () => {
    setError(null);
    if (!permission?.granted) {
      await requestPermission();
    }
    setPendingPair(null);
    setScannerOpen(true);
  };

  const statusMeta = connectionStatusMeta(state.connectionState);
  const isConnectedOrConnecting =
    state.connectionState === "connected" ||
    state.connectionState === "connecting" ||
    state.connectionState === "handshaking";
  const pendingExpired = pendingPair ? pendingPair.expires_at_ms <= nowMs : false;

  return (
    <ScrollView style={styles.screen} contentContainerStyle={styles.content}>
      {/* 1. Top Section: Paired Host Connection Status Banner Card */}
      {pairedHost && (
        <View style={styles.bannerCard}>
          <View style={styles.bannerInfo}>
            <Text style={styles.bannerLabel} numberOfLines={1}>
              PAIRED HOST: {pairedHost.hostLabel ?? pairedHost.hostId}
            </Text>
            <View style={styles.statusRow}>
              <View style={[styles.statusDot, { backgroundColor: statusMeta.dotColor }]} />
              <Text style={[styles.statusText, { color: statusMeta.textColor }]} numberOfLines={1}>
                {statusMeta.label}
              </Text>
            </View>
            <Text style={styles.bannerRelay} numberOfLines={1}>
              {pairedHost.relayUrl ?? "wss://relay.gitpulse.dev"}
            </Text>
          </View>

          <View style={styles.bannerActions}>
            {isConnectedOrConnecting ? (
              <Pressable style={styles.disconnectBtn} onPress={disconnect}>
                <Text style={styles.disconnectText}>Disconnect</Text>
              </Pressable>
            ) : (
              state.connectionState !== "revoked" && (
                <Pressable style={styles.disconnectBtn} onPress={connect}>
                  <Text style={styles.disconnectText}>Reconnect</Text>
                </Pressable>
              )
            )}
            <Pressable style={styles.unpairBtn} onPress={() => void handleUnpair()}>
              <Text style={styles.unpairText}>Unpair</Text>
            </Pressable>
          </View>
        </View>
      )}

      {/* 2. Center Section: Primary Pairing Card (Safety-Code Verified) */}
      <View style={styles.card}>
        <Text style={styles.sectionTitle}>PAIR DESKTOP HOST (SAFETY-CODE VERIFIED)</Text>

        {pendingPair ? (
          <>
            <View style={styles.safetyBox}>
              <View style={styles.safetyHeader}>
                <Text style={styles.safetyTitle}>Verify Key-Derived Safety Code</Text>
                <Text style={styles.safetyCode}>{pendingPair.safety_code}</Text>
              </View>

              <View style={styles.safetyMeta}>
                <View style={styles.metaRow}>
                  <Text style={styles.metaLabel}>Host:</Text>
                  <Text style={styles.metaValue} numberOfLines={1}>
                    {pendingPair.host_id}
                  </Text>
                </View>
                <View style={styles.metaRow}>
                  <Text style={styles.metaLabel}>Relay:</Text>
                  <Text style={styles.metaValue} numberOfLines={1}>
                    {pendingPair.relay_url}
                  </Text>
                </View>
                <View style={styles.metaRow}>
                  <Text style={styles.metaLabel}>Expires in</Text>
                  <Text style={[styles.metaExpiry, pendingExpired && styles.metaExpired]}>
                    {formatRemainingTime(pendingPair.expires_at_ms, nowMs)}
                  </Text>
                </View>
              </View>

              <Pressable
                style={[
                  styles.confirmBtn,
                  (claiming || !deviceKeys || pendingExpired) && styles.btnDisabled,
                ]}
                onPress={() => void handleConfirmPairing()}
                disabled={claiming || !deviceKeys || pendingExpired}
              >
                <Text style={styles.confirmBtnText}>
                  {claiming ? "Pairing & Connecting…" : "Confirm & Connect Immediately"}
                </Text>
              </Pressable>
            </View>

            <Pressable style={styles.scanAnotherBtn} onPress={() => void handleOpenScanner()}>
              <Text style={styles.scanAnotherText}>Scan Another Desktop QR</Text>
            </Pressable>
          </>
        ) : (
          <>
            {!scannerOpen ? (
              <Pressable style={styles.primaryBtn} onPress={() => void handleOpenScanner()}>
                <Text style={styles.primaryBtnText}>Scan Desktop Pairing QR</Text>
              </Pressable>
            ) : (
              <View style={styles.cameraWrap}>
                <CameraView
                  style={styles.camera}
                  barcodeScannerSettings={{ barcodeTypes: ["qr"] }}
                  onBarcodeScanned={(event: { data: string }) => handleParsedQr(event.data)}
                />
                <Pressable style={styles.cancelBtn} onPress={() => setScannerOpen(false)}>
                  <Text style={styles.btnText}>Close Scanner</Text>
                </Pressable>
              </View>
            )}

            <TextInput
              style={styles.input}
              value={manualInput}
              onChangeText={setManualInput}
              placeholder="Or paste pairing JSON payload..."
              placeholderTextColor={colors.textDim}
              autoCapitalize="none"
              autoCorrect={false}
            />
            <Pressable
              style={[styles.secondaryBtn, !manualInput.trim() && styles.btnDisabled]}
              onPress={() => handleParsedQr(manualInput)}
              disabled={!manualInput.trim()}
            >
              <Text style={styles.btnText}>Verify Pairing Payload</Text>
            </Pressable>
          </>
        )}

        {statusMessage && <Text style={styles.success}>{statusMessage}</Text>}
        {error && <Text style={styles.error}>{error}</Text>}
      </View>

      {/* 3. Bottom Section: Compact Collapsible Hardware Keys Summary Card (Opus M2) */}
      <View style={styles.card}>
        <Pressable
          style={styles.collapseHeader}
          onPress={() => setHwKeysExpanded((prev) => !prev)}
        >
          <Text style={[styles.sectionTitle, styles.sectionTitleInline]}>
            THIS DEVICE HARDWARE KEYS (PUBLIC ONLY)
          </Text>
          <Text style={styles.chevron}>{hwKeysExpanded ? "▾" : "▸"}</Text>
        </Pressable>

        {hwKeysExpanded && (
          <View style={styles.hwKeysBody}>
            {deviceKeys ? (
              <>
                <Text style={styles.mono}>
                  <Text style={styles.monoLabel}>Device ID: </Text>
                  {deviceKeys.device_id}
                </Text>
                <Text style={styles.mono}>
                  <Text style={styles.monoLabel}>Backend: </Text>
                  {deviceKeys.key_storage_backend} (
                  {deviceKeys.hardware_backed ? "Hardware-Backed" : "TEE Fallback"})
                </Text>
                <Text style={styles.mono}>
                  <Text style={styles.monoLabel}>P-256 Approval Pub: </Text>
                  {deviceKeys.approval_pub_p256_b64.slice(0, 24)}…
                </Text>
                <Text style={styles.mono}>
                  <Text style={styles.monoLabel}>Ed25519 Identity Pub: </Text>
                  {deviceKeys.ed25519_pub_b64.slice(0, 24)}…
                </Text>
                <Text style={styles.hint}>
                  Private keys remain locked inside Secure Enclave / StrongBox & Keychain/Keystore
                  and never cross the JS bridge.
                </Text>
              </>
            ) : (
              <Text style={styles.hint}>
                Initializing hardware P-256 + Ed25519/X25519 keys via WaylodeCrypto native module…
              </Text>
            )}
          </View>
        )}
      </View>

      {/* 4. Paired Devices & Revocation UI */}
      <View style={styles.card}>
        <Text style={styles.sectionTitle}>
          PAIRED DEVICES ({state.pairedDevices.length})
        </Text>
        {state.pairedDevices.length === 0 ? (
          <Text style={styles.hint}>No paired devices synced yet.</Text>
        ) : (
          state.pairedDevices.map((device) => (
            <View key={device.device_id} style={styles.deviceRow}>
              <View style={styles.deviceInfo}>
                <Text style={styles.deviceName}>
                  {device.name} ({device.kind})
                </Text>
                <Text style={styles.mono}>{device.device_id}</Text>
                <Text style={styles.hint}>
                  {device.revoked ? "REVOKED" : device.hardware_backed ? "Hardware P-256" : "Software/TEE"}
                </Text>
              </View>
              {!device.revoked && (
                <Pressable
                  style={styles.revokeBtn}
                  onPress={() => void revokeDevice(device.device_id)}
                >
                  <Text style={styles.revokeText}>Revoke</Text>
                </Pressable>
              )}
            </View>
          ))
        )}
      </View>
    </ScrollView>
  );
}

const styles = StyleSheet.create({
  screen: { flex: 1, backgroundColor: colors.bg },
  content: { padding: spacing.lg, paddingBottom: 48, gap: spacing.md },
  bannerCard: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.lg,
    padding: spacing.lg,
    flexDirection: "row",
    alignItems: "center",
    justifyContent: "space-between",
    gap: spacing.md,
  },
  bannerInfo: { flex: 1, minWidth: 0, gap: 4 },
  bannerLabel: {
    fontSize: 11,
    fontWeight: "700",
    color: colors.accent,
    letterSpacing: 0.6,
    textTransform: "uppercase",
  },
  statusRow: { flexDirection: "row", alignItems: "center", gap: 8 },
  statusDot: { width: 8, height: 8, borderRadius: 999 },
  statusText: { fontSize: 14, fontWeight: "600", flexShrink: 1 },
  bannerRelay: { fontFamily: "Courier", fontSize: 12, color: colors.textMuted },
  bannerActions: { flexDirection: "row", alignItems: "center", gap: 6 },
  disconnectBtn: {
    paddingHorizontal: 10,
    paddingVertical: 6,
    borderRadius: radii.sm,
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
  },
  disconnectText: { color: colors.text, fontSize: 11, fontWeight: "600" },
  unpairBtn: {
    paddingHorizontal: 10,
    paddingVertical: 6,
    borderRadius: radii.sm,
    backgroundColor: colors.dangerBg,
    borderWidth: 1,
    borderColor: colors.danger,
  },
  unpairText: { color: colors.danger, fontSize: 11, fontWeight: "700" },
  card: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.lg,
    padding: spacing.lg,
  },
  sectionTitle: {
    fontSize: 12,
    fontWeight: "700",
    color: colors.accent,
    letterSpacing: 0.8,
    textTransform: "uppercase",
    marginBottom: spacing.md,
  },
  sectionTitleInline: { marginBottom: 0, flex: 1 },
  collapseHeader: {
    flexDirection: "row",
    alignItems: "center",
    justifyContent: "space-between",
  },
  chevron: { color: colors.textMuted, fontSize: 16, fontWeight: "700", paddingLeft: spacing.sm },
  hwKeysBody: {
    marginTop: spacing.md,
    paddingTop: spacing.sm,
    borderTopWidth: 1,
    borderTopColor: colors.border,
    gap: 4,
  },
  mono: { fontFamily: "Courier", fontSize: 12, color: colors.text, marginBottom: 2 },
  monoLabel: { color: colors.textMuted },
  hint: { fontSize: 12, color: colors.textMuted, marginTop: 4, lineHeight: 17 },
  primaryBtn: {
    backgroundColor: colors.accent,
    paddingVertical: spacing.md,
    borderRadius: radii.sm,
    alignItems: "center",
    marginBottom: spacing.sm,
  },
  primaryBtnText: { color: "#001E2C", fontWeight: "700", fontSize: 14 },
  secondaryBtn: {
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
    paddingVertical: spacing.sm + 2,
    borderRadius: radii.sm,
    alignItems: "center",
    marginTop: spacing.xs,
  },
  scanAnotherBtn: {
    marginTop: spacing.md,
    paddingVertical: spacing.sm + 2,
    paddingHorizontal: spacing.md,
    borderRadius: radii.sm,
    borderWidth: 1,
    borderColor: colors.accent,
    alignItems: "center",
  },
  scanAnotherText: { color: colors.accent, fontWeight: "600", fontSize: 14 },
  cancelBtn: {
    backgroundColor: colors.danger,
    paddingVertical: spacing.sm,
    borderRadius: radii.sm,
    alignItems: "center",
    marginTop: spacing.xs,
  },
  confirmBtn: {
    backgroundColor: "#4EDEA3",
    paddingVertical: spacing.md,
    paddingHorizontal: spacing.lg,
    borderRadius: radii.sm,
    alignItems: "center",
    marginTop: spacing.md,
  },
  confirmBtnText: { color: "#003824", fontWeight: "700", fontSize: 14 },
  btnDisabled: { opacity: 0.5 },
  btnText: { color: colors.text, fontWeight: "700", fontSize: 14 },
  cameraWrap: { marginBottom: spacing.sm },
  camera: { height: 220, borderRadius: radii.md, overflow: "hidden" },
  input: {
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    color: colors.text,
    padding: spacing.sm,
    fontSize: 13,
  },
  safetyBox: {
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.accent,
    borderRadius: radii.lg,
    padding: spacing.lg,
  },
  safetyHeader: { alignItems: "center", gap: 6 },
  safetyTitle: { color: colors.text, fontWeight: "600", fontSize: 14 },
  safetyCode: {
    fontFamily: "Courier",
    fontSize: 28,
    fontWeight: "700",
    color: colors.text,
    letterSpacing: 4,
    paddingVertical: 4,
  },
  safetyMeta: {
    marginTop: spacing.md,
    paddingTop: spacing.md,
    borderTopWidth: 1,
    borderTopColor: colors.border,
    gap: 6,
  },
  metaRow: { flexDirection: "row", justifyContent: "space-between", alignItems: "center", gap: 12 },
  metaLabel: { fontFamily: "Courier", fontSize: 12, color: colors.textMuted },
  metaValue: { fontFamily: "Courier", fontSize: 12, color: colors.text, flexShrink: 1 },
  metaExpiry: { fontFamily: "Courier", fontSize: 12, color: colors.accent, fontWeight: "600" },
  metaExpired: { color: colors.danger },
  success: { color: colors.success, fontSize: 12, marginTop: spacing.sm, fontWeight: "600" },
  error: { color: colors.danger, fontSize: 12, marginTop: spacing.sm },
  deviceRow: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    paddingVertical: spacing.sm,
    borderTopWidth: 1,
    borderTopColor: colors.border,
  },
  deviceInfo: { flex: 1 },
  deviceName: { color: colors.text, fontWeight: "700", fontSize: 14 },
  revokeBtn: {
    backgroundColor: colors.dangerBg,
    borderWidth: 1,
    borderColor: colors.danger,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.xs + 2,
  },
  revokeText: { color: colors.danger, fontWeight: "800", fontSize: 12 },
});
