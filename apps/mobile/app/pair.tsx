import { useState } from "react";
import { Pressable, ScrollView, StyleSheet, Text, TextInput, View } from "react-native";
import { CameraView, useCameraPermissions } from "expo-camera";
import {
  parsePairingQrPayload,
  type PairingQrPayload,
} from "@/protocol/types";
import { useControlPlane } from "@/state/ControlPlaneContext";
import { colors, radii, spacing } from "@/theme/tokens";

export default function PairAndDevicesScreen() {
  const { state, deviceKeys, pairedHost, pairWithBundle, reconnect, unpairHost, revokeDevice } =
    useControlPlane();
  const [permission, requestPermission] = useCameraPermissions();
  const [scannerOpen, setScannerOpen] = useState(false);
  const [manualInput, setManualInput] = useState("");
  const [pendingPair, setPendingPair] = useState<PairingQrPayload | null>(null);
  const [pairingInFlight, setPairingInFlight] = useState(false);
  const [unpairingInFlight, setUnpairingInFlight] = useState(false);
  const [statusMessage, setStatusMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const handleParsedQr = (raw: string) => {
    setError(null);
    setStatusMessage(null);
    try {
      const parsed = parsePairingQrPayload(raw);
      setPendingPair(parsed);
      setScannerOpen(false);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const handleConfirmPairing = async () => {
    if (!pendingPair || pairingInFlight) return;
    setError(null);
    setStatusMessage(null);
    setPairingInFlight(true);
    try {
      const host = await pairWithBundle(pendingPair, pendingPair.safety_code);
      setStatusMessage(
        `Paired with ${host.hostLabel ?? host.hostId} (safety code ${pendingPair.safety_code}). Opening encrypted Noise IK relay tunnel…`,
      );
      setPendingPair(null);
      setManualInput("");
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setPairingInFlight(false);
    }
  };

  const handleUnpair = async () => {
    if (unpairingInFlight) return;
    setError(null);
    setStatusMessage(null);
    setUnpairingInFlight(true);
    try {
      await unpairHost();
      setPendingPair(null);
      setStatusMessage("Unpaired desktop host and cleared native pinned account key.");
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setUnpairingInFlight(false);
    }
  };

  const connectionTone =
    state.connectionState === "connected"
      ? styles.statusBadgeConnected
      : state.connectionState === "revoked"
        ? styles.statusBadgeDanger
        : styles.statusBadgeMuted;

  return (
    <ScrollView style={styles.screen} contentContainerStyle={styles.content}>
      {/* Active Paired Host Status & Controls */}
      <View style={styles.card}>
        <View style={styles.headerRow}>
          <Text style={styles.sectionTitle}>Paired Desktop Host</Text>
          <View style={[styles.statusBadge, connectionTone]}>
            <Text style={styles.statusBadgeText}>{state.connectionState.toUpperCase()}</Text>
          </View>
        </View>
        {pairedHost ? (
          <>
            <Text style={styles.deviceName}>{pairedHost.hostLabel ?? pairedHost.hostId}</Text>
            <Text style={styles.mono}>Host ID: {pairedHost.hostId}</Text>
            {pairedHost.relayUrl && (
              <Text style={styles.mono}>Relay: {pairedHost.relayUrl}</Text>
            )}
            <View style={styles.actionRow}>
              <Pressable
                style={[styles.secondaryBtn, styles.actionBtn]}
                onPress={reconnect}
                disabled={
                  !deviceKeys ||
                  state.connectionState === "connecting" ||
                  state.connectionState === "handshaking" ||
                  unpairingInFlight
                }
              >
                <Text style={styles.btnText}>Reconnect</Text>
              </Pressable>
              <Pressable
                style={[styles.revokeBtn, styles.actionBtn]}
                onPress={() => void handleUnpair()}
                disabled={unpairingInFlight}
              >
                <Text style={styles.revokeText}>
                  {unpairingInFlight ? "Unpairing…" : "Unpair"}
                </Text>
              </Pressable>
            </View>
          </>
        ) : (
          <Text style={styles.hint}>
            Not paired with a desktop host yet. Scan a v2 QR code from Waylode Desktop below.
          </Text>
        )}
      </View>

      {/* Hardware Key Identity Status (Public-Only — Opus M2) */}
      <View style={styles.card}>
        <Text style={styles.sectionTitle}>This Device Hardware Keys (Public Only)</Text>
        {deviceKeys ? (
          <>
            <Text style={styles.mono}>Device ID: {deviceKeys.device_id}</Text>
            <Text style={styles.mono}>
              Backend: {deviceKeys.key_storage_backend} (
              {deviceKeys.hardware_backed ? "Hardware-Backed" : "TEE Fallback"})
            </Text>
            <Text style={styles.mono}>
              P-256 Approval Pub: {deviceKeys.approval_pub_p256_b64.slice(0, 24)}…
            </Text>
            <Text style={styles.mono}>
              Ed25519 Identity Pub: {deviceKeys.ed25519_pub_b64.slice(0, 24)}…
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

      {/* QR Pairing & Safety-Code Verification */}
      <View style={styles.card}>
        <Text style={styles.sectionTitle}>Pair Desktop Host (Safety-Code Verified)</Text>
        {!scannerOpen ? (
          <Pressable
            style={styles.primaryBtn}
            onPress={async () => {
              if (!permission?.granted) {
                await requestPermission();
              }
              setScannerOpen(true);
            }}
          >
            <Text style={styles.btnText}>Scan Desktop Pairing QR</Text>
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
          placeholder="Or paste v2 pairing JSON bundle..."
          placeholderTextColor={colors.textDim}
        />
        <Pressable
          style={styles.secondaryBtn}
          onPress={() => handleParsedQr(manualInput)}
          disabled={!manualInput.trim()}
        >
          <Text style={styles.btnText}>Verify Pairing Payload</Text>
        </Pressable>

        {pendingPair && (
          <View style={styles.safetyBox}>
            <Text style={styles.safetyTitle}>Confirm Locally Derived Safety Code</Text>
            <Text style={styles.safetyCode}>{pendingPair.safety_code}</Text>
            <Text style={styles.mono}>
              Host: {pendingPair.host_label ?? pendingPair.host_id}
            </Text>
            <Text style={styles.mono}>Relay: {pendingPair.relay_url}</Text>
            <Text style={styles.mono}>
              Account Key: {pendingPair.account_identity_pub_ed25519_b64.slice(0, 20)}…
            </Text>
            <Text style={styles.hint}>
              Derived locally from the host X25519 key and account Ed25519 identity key.
            </Text>
            {pairedHost && (
              <Text style={styles.error}>
                Unpair your current desktop host before pairing a new host.
              </Text>
            )}
            <Pressable
              style={styles.confirmBtn}
              disabled={pairingInFlight || !deviceKeys || Boolean(pairedHost)}
              onPress={() => void handleConfirmPairing()}
            >
              <Text style={styles.btnText}>
                {pairingInFlight
                  ? "Completing Pairing…"
                  : "Safety Code Matches — Complete Pairing"}
              </Text>
            </Pressable>
          </View>
        )}

        {statusMessage && <Text style={styles.success}>{statusMessage}</Text>}
        {error && <Text style={styles.error}>{error}</Text>}
      </View>

      {/* Paired Devices & Revocation UI */}
      <View style={styles.card}>
        <Text style={styles.sectionTitle}>
          Paired Devices ({state.pairedDevices.length})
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
  content: { padding: spacing.lg, paddingBottom: 48 },
  card: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.md,
    marginBottom: spacing.md,
  },
  sectionTitle: {
    fontSize: 12,
    fontWeight: "800",
    color: colors.accent,
    textTransform: "uppercase",
    marginBottom: spacing.sm,
  },
  mono: { fontFamily: "Courier", fontSize: 12, color: colors.text, marginBottom: 3 },
  hint: { fontSize: 12, color: colors.textMuted, marginTop: 4, lineHeight: 17 },
  primaryBtn: {
    backgroundColor: colors.accent,
    paddingVertical: spacing.md,
    borderRadius: radii.sm,
    alignItems: "center",
    marginBottom: spacing.sm,
  },
  secondaryBtn: {
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
    paddingVertical: spacing.sm + 2,
    borderRadius: radii.sm,
    alignItems: "center",
    marginTop: spacing.xs,
  },
  cancelBtn: {
    backgroundColor: colors.danger,
    paddingVertical: spacing.sm,
    borderRadius: radii.sm,
    alignItems: "center",
    marginTop: spacing.xs,
  },
  confirmBtn: {
    backgroundColor: colors.success,
    paddingVertical: spacing.md,
    borderRadius: radii.sm,
    alignItems: "center",
    marginTop: spacing.sm,
  },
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
    marginTop: spacing.md,
    backgroundColor: colors.infoBg,
    borderWidth: 1,
    borderColor: colors.info,
    borderRadius: radii.md,
    padding: spacing.md,
  },
  safetyTitle: { color: colors.info, fontWeight: "800", fontSize: 13 },
  safetyCode: {
    fontFamily: "Courier",
    fontSize: 26,
    fontWeight: "800",
    color: colors.text,
    letterSpacing: 4,
    marginVertical: spacing.sm,
  },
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
    alignItems: "center",
    justifyContent: "center",
  },
  revokeText: { color: colors.danger, fontWeight: "800", fontSize: 12 },
  headerRow: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    marginBottom: spacing.xs,
  },
  statusBadge: {
    paddingHorizontal: spacing.sm,
    paddingVertical: 2,
    borderRadius: radii.pill,
    borderWidth: 1,
  },
  statusBadgeConnected: {
    backgroundColor: colors.successBg,
    borderColor: colors.success,
  },
  statusBadgeDanger: {
    backgroundColor: colors.dangerBg,
    borderColor: colors.danger,
  },
  statusBadgeMuted: {
    backgroundColor: colors.surfaceElevated,
    borderColor: colors.border,
  },
  statusBadgeText: {
    color: colors.text,
    fontSize: 10,
    fontWeight: "800",
    letterSpacing: 0.6,
  },
  actionRow: {
    flexDirection: "row",
    gap: spacing.sm,
    marginTop: spacing.sm,
  },
  actionBtn: {
    flex: 1,
    marginTop: 0,
  },
});
