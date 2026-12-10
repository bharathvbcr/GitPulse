import { useEffect, useState } from "react";
import { ActivityIndicator, Pressable, ScrollView, StyleSheet, Text, TextInput, View } from "react-native";
import { CameraView, useCameraPermissions } from "expo-camera";
import { WaylodeCrypto } from "@waylode/crypto";
import {
  parsePairingQrPayload,
  type PairingQrPayload,
} from "@/protocol/types";
import {
  deriveRelayHeaderStatus,
  useControlPlane,
  type PairingFlowPhase,
} from "@/state/ControlPlaneContext";
import { colors, radii, spacing } from "@/theme/tokens";

interface VerifiedPendingPair {
  readonly payload: PairingQrPayload;
  readonly derivedSafetyCode: string;
}

const PROGRESS_LABELS: Readonly<Record<PairingFlowPhase, string>> = {
  idle: "",
  publishing_key: "Registering device X25519 key with relay…",
  submitting_enrolment: "Submitting pairing enrolment to relay…",
  awaiting_approval: "Waiting for approval on Desktop host…",
  pinning_keys: "Pinning Account IdentityKey & certificates in hardware storage…",
  connecting: "Opening Noise IK encrypted tunnel…",
  paired: "Paired and connected to Desktop host.",
  error: "",
};

const IN_PROGRESS_PHASES = new Set<PairingFlowPhase>([
  "publishing_key",
  "submitting_enrolment",
  "awaiting_approval",
  "pinning_keys",
  "connecting",
]);

export default function PairAndDevicesScreen() {
  const {
    state,
    deviceKeys,
    pairedHost,
    pairingStatus,
    confirmPairing,
    cancelPairing,
    unpairHost,
    revokeDevice,
  } = useControlPlane();
  const [permission, requestPermission] = useCameraPermissions();
  const [scannerOpen, setScannerOpen] = useState(false);
  const [manualInput, setManualInput] = useState("");
  const [pendingPair, setPendingPair] = useState<VerifiedPendingPair | null>(null);
  const [derivingCode, setDerivingCode] = useState(false);
  const [unpairing, setUnpairing] = useState(false);
  const [statusMessage, setStatusMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const isEnrolling = IN_PROGRESS_PHASES.has(pairingStatus.phase);
  const headerStatus = deriveRelayHeaderStatus(pairedHost, state.connectionState);

  // Stop any in-flight enrolment polling cleanly if the user navigates away.
  useEffect(() => {
    return () => {
      cancelPairing();
    };
  }, [cancelPairing]);

  const handleParsedQr = async (raw: string) => {
    setError(null);
    setStatusMessage(null);
    if (!deviceKeys) {
      setError("Device hardware keys are still initializing. Please wait and try again.");
      return;
    }
    setDerivingCode(true);
    try {
      const parsed = parsePairingQrPayload(raw);
      const derivedSafetyCode = await WaylodeCrypto.derivePairingSafetyCode(
        parsed.host_x25519_pub_b64,
        deviceKeys.x25519_pub_b64,
      );
      const verified = parsePairingQrPayload(raw, Date.now(), {
        derivedSafetyCode,
      });
      setPendingPair({ payload: verified, derivedSafetyCode });
      setScannerOpen(false);
    } catch (e) {
      setPendingPair(null);
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setDerivingCode(false);
    }
  };

  const handleConfirmPairing = async () => {
    if (!pendingPair) return;
    setError(null);
    setStatusMessage(null);
    try {
      const host = await confirmPairing(
        pendingPair.payload,
        pendingPair.derivedSafetyCode,
      );
      setPendingPair(null);
      setManualInput("");
      setStatusMessage(
        `Paired with ${host.hostLabel ?? host.hostId}. Opening Noise IK tunnel…`,
      );
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const handleUnpair = async () => {
    setError(null);
    setStatusMessage(null);
    setUnpairing(true);
    try {
      await unpairHost();
      setPendingPair(null);
      setStatusMessage("Unpaired desktop host and cleared pinned Account IdentityKey.");
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setUnpairing(false);
    }
  };

  return (
    <ScrollView style={styles.screen} contentContainerStyle={styles.content}>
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

      {/* Paired Host Status Card */}
      {pairedHost ? (
        <View style={styles.card}>
          <Text style={styles.sectionTitle}>Paired Desktop Host</Text>
          <Text style={styles.deviceName}>{pairedHost.hostLabel ?? pairedHost.hostId}</Text>
          <Text style={styles.mono}>Host ID: {pairedHost.hostId}</Text>
          {pairedHost.relayUrl && (
            <Text style={styles.mono}>Relay: {pairedHost.relayUrl}</Text>
          )}
          <Text style={styles.mono}>Tunnel State: {headerStatus}</Text>
          <Text style={styles.hint}>
            Account IdentityKey and host DeviceCertificate v2 are pinned in hardware-backed storage.
            Unpair first before pairing a different desktop host.
          </Text>
          <Pressable
            style={[styles.cancelBtn, unpairing && styles.disabledBtn]}
            disabled={unpairing}
            onPress={() => void handleUnpair()}
          >
            <Text style={styles.btnText}>
              {unpairing ? "Unpairing…" : "Unpair Desktop Host"}
            </Text>
          </Pressable>
          {statusMessage && <Text style={styles.success}>{statusMessage}</Text>}
          {error && <Text style={styles.error}>{error}</Text>}
        </View>
      ) : (
        /* QR Pairing & Safety-Code Verification */
        <View style={styles.card}>
          <Text style={styles.sectionTitle}>Pair Desktop Host (Safety-Code Verified)</Text>
          {state.connectionState === "revoked" && (
            <Text style={styles.error}>
              Previous pairing was revoked (close 4003). Pinned keys have been cleared — scan a
              fresh QR code from Desktop to re-pair.
            </Text>
          )}
          {!scannerOpen ? (
            <Pressable
              style={[styles.primaryBtn, isEnrolling && styles.disabledBtn]}
              disabled={isEnrolling}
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
                onBarcodeScanned={(event: { data: string }) => void handleParsedQr(event.data)}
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
            editable={!isEnrolling}
            placeholder="Or paste pairing JSON payload..."
            placeholderTextColor={colors.textDim}
          />
          <Pressable
            style={[
              styles.secondaryBtn,
              (!manualInput.trim() || derivingCode || isEnrolling) && styles.disabledBtn,
            ]}
            onPress={() => void handleParsedQr(manualInput)}
            disabled={!manualInput.trim() || derivingCode || isEnrolling}
          >
            <Text style={styles.btnText}>
              {derivingCode ? "Deriving Safety Code…" : "Verify Pairing Payload"}
            </Text>
          </Pressable>

          {pendingPair && !isEnrolling && (
            <View style={styles.safetyBox}>
              <Text style={styles.safetyTitle}>Confirm Safety Code Matches Desktop</Text>
              <Text style={styles.safetyCode}>{pendingPair.derivedSafetyCode}</Text>
              <Text style={styles.hint}>
                Derived locally from host & mobile X25519 keys via Rust SHA-256.
              </Text>
              <Text style={styles.mono}>Host: {pendingPair.payload.host_id}</Text>
              <Text style={styles.mono}>Relay: {pendingPair.payload.relay_url}</Text>
              <Pressable
                style={styles.confirmBtn}
                onPress={() => void handleConfirmPairing()}
              >
                <Text style={styles.btnText}>Safety Code Matches — Complete Pairing</Text>
              </Pressable>
              <Pressable
                style={styles.secondaryBtn}
                onPress={() => {
                  cancelPairing();
                  setPendingPair(null);
                }}
              >
                <Text style={styles.btnText}>Cancel</Text>
              </Pressable>
            </View>
          )}

          {isEnrolling && (
            <View style={styles.progressBox}>
              <View style={styles.progressRow}>
                <ActivityIndicator color={colors.accent} />
                <Text style={styles.progressText}>
                  {PROGRESS_LABELS[pairingStatus.phase]}
                </Text>
              </View>
              <Pressable
                style={styles.cancelBtn}
                onPress={() => {
                  cancelPairing();
                  setStatusMessage("Pairing cancelled.");
                }}
              >
                <Text style={styles.btnText}>Cancel Pairing</Text>
              </Pressable>
            </View>
          )}

          {statusMessage && <Text style={styles.success}>{statusMessage}</Text>}
          {(error || pairingStatus.error) && (
            <Text style={styles.error}>{error ?? pairingStatus.error}</Text>
          )}
        </View>
      )}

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
  disabledBtn: { opacity: 0.5 },
  progressBox: {
    marginTop: spacing.md,
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.md,
  },
  progressRow: {
    flexDirection: "row",
    alignItems: "center",
    gap: spacing.sm,
    marginBottom: spacing.sm,
  },
  progressText: { color: colors.text, fontSize: 13, fontWeight: "600", flex: 1 },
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
  },
  revokeText: { color: colors.danger, fontWeight: "800", fontSize: 12 },
});
