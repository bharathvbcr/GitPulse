import { useMemo, useState } from "react";
import {
  ActivityIndicator,
  Pressable,
  ScrollView,
  StyleSheet,
  Text,
  TextInput,
  View,
} from "react-native";
import { CameraView, useCameraPermissions } from "expo-camera";
import {
  derivePairingSafetyCode,
  parsePairingQrPayload,
  type PairingQrPayload,
} from "@/protocol/types";
import { useControlPlane } from "@/state/ControlPlaneContext";
import { colors, radii, spacing } from "@/theme/tokens";

type StepVisualState = "completed" | "active" | "pending";

function StepRow({ label, status }: { label: string; status: StepVisualState }) {
  return (
    <View style={styles.stepRow}>
      <View style={styles.stepIconWrap}>
        {status === "completed" ? (
          <View style={styles.stepCheckBadge}>
            <Text style={styles.stepCheckMark}>✓</Text>
          </View>
        ) : status === "active" ? (
          <ActivityIndicator size="small" color={colors.accent} />
        ) : (
          <View style={styles.stepPendingDot} />
        )}
      </View>
      <Text
        style={[
          styles.stepLabel,
          status === "active" && styles.stepLabelActive,
          status === "pending" && styles.stepLabelPending,
        ]}
      >
        {label}
      </Text>
    </View>
  );
}

export default function PairAndDevicesScreen() {
  const {
    state,
    deviceKeys,
    pairedHost,
    pairingStatus,
    pairHost,
    cancelPairing,
    unpairHost,
    revokeDevice,
  } = useControlPlane();
  const [permission, requestPermission] = useCameraPermissions();
  const [scannerOpen, setScannerOpen] = useState(false);
  const [manualInput, setManualInput] = useState("");
  const [pendingPair, setPendingPair] = useState<PairingQrPayload | null>(null);
  const [error, setError] = useState<string | null>(null);

  const isEnrolling =
    pairingStatus.step === "registering" ||
    pairingStatus.step === "awaiting_approval" ||
    pairingStatus.step === "connecting";

  const derivedSafetyCode = useMemo(() => {
    if (!pendingPair) return pairingStatus.safetyCode ?? null;
    try {
      return derivePairingSafetyCode(pendingPair.host_id, pendingPair.host_x25519_pub_b64);
    } catch {
      return null;
    }
  }, [pendingPair, pairingStatus.safetyCode]);

  const handleParsedQr = (raw: string) => {
    setError(null);
    try {
      const parsed = parsePairingQrPayload(raw);
      setPendingPair(parsed);
      setScannerOpen(false);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const handleStartEnrollment = async () => {
    if (!pendingPair) return;
    setError(null);
    try {
      await pairHost(pendingPair);
      setPendingPair(null);
      setManualInput("");
    } catch (e) {
      if (e instanceof Error && e.message === "Pairing cancelled.") {
        return;
      }
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const handleCancel = () => {
    cancelPairing();
    setPendingPair(null);
    setError(null);
  };

  const step1State: StepVisualState =
    pairingStatus.step === "registering"
      ? "active"
      : pairingStatus.step === "awaiting_approval" ||
          pairingStatus.step === "connecting" ||
          pairingStatus.step === "connected"
        ? "completed"
        : "pending";

  const step2State: StepVisualState =
    pairingStatus.step === "awaiting_approval"
      ? "active"
      : pairingStatus.step === "connecting" || pairingStatus.step === "connected"
        ? "completed"
        : "pending";

  const step3State: StepVisualState =
    pairingStatus.step === "connecting"
      ? "active"
      : pairingStatus.step === "connected"
        ? "completed"
        : "pending";

  const connectionTone =
    state.connectionState === "connected"
      ? colors.success
      : state.connectionState === "revoked"
        ? colors.danger
        : colors.accent;

  const activeError = error ?? (pairingStatus.step === "error" ? pairingStatus.error ?? null : null);

  return (
    <ScrollView style={styles.screen} contentContainerStyle={styles.content}>
      {/* 1. Hardware Key Identity Card (Public-Only — Opus M2) */}
      <View style={styles.card}>
        <Text style={styles.sectionTitle}>This Device Hardware Keys (Public Only)</Text>
        {deviceKeys ? (
          <>
            <View style={styles.kvBox}>
              <View style={styles.kvRow}>
                <Text style={styles.kvLabel}>Device ID</Text>
                <Text style={styles.kvValue} numberOfLines={1}>
                  {deviceKeys.device_id}
                </Text>
              </View>
              <View style={styles.kvDivider} />
              <View style={styles.kvRow}>
                <Text style={styles.kvLabel}>Backend</Text>
                <Text style={styles.kvValueRight}>
                  {deviceKeys.key_storage_backend} (
                  {deviceKeys.hardware_backed ? "Hardware-Backed" : "TEE Fallback"})
                </Text>
              </View>
            </View>
            <Text style={styles.hint}>
              Private keys stay in Secure Enclave / StrongBox and never cross the JS bridge.
            </Text>
          </>
        ) : (
          <Text style={styles.hint}>
            Initializing hardware P-256 + Ed25519/X25519 keys via WaylodeCrypto native module…
          </Text>
        )}
      </View>

      {/* Active Paired Desktop Host Status Card */}
      {pairedHost && !isEnrolling && (
        <View style={styles.card}>
          <View style={styles.cardHeaderRow}>
            <Text style={styles.sectionTitleNoMargin}>Active Paired Host</Text>
            <View style={[styles.statusPill, { borderColor: connectionTone }]}>
              <View style={[styles.statusDot, { backgroundColor: connectionTone }]} />
              <Text style={[styles.statusText, { color: connectionTone }]}>
                {state.connectionState}
              </Text>
            </View>
          </View>
          <View style={styles.kvBox}>
            <View style={styles.kvRow}>
              <Text style={styles.kvLabel}>Host</Text>
              <Text style={styles.kvValue} numberOfLines={1}>
                {pairedHost.hostLabel ?? pairedHost.hostId}
              </Text>
            </View>
            <View style={styles.kvDivider} />
            <View style={styles.kvRow}>
              <Text style={styles.kvLabel}>Host ID</Text>
              <Text style={styles.kvValue} numberOfLines={1}>
                {pairedHost.hostId}
              </Text>
            </View>
            {pairedHost.relayUrl && (
              <>
                <View style={styles.kvDivider} />
                <View style={styles.kvRow}>
                  <Text style={styles.kvLabel}>Relay</Text>
                  <Text style={styles.kvValueAccent} numberOfLines={1}>
                    {pairedHost.relayUrl}
                  </Text>
                </View>
              </>
            )}
          </View>
          <Pressable
            style={styles.unpairBtn}
            onPress={() => {
              void unpairHost();
            }}
          >
            <Text style={styles.revokeText}>Unpair Host</Text>
          </Pressable>
        </View>
      )}

      {/* 2. QR Pairing & Safety-Code Verification Card */}
      <View style={styles.card}>
        <Text style={styles.sectionTitle}>Pair Desktop Host (Safety-Code Verified)</Text>

        {!pendingPair && !isEnrolling && (
          <>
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
                <Text style={styles.primaryBtnText}>Scan Desktop Pairing QR</Text>
              </Pressable>
            ) : (
              <View style={styles.cameraWrap}>
                <CameraView
                  style={styles.camera}
                  barcodeScannerSettings={{ barcodeTypes: ["qr"] }}
                  onBarcodeScanned={(event: { data: string }) => handleParsedQr(event.data)}
                />
                <Pressable style={styles.cancelOutlineBtn} onPress={() => setScannerOpen(false)}>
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

        {(pendingPair || isEnrolling) && (
          <View style={styles.safetyBox}>
            <View style={styles.safetyHeader}>
              <Text style={styles.safetyTitle}>Confirm Safety Code Matches Desktop</Text>
              <Text style={styles.safetyCode}>{derivedSafetyCode ?? "--- ---"}</Text>
              <Text style={styles.safetySubtitle}>Derived locally from host X25519 key</Text>
            </View>

            <View style={styles.kvBoxDark}>
              <View style={styles.kvRow}>
                <Text style={styles.kvMonoLabel}>Host:</Text>
                <Text style={styles.kvValue} numberOfLines={1}>
                  {pendingPair?.host_id ?? pairingStatus.hostId ?? "unknown"}
                </Text>
              </View>
              <View style={styles.kvDivider} />
              <View style={styles.kvRow}>
                <Text style={styles.kvMonoLabel}>Relay:</Text>
                <Text style={styles.kvValueAccent} numberOfLines={1}>
                  {pendingPair?.relay_url ?? pairingStatus.relayUrl ?? ""}
                </Text>
              </View>
            </View>

            {isEnrolling || pairingStatus.step === "connected" ? (
              <View style={styles.stepsContainer}>
                <StepRow label="Device & X25519 key registered" status={step1State} />
                <StepRow label="Waiting for desktop host approval..." status={step2State} />
                <StepRow label="Open encrypted Noise IK tunnel" status={step3State} />
              </View>
            ) : (
              <Pressable
                style={[styles.confirmBtn, !deviceKeys && styles.btnDisabled]}
                onPress={() => void handleStartEnrollment()}
                disabled={!deviceKeys}
              >
                <Text style={styles.confirmBtnText}>
                  {pairingStatus.step === "error"
                    ? "Retry Pairing"
                    : "Safety Code Matches — Complete Pairing"}
                </Text>
              </Pressable>
            )}

            <Pressable style={styles.cancelOutlineBtn} onPress={handleCancel}>
              <Text style={styles.btnText}>Cancel Pairing</Text>
            </Pressable>
          </View>
        )}

        {activeError && <Text style={styles.error}>{activeError}</Text>}
      </View>

      {/* 3. Paired Devices & Revocation Card */}
      <View style={styles.card}>
        <Text style={styles.sectionTitle}>
          Paired Devices ({state.pairedDevices.length})
        </Text>
        {state.pairedDevices.length === 0 ? (
          <Text style={styles.hint}>No paired devices synced yet.</Text>
        ) : (
          state.pairedDevices.map((device) => (
            <View key={device.device_id} style={styles.deviceCard}>
              <View style={styles.deviceInfo}>
                <Text style={styles.deviceName} numberOfLines={1}>
                  {device.name} ({device.kind})
                </Text>
                <Text style={styles.mono} numberOfLines={1}>
                  {device.device_id}
                </Text>
                <Text style={styles.deviceMeta}>
                  {device.revoked
                    ? "REVOKED"
                    : device.hardware_backed
                      ? "Hardware P-256"
                      : "Software/TEE"}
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
  card: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.lg,
    padding: spacing.lg,
    gap: spacing.md,
  },
  cardHeaderRow: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    gap: spacing.sm,
  },
  sectionTitle: {
    fontSize: 12,
    fontWeight: "700",
    color: colors.accent,
    textTransform: "uppercase",
    letterSpacing: 0.8,
  },
  sectionTitleNoMargin: {
    fontSize: 12,
    fontWeight: "700",
    color: colors.accent,
    textTransform: "uppercase",
    letterSpacing: 0.8,
  },
  kvBox: {
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.md,
    gap: spacing.sm,
  },
  kvBoxDark: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.md,
    gap: spacing.sm,
  },
  kvRow: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    gap: spacing.sm,
  },
  kvDivider: {
    height: 1,
    backgroundColor: colors.border,
    opacity: 0.6,
  },
  kvLabel: {
    fontSize: 13,
    color: colors.textMuted,
  },
  kvMonoLabel: {
    fontFamily: "Courier",
    fontSize: 12,
    color: colors.textMuted,
  },
  kvValue: {
    fontFamily: "Courier",
    fontSize: 12,
    color: colors.text,
    flexShrink: 1,
    textAlign: "right",
  },
  kvValueRight: {
    fontFamily: "Courier",
    fontSize: 12,
    color: colors.text,
    flex: 1,
    textAlign: "right",
  },
  kvValueAccent: {
    fontFamily: "Courier",
    fontSize: 12,
    color: colors.accent,
    flexShrink: 1,
    textAlign: "right",
  },
  mono: { fontFamily: "Courier", fontSize: 12, color: colors.textMuted },
  hint: { fontSize: 12, color: colors.textMuted, lineHeight: 17 },
  statusPill: {
    flexDirection: "row",
    alignItems: "center",
    gap: 6,
    borderWidth: 1,
    borderRadius: radii.pill,
    paddingHorizontal: spacing.sm + 2,
    paddingVertical: 3,
  },
  statusDot: {
    width: 7,
    height: 7,
    borderRadius: 4,
  },
  statusText: {
    fontSize: 11,
    fontWeight: "700",
    textTransform: "uppercase",
  },
  primaryBtn: {
    backgroundColor: colors.accent,
    minHeight: 44,
    paddingVertical: spacing.md,
    borderRadius: radii.md,
    alignItems: "center",
    justifyContent: "center",
  },
  primaryBtnText: {
    color: colors.bg,
    fontWeight: "700",
    fontSize: 14,
  },
  secondaryBtn: {
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
    minHeight: 44,
    paddingVertical: spacing.sm + 2,
    borderRadius: radii.md,
    alignItems: "center",
    justifyContent: "center",
  },
  cancelOutlineBtn: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    minHeight: 44,
    paddingVertical: spacing.sm + 2,
    borderRadius: radii.md,
    alignItems: "center",
    justifyContent: "center",
  },
  confirmBtn: {
    backgroundColor: colors.success,
    minHeight: 44,
    paddingVertical: spacing.md,
    borderRadius: radii.md,
    alignItems: "center",
    justifyContent: "center",
  },
  confirmBtnText: {
    color: colors.bg,
    fontWeight: "700",
    fontSize: 14,
  },
  unpairBtn: {
    backgroundColor: colors.dangerBg,
    borderWidth: 1,
    borderColor: colors.danger,
    minHeight: 40,
    borderRadius: radii.md,
    alignItems: "center",
    justifyContent: "center",
  },
  btnDisabled: {
    opacity: 0.5,
  },
  btnText: { color: colors.text, fontWeight: "600", fontSize: 14 },
  cameraWrap: { gap: spacing.sm },
  camera: { height: 220, borderRadius: radii.md, overflow: "hidden" },
  input: {
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    color: colors.text,
    padding: spacing.md,
    fontSize: 13,
  },
  safetyBox: {
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.accent,
    borderRadius: radii.lg,
    padding: spacing.lg,
    gap: spacing.md,
  },
  safetyHeader: {
    alignItems: "center",
    gap: spacing.xs,
  },
  safetyTitle: {
    color: colors.text,
    fontWeight: "600",
    fontSize: 14,
    textAlign: "center",
  },
  safetyCode: {
    fontFamily: "Courier",
    fontSize: 32,
    fontWeight: "700",
    color: colors.accent,
    letterSpacing: 4,
    paddingVertical: spacing.xs,
  },
  safetySubtitle: {
    fontSize: 11,
    color: colors.textMuted,
    textAlign: "center",
  },
  stepsContainer: {
    gap: spacing.md,
    paddingVertical: spacing.xs,
  },
  stepRow: {
    flexDirection: "row",
    alignItems: "center",
    gap: spacing.md,
  },
  stepIconWrap: {
    width: 20,
    height: 20,
    alignItems: "center",
    justifyContent: "center",
  },
  stepCheckBadge: {
    width: 18,
    height: 18,
    borderRadius: 9,
    backgroundColor: colors.success,
    alignItems: "center",
    justifyContent: "center",
  },
  stepCheckMark: {
    color: colors.bg,
    fontSize: 11,
    fontWeight: "800",
  },
  stepPendingDot: {
    width: 16,
    height: 16,
    borderRadius: 8,
    borderWidth: 1.5,
    borderColor: colors.textDim,
  },
  stepLabel: {
    fontSize: 14,
    color: colors.text,
    flex: 1,
  },
  stepLabelActive: {
    color: colors.accent,
    fontWeight: "600",
  },
  stepLabelPending: {
    color: colors.textMuted,
  },
  error: { color: colors.danger, fontSize: 12, lineHeight: 17 },
  deviceCard: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    gap: spacing.md,
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.md,
  },
  deviceInfo: { flex: 1, gap: 2 },
  deviceName: { color: colors.text, fontWeight: "600", fontSize: 15 },
  deviceMeta: { fontSize: 11, color: colors.textDim },
  revokeBtn: {
    backgroundColor: colors.dangerBg,
    borderWidth: 1,
    borderColor: colors.danger,
    borderRadius: radii.md,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm,
  },
  revokeText: { color: colors.danger, fontWeight: "700", fontSize: 13 },
});
