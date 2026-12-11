import { useState } from "react";
import {
  ActivityIndicator,
  Platform,
  Pressable,
  ScrollView,
  StyleSheet,
  Text,
  TextInput,
  View,
} from "react-native";
import { CameraView, useCameraPermissions } from "expo-camera";
import type { EnrollmentStep, VerifiedPairingQr } from "@waylode/crypto";
import { useControlPlane } from "@/state/ControlPlaneContext";
import { radii, spacing } from "@/theme/tokens";

const STITCH = {
  bg: "#0F131C",
  surfaceLow: "#181B25",
  surface: "#1C1F29",
  surfaceLowest: "#0A0E17",
  surfaceHigh: "#262A34",
  outlineVariant: "#3E484F",
  primary: "#8ED5FF",
  onPrimaryFixedVariant: "#004C69",
  secondary: "#4EDEA3",
  onSecondary: "#003824",
  onSurface: "#DFE2EF",
  onSurfaceVariant: "#BDC8D1",
  danger: "#FFB4AB",
  dangerBg: "#450A0A",
} as const;

const ENROLLMENT_STEP_LABELS: Record<EnrollmentStep, string> = {
  verifying_qr: "Verifying QR payload in Rust runtime…",
  registering_device: "Registering device with relay (POST /v1/devices)…",
  publishing_enc_key: "Publishing X25519 key (PUT /v1/devices/me/enc-key)…",
  creating_enrolment: "Creating enrolment (POST /v1/enrolments)…",
  awaiting_approval: "Fetching DeviceCertificate v2 (GET /v1/enrolments/self)…",
  verifying_certificate: "Validating DeviceCertificate v2 in Rust…",
  saving_keychain: "Persisting PairedRelayHost in native Keychain…",
  enrolled: "Saved to native Keychain & connecting Noise IK tunnel",
};

function formatRelayHost(url: string): string {
  try {
    return new URL(url).host;
  } catch {
    return url;
  }
}

export default function PairAndDevicesScreen() {
  const {
    state,
    deviceKeys,
    pairedHost,
    verifyPairingQr,
    completeEnrollment,
    unpairHost,
    revokeDevice,
  } = useControlPlane();
  const [permission, requestPermission] = useCameraPermissions();
  const [scannerOpen, setScannerOpen] = useState(false);
  const [manualInput, setManualInput] = useState("");
  const [pendingRawQr, setPendingRawQr] = useState<string | null>(null);
  const [pendingPair, setPendingPair] = useState<VerifiedPairingQr | null>(null);
  const [enrollmentStep, setEnrollmentStep] = useState<EnrollmentStep | null>(null);
  const [statusMessage, setStatusMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const storageLabel = Platform.OS === "android" ? "Android Keystore" : "iOS Keychain";
  const isEnrolling = enrollmentStep !== null && enrollmentStep !== "enrolled";

  const handleVerifyQr = async (raw: string) => {
    const trimmed = raw.trim();
    if (!trimmed) return;
    setError(null);
    setStatusMessage(null);
    setEnrollmentStep("verifying_qr");
    try {
      // Raw QR string goes straight to Rust UniFFI; JS never parses or trusts safety_code.
      const verified = await verifyPairingQr(trimmed);
      setPendingRawQr(trimmed);
      setPendingPair(verified);
      setScannerOpen(false);
      setEnrollmentStep(null);
    } catch (e) {
      setEnrollmentStep(null);
      setPendingPair(null);
      setPendingRawQr(null);
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const handleCompleteEnrollment = async () => {
    if (!pendingPair || !pendingRawQr || isEnrolling) return;
    setError(null);
    setStatusMessage(null);
    setEnrollmentStep("registering_device");
    try {
      const summary = await completeEnrollment({
        raw_qr_payload: pendingRawQr,
        device_name: deviceKeys?.device_id,
      });
      setEnrollmentStep("enrolled");
      setStatusMessage(
        `Enrolled ${summary.host_label} (${summary.safety_code}) in ${storageLabel}. Noise IK tunnel connecting.`,
      );
      setPendingPair(null);
      setPendingRawQr(null);
      setManualInput("");
    } catch (e) {
      setEnrollmentStep(null);
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const handleDiscardPayload = () => {
    setPendingPair(null);
    setPendingRawQr(null);
    setEnrollmentStep(null);
    setError(null);
  };

  const handleUnpair = async () => {
    setError(null);
    try {
      await unpairHost();
      setStatusMessage(`Cleared paired host from ${storageLabel}.`);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const pairedCount = (pairedHost ? 1 : 0) + state.pairedDevices.length;

  return (
    <ScrollView style={styles.screen} contentContainerStyle={styles.content}>
      {/* Native Keychain & Trust Manager Header Card */}
      <View style={styles.trustCard}>
        <View style={styles.rowBetween}>
          <Text style={styles.eyebrow}>NATIVE KEYCHAIN & TRUST MANAGER</Text>
          <View style={styles.activePill}>
            <View style={styles.activeDot} />
            <Text style={styles.activePillText}>
              {deviceKeys ? "Active" : "Initializing"}
            </Text>
          </View>
        </View>

        <View style={styles.enclaveRow}>
          <Text style={styles.enclaveTitle}>
            {deviceKeys
              ? deviceKeys.hardware_backed
                ? "Hardware-Backed Enclave Active"
                : "Native TEE Keystore Active"
              : "Initializing Native Enclave…"}
          </Text>
          <View style={styles.deviceIdBadge}>
            <Text style={styles.deviceIdText} numberOfLines={1}>
              {deviceKeys?.device_id ?? "pending"}
            </Text>
          </View>
        </View>

        <Text style={styles.bodyMuted}>
          Pairing, certificate verification, and storage managed natively
        </Text>
      </View>

      {/* QR Scan & Manual Payload Verification Controls */}
      <View style={styles.trustCard}>
        <View style={styles.rowBetween}>
          <Text style={styles.eyebrow}>PAIR DESKTOP HOST</Text>
          <Text style={styles.storageTag}>{storageLabel}</Text>
        </View>

        {!scannerOpen ? (
          <Pressable
            style={styles.scanBtn}
            onPress={async () => {
              if (!permission?.granted) {
                await requestPermission();
              }
              setScannerOpen(true);
            }}
          >
            <Text style={styles.scanBtnText}>Scan Desktop Pairing QR</Text>
          </Pressable>
        ) : (
          <View style={styles.cameraWrap}>
            <CameraView
              style={styles.camera}
              barcodeScannerSettings={{ barcodeTypes: ["qr"] }}
              onBarcodeScanned={(event: { data: string }) => {
                void handleVerifyQr(event.data);
              }}
            />
            <Pressable style={styles.cancelBtn} onPress={() => setScannerOpen(false)}>
              <Text style={styles.cancelBtnText}>Close Scanner</Text>
            </Pressable>
          </View>
        )}

        <TextInput
          style={styles.input}
          value={manualInput}
          onChangeText={setManualInput}
          placeholder="Or paste raw desktop pairing QR payload…"
          placeholderTextColor={STITCH.onSurfaceVariant}
          autoCapitalize="none"
          autoCorrect={false}
        />
        <Pressable
          style={[styles.secondaryBtn, !manualInput.trim() && styles.disabledBtn]}
          onPress={() => void handleVerifyQr(manualInput)}
          disabled={!manualInput.trim() || isEnrolling}
        >
          <Text style={styles.secondaryBtnText}>Verify in Native Runtime</Text>
        </Pressable>
      </View>

      {/* Elevated Native Safety-Code Verification Sheet Card */}
      {pendingPair && (
        <View style={styles.verificationSheet}>
          <View style={styles.sheetHeader}>
            <Text style={styles.eyebrow}>NATIVE SAFETY-CODE VERIFICATION</Text>
            <View style={styles.verifiedStrip}>
              <Text style={styles.verifiedStripText}>
                Verified from Host X25519 Key in Native Runtime
              </Text>
            </View>
          </View>

          <View style={styles.safetyCodeBand}>
            <Text style={styles.safetyCodeLabel}>SAFETY CODE</Text>
            <Text style={styles.safetyCodeValue} selectable>
              {pendingPair.safety_code}
            </Text>
          </View>

          <View style={styles.kvGrid}>
            <View style={styles.kvCell}>
              <Text style={styles.kvLabel}>Desktop Host</Text>
              <Text style={styles.kvValue} numberOfLines={1}>
                {pendingPair.host_label ?? pendingPair.host_id}
              </Text>
            </View>
            <View style={styles.kvCell}>
              <Text style={styles.kvLabel}>Relay</Text>
              <Text style={styles.kvValue} numberOfLines={1}>
                {formatRelayHost(pendingPair.relay_url)}
              </Text>
            </View>
            <View style={styles.kvCell}>
              <Text style={styles.kvLabel}>Certificate</Text>
              <Text style={styles.kvValue} numberOfLines={1}>
                DeviceCertificate v2
              </Text>
            </View>
            <View style={styles.kvCell}>
              <Text style={styles.kvLabel}>Storage</Text>
              <Text style={styles.kvValue} numberOfLines={1}>
                {storageLabel}
              </Text>
            </View>
          </View>

          {enrollmentStep && (
            <View style={styles.stepBanner}>
              {isEnrolling && <ActivityIndicator size="small" color={STITCH.primary} />}
              <Text style={styles.stepBannerText}>
                {ENROLLMENT_STEP_LABELS[enrollmentStep]}
              </Text>
            </View>
          )}

          <View style={styles.sheetFooter}>
            <Pressable
              style={[styles.enrollBtn, isEnrolling && styles.disabledBtn]}
              onPress={() => void handleCompleteEnrollment()}
              disabled={isEnrolling}
            >
              <Text style={styles.enrollBtnText}>
                {isEnrolling
                  ? "Enrolling in Native Runtime…"
                  : `Enroll & Save to ${Platform.OS === "android" ? "Keystore" : "Keychain"}`}
              </Text>
            </Pressable>
            <Pressable
              style={styles.discardBtn}
              onPress={handleDiscardPayload}
              disabled={isEnrolling}
            >
              <Text style={styles.discardBtnText}>Discard Payload</Text>
            </Pressable>
          </View>
        </View>
      )}

      {statusMessage && <Text style={styles.success}>{statusMessage}</Text>}
      {error && <Text style={styles.error}>{error}</Text>}

      {/* Hardware-Trusted Paired Host Summary & Paired Devices Card */}
      <View style={styles.trustCard}>
        <View style={styles.rowBetween}>
          <Text style={styles.eyebrow}>PAIRED DEVICES ({pairedCount})</Text>
          {pairedHost && (
            <Text style={styles.connectionTag}>{state.connectionState}</Text>
          )}
        </View>

        {pairedHost ? (
          <View style={styles.pairedHostRow}>
            <View style={styles.deviceInfo}>
              <View style={styles.hostTitleRow}>
                <Text style={styles.hostName}>{pairedHost.host_label}</Text>
                <Text style={styles.verifiedDot}>• Verified</Text>
              </View>
              <Text style={styles.kvValue}>{pairedHost.host_id}</Text>
              <Text style={styles.bodyMuted}>
                {formatRelayHost(pairedHost.relay_url)} · Code {pairedHost.safety_code} ·{" "}
                {pairedHost.storage_backend === "android_keystore"
                  ? "Android Keystore"
                  : "iOS Keychain"}
              </Text>
            </View>
            <Pressable style={styles.revokeBtn} onPress={() => void handleUnpair()}>
              <Text style={styles.revokeText}>Unpair</Text>
            </Pressable>
          </View>
        ) : state.pairedDevices.length === 0 ? (
          <Text style={styles.bodyMuted}>
            No paired desktop host stored in {Platform.OS === "android" ? "Keystore" : "Keychain"}{" "}
            yet.
          </Text>
        ) : null}

        {state.pairedDevices.map((device) => (
          <View key={device.device_id} style={styles.deviceRow}>
            <View style={styles.deviceInfo}>
              <Text style={styles.hostName}>
                {device.name} ({device.kind})
              </Text>
              <Text style={styles.kvValue}>{device.device_id}</Text>
              <Text style={styles.bodyMuted}>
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
        ))}
      </View>
    </ScrollView>
  );
}

const styles = StyleSheet.create({
  screen: { flex: 1, backgroundColor: STITCH.bg },
  content: { padding: spacing.lg, paddingBottom: 48, gap: spacing.lg },
  trustCard: {
    backgroundColor: STITCH.surfaceLow,
    borderWidth: 1,
    borderColor: STITCH.outlineVariant,
    borderRadius: radii.lg,
    padding: spacing.lg,
    gap: spacing.sm + 2,
  },
  rowBetween: {
    flexDirection: "row",
    alignItems: "center",
    justifyContent: "space-between",
    gap: spacing.sm,
  },
  eyebrow: {
    fontSize: 12,
    fontWeight: "600",
    letterSpacing: 1,
    color: STITCH.primary,
    textTransform: "uppercase",
  },
  activePill: {
    flexDirection: "row",
    alignItems: "center",
    gap: 6,
    paddingHorizontal: 10,
    paddingVertical: 3,
    borderRadius: radii.pill,
    backgroundColor: "rgba(78, 222, 163, 0.15)",
    borderWidth: 1,
    borderColor: "rgba(78, 222, 163, 0.3)",
  },
  activeDot: {
    width: 6,
    height: 6,
    borderRadius: 3,
    backgroundColor: STITCH.secondary,
  },
  activePillText: {
    fontSize: 11,
    fontWeight: "600",
    color: STITCH.secondary,
  },
  enclaveRow: {
    flexDirection: "row",
    alignItems: "center",
    justifyContent: "space-between",
    gap: spacing.sm,
  },
  enclaveTitle: {
    flex: 1,
    fontSize: 16,
    fontWeight: "600",
    color: STITCH.onSurface,
  },
  deviceIdBadge: {
    backgroundColor: STITCH.surfaceLowest,
    borderWidth: 1,
    borderColor: STITCH.outlineVariant,
    borderRadius: radii.sm + 2,
    paddingHorizontal: 10,
    paddingVertical: 4,
    maxWidth: 150,
  },
  deviceIdText: {
    fontFamily: "Courier",
    fontSize: 12,
    fontWeight: "600",
    color: STITCH.onSurface,
  },
  bodyMuted: {
    fontSize: 13,
    lineHeight: 19,
    color: STITCH.onSurfaceVariant,
  },
  storageTag: {
    fontFamily: "Courier",
    fontSize: 11,
    color: STITCH.onSurfaceVariant,
  },
  connectionTag: {
    fontFamily: "Courier",
    fontSize: 11,
    color: STITCH.secondary,
    textTransform: "uppercase",
  },
  scanBtn: {
    backgroundColor: STITCH.surfaceHigh,
    borderWidth: 1,
    borderColor: STITCH.onPrimaryFixedVariant,
    paddingVertical: spacing.md,
    borderRadius: radii.sm + 2,
    alignItems: "center",
  },
  scanBtnText: {
    color: STITCH.primary,
    fontWeight: "600",
    fontSize: 14,
  },
  secondaryBtn: {
    backgroundColor: STITCH.surfaceHigh,
    borderWidth: 1,
    borderColor: STITCH.outlineVariant,
    paddingVertical: spacing.sm + 2,
    borderRadius: radii.sm + 2,
    alignItems: "center",
  },
  secondaryBtnText: {
    color: STITCH.onSurface,
    fontWeight: "600",
    fontSize: 13,
  },
  disabledBtn: {
    opacity: 0.5,
  },
  cameraWrap: { gap: spacing.xs },
  camera: { height: 220, borderRadius: radii.md, overflow: "hidden" },
  cancelBtn: {
    backgroundColor: STITCH.dangerBg,
    borderWidth: 1,
    borderColor: STITCH.danger,
    paddingVertical: spacing.sm,
    borderRadius: radii.sm + 2,
    alignItems: "center",
  },
  cancelBtnText: { color: STITCH.danger, fontWeight: "700", fontSize: 13 },
  input: {
    backgroundColor: STITCH.surfaceLowest,
    borderWidth: 1,
    borderColor: STITCH.outlineVariant,
    borderRadius: radii.sm + 2,
    color: STITCH.onSurface,
    padding: spacing.sm + 2,
    fontFamily: "Courier",
    fontSize: 12,
  },
  verificationSheet: {
    backgroundColor: STITCH.surface,
    borderWidth: 1,
    borderColor: STITCH.outlineVariant,
    borderRadius: radii.lg,
    overflow: "hidden",
  },
  sheetHeader: {
    padding: spacing.lg,
    paddingBottom: spacing.md,
    gap: spacing.sm + 2,
  },
  verifiedStrip: {
    backgroundColor: STITCH.surfaceLowest,
    borderWidth: 1,
    borderColor: STITCH.onPrimaryFixedVariant,
    borderRadius: radii.sm + 2,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm + 2,
  },
  verifiedStripText: {
    fontSize: 13,
    fontWeight: "600",
    color: STITCH.primary,
  },
  safetyCodeBand: {
    paddingHorizontal: spacing.lg,
    paddingVertical: spacing.xl - 4,
    alignItems: "center",
    justifyContent: "center",
    borderTopWidth: 1,
    borderBottomWidth: 1,
    borderColor: STITCH.outlineVariant,
    backgroundColor: STITCH.surfaceLowest,
  },
  safetyCodeLabel: {
    fontSize: 11,
    fontWeight: "500",
    letterSpacing: 1.5,
    color: STITCH.onSurfaceVariant,
    marginBottom: 6,
  },
  safetyCodeValue: {
    fontFamily: "Courier",
    fontSize: 34,
    lineHeight: 40,
    fontWeight: "700",
    letterSpacing: 6,
    color: STITCH.onSurface,
  },
  kvGrid: {
    padding: spacing.lg,
    flexDirection: "row",
    flexWrap: "wrap",
    rowGap: spacing.md,
    columnGap: spacing.md,
  },
  kvCell: {
    width: "46%",
    gap: 3,
  },
  kvLabel: {
    fontSize: 11,
    fontWeight: "500",
    color: STITCH.onSurfaceVariant,
  },
  kvValue: {
    fontFamily: "Courier",
    fontSize: 12,
    fontWeight: "500",
    color: STITCH.onSurface,
  },
  stepBanner: {
    flexDirection: "row",
    alignItems: "center",
    gap: spacing.sm,
    marginHorizontal: spacing.lg,
    marginBottom: spacing.sm,
    padding: spacing.sm + 2,
    borderRadius: radii.sm + 2,
    backgroundColor: STITCH.surfaceLowest,
    borderWidth: 1,
    borderColor: STITCH.outlineVariant,
  },
  stepBannerText: {
    flex: 1,
    fontSize: 12,
    color: STITCH.primary,
  },
  sheetFooter: {
    paddingHorizontal: spacing.lg,
    paddingBottom: spacing.lg,
    paddingTop: spacing.xs,
    gap: spacing.sm,
  },
  enrollBtn: {
    minHeight: 44,
    borderRadius: radii.sm + 2,
    backgroundColor: STITCH.secondary,
    alignItems: "center",
    justifyContent: "center",
    paddingHorizontal: spacing.md,
  },
  enrollBtnText: {
    color: STITCH.onSecondary,
    fontWeight: "700",
    fontSize: 14,
  },
  discardBtn: {
    minHeight: 40,
    borderRadius: radii.sm + 2,
    alignItems: "center",
    justifyContent: "center",
  },
  discardBtnText: {
    color: STITCH.onSurfaceVariant,
    fontWeight: "600",
    fontSize: 14,
  },
  success: {
    color: STITCH.secondary,
    fontSize: 13,
    fontWeight: "600",
  },
  error: {
    color: STITCH.danger,
    fontSize: 13,
  },
  pairedHostRow: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    gap: spacing.sm,
    paddingTop: spacing.xs,
  },
  hostTitleRow: {
    flexDirection: "row",
    alignItems: "center",
    gap: 6,
  },
  hostName: {
    color: STITCH.onSurface,
    fontWeight: "700",
    fontSize: 14,
  },
  verifiedDot: {
    color: STITCH.secondary,
    fontWeight: "600",
    fontSize: 12,
  },
  deviceRow: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    paddingTop: spacing.sm,
    borderTopWidth: 1,
    borderTopColor: STITCH.outlineVariant,
  },
  deviceInfo: { flex: 1, gap: 2 },
  revokeBtn: {
    backgroundColor: STITCH.dangerBg,
    borderWidth: 1,
    borderColor: STITCH.danger,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.xs + 2,
  },
  revokeText: { color: STITCH.danger, fontWeight: "700", fontSize: 12 },
});
