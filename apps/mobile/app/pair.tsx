import { useMemo, useState } from "react";
import { Pressable, ScrollView, StyleSheet, Text, TextInput, View } from "react-native";
import { CameraView, useCameraPermissions } from "expo-camera";
import {
  derivePairingSafetyCode,
  parsePairingQrPayload,
  type PairingQrPayload,
} from "@/protocol/types";
import { useControlPlane } from "@/state/ControlPlaneContext";
import { colors, radii, spacing } from "@/theme/tokens";

export default function PairAndDevicesScreen() {
  const { state, deviceKeys, revokeDevice, submitPairingEnrollment } = useControlPlane();
  const [permission, requestPermission] = useCameraPermissions();
  const [scannerOpen, setScannerOpen] = useState(false);
  const [manualInput, setManualInput] = useState("");
  const [pendingPair, setPendingPair] = useState<PairingQrPayload | null>(null);
  const [enrolling, setEnrolling] = useState(false);
  const [statusMessage, setStatusMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [revokeErrors, setRevokeErrors] = useState<Record<string, string>>({});

  const derivedSafetyCode = useMemo(() => {
    if (!pendingPair || !deviceKeys?.x25519_pub_b64) {
      return null;
    }
    try {
      return derivePairingSafetyCode(pendingPair.host_x25519_pub_b64, deviceKeys.x25519_pub_b64);
    } catch {
      return null;
    }
  }, [pendingPair, deviceKeys?.x25519_pub_b64]);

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

  const handleCompletePairing = async () => {
    if (!pendingPair) return;
    if (!deviceKeys?.x25519_pub_b64 || !derivedSafetyCode) {
      setError(
        "Hardware device keys are not initialized yet. Cannot derive local safety code or enroll.",
      );
      return;
    }
    setEnrolling(true);
    setError(null);
    setStatusMessage(null);
    try {
      const result = await submitPairingEnrollment({
        host_id: pendingPair.host_id,
        relay_url: pendingPair.relay_url,
        host_x25519_pub_b64: pendingPair.host_x25519_pub_b64,
        pairing_token: pendingPair.pairing_token,
        device_x25519_pub_b64: deviceKeys.x25519_pub_b64,
        derived_safety_code: derivedSafetyCode,
      });
      if (result.status === "approved" && (result.certificate || result.certificate_b64)) {
        setStatusMessage(
          `Relay confirmed DeviceCertificate v2 issuance for host ${pendingPair.host_id} (verified safety code ${derivedSafetyCode}).`,
        );
        setPendingPair(null);
      } else if (result.status === "pending") {
        setStatusMessage(
          result.reason ??
            `Enrollment submitted to relay for host ${pendingPair.host_id}. Approve on Desktop to issue DeviceCertificate v2.`,
        );
      } else {
        setError(result.reason ?? "Relay rejected DeviceCertificate v2 enrollment.");
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setEnrolling(false);
    }
  };

  const handleRevoke = async (deviceId: string) => {
    setRevokeErrors((prev) => {
      const next = { ...prev };
      delete next[deviceId];
      return next;
    });
    try {
      await revokeDevice(deviceId);
    } catch (e) {
      setRevokeErrors((prev) => ({
        ...prev,
        [deviceId]: e instanceof Error ? e.message : String(e),
      }));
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
          placeholder="Or paste pairing JSON payload..."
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
            <Text style={styles.safetyTitle}>Confirm Locally Derived Safety Code Matches Desktop</Text>
            <Text style={styles.safetyCode}>
              {derivedSafetyCode ?? "Awaiting local device keys…"}
            </Text>
            <Text style={styles.hint}>
              Derived locally from the scanned host X25519 key and this device's hardware X25519
              key. Pairing completes only after the relay confirms DeviceCertificate v2 issuance.
            </Text>
            <Text style={styles.mono}>Host: {pendingPair.host_id}</Text>
            <Text style={styles.mono}>Relay: {pendingPair.relay_url}</Text>
            <Pressable
              style={[
                styles.confirmBtn,
                (enrolling || !derivedSafetyCode) && styles.disabledBtn,
              ]}
              disabled={enrolling || !derivedSafetyCode}
              onPress={() => void handleCompletePairing()}
            >
              <Text style={styles.btnText}>
                {enrolling
                  ? "Submitting Enrollment to Relay..."
                  : "Safety Code Matches — Submit Enrollment"}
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
          state.pairedDevices.map((device) => {
            const revokeMutation = state.pendingMutations[`revoke:${device.device_id}`];
            const isRevoking = revokeMutation?.status === "pending_host";
            const relayConfirmedAwaitingList =
              !device.revoked && revokeMutation?.status === "host_confirmed";
            const deviceErr =
              revokeErrors[device.device_id] ??
              (revokeMutation?.status === "rejected" ||
              revokeMutation?.status === "failed_disconnected" ||
              revokeMutation?.status === "failed_timeout"
                ? revokeMutation.reason
                : undefined);

            return (
              <View key={device.device_id} style={styles.deviceBlock}>
                <View style={styles.deviceRow}>
                  <View style={styles.deviceInfo}>
                    <Text style={styles.deviceName}>
                      {device.name} ({device.kind})
                    </Text>
                    <Text style={styles.mono}>{device.device_id}</Text>
                    <Text style={styles.hint}>
                      {device.revoked
                        ? "REVOKED"
                        : isRevoking
                          ? "REVOKING (Awaiting Relay Confirmation)…"
                          : relayConfirmedAwaitingList
                            ? "RELAY CONFIRMED (Awaiting SignedRevocationList Sync)"
                            : device.hardware_backed
                              ? "Hardware P-256"
                              : "Software/TEE"}
                    </Text>
                  </View>
                  {!device.revoked && !relayConfirmedAwaitingList && (
                    <Pressable
                      style={[
                        styles.revokeBtn,
                        (isRevoking || state.connectionState !== "connected") &&
                          styles.disabledBtn,
                      ]}
                      disabled={isRevoking || state.connectionState !== "connected"}
                      onPress={() => void handleRevoke(device.device_id)}
                    >
                      <Text style={styles.revokeText}>
                        {isRevoking ? "Revoking..." : "Revoke"}
                      </Text>
                    </Pressable>
                  )}
                </View>
                {deviceErr && <Text style={styles.error}>{deviceErr}</Text>}
              </View>
            );
          })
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
  disabledBtn: { opacity: 0.45 },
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
  deviceBlock: {
    borderTopWidth: 1,
    borderTopColor: colors.border,
    paddingVertical: spacing.sm,
  },
  deviceRow: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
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
