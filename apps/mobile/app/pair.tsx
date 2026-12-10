import { useMemo, useState } from "react";
import { ActivityIndicator, StyleSheet, Text, TextInput, View } from "react-native";
import { CameraView, useCameraPermissions } from "expo-camera";
import { FreshnessBanner } from "@/components/FreshnessBanner";
import { WaylodeCrypto } from "@waylode/crypto";
import {
  derivePairingSafetyCode,
  parsePairingQrPayload,
  type PairingQrPayload,
} from "@/protocol/types";
import { useControlPlane } from "@/state/ControlPlaneContext";
import {
  formatRelativeAge,
  getPairExpiryState,
  getRevokeActionGate,
} from "@/state/freshness";
import { useNowTick } from "@/state/useNowTick";
import { colors, radii, spacing } from "@/theme/tokens";
import { Button, MONO_FONT_FAMILY, MonoText, ScreenLayout } from "@/ui";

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
  const [statusMessage, setStatusMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [revokeErrors, setRevokeErrors] = useState<Record<string, string>>({});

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

  const nowMs = useNowTick(Boolean(pendingPair), 1000);
  const isReadOnly = state.connectionState !== "connected";
  const revokeGate = getRevokeActionGate({
    connectionState: state.connectionState,
    resyncing: state.resyncing,
  });
  const pairExpiry = pendingPair ? getPairExpiryState(pendingPair.expires_at_ms, nowMs) : null;
  const pairedSyncLabel =
    state.lastSyncedAtMs === null
      ? "Never synced"
      : `Synced ${formatRelativeAge(state.lastSyncedAtMs, nowMs)}`;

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

  const handleStartEnrollment = async () => {
    if (!pendingPair) return;
    if (getPairExpiryState(pendingPair.expires_at_ms, Date.now()).expired) {
      setError("Pairing QR code has expired; generate a fresh code on Desktop.");
      return;
    }
    setError(null);
    setStatusMessage(null);
    try {
      // Persist the pinned host Ed25519 key for the native push extensions (NSE/FCM)
      // before enrollment so encrypted wake previews can be verified offline.
      if (pendingPair.host_ed25519_pub_b64) {
        await WaylodeCrypto.pinHostEd25519PubKey(
          pendingPair.host_id,
          pendingPair.host_ed25519_pub_b64,
        );
      }
      const enrolledHost = await pairHost(pendingPair);
      setStatusMessage(
        `Relay confirmed DeviceCertificate v2 issuance for host ${enrolledHost.hostId} (verified safety code ${derivedSafetyCode ?? "n/a"}).`,
      );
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
    <ScreenLayout>
      <FreshnessBanner />

      {/* 1. Hardware Key Identity Card (Public-Only — Opus M2) */}
      <View style={styles.card}>
        <Text style={styles.sectionTitle}>This Device Hardware Keys (Public Only)</Text>
        {deviceKeys ? (
          <>
            <MonoText style={styles.mono}>Device ID: {deviceKeys.device_id}</MonoText>
            <MonoText style={styles.mono}>
              Backend: {deviceKeys.key_storage_backend} (
              {deviceKeys.hardware_backed ? "Hardware-Backed" : "TEE Fallback"})
            </MonoText>
            <MonoText style={styles.mono}>
              P-256 Approval Pub: {deviceKeys.approval_pub_p256_b64.slice(0, 24)}…
            </MonoText>
            <MonoText style={styles.mono}>
              Ed25519 Identity Pub: {deviceKeys.ed25519_pub_b64.slice(0, 24)}…
            </MonoText>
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
              <MonoText style={styles.kvValue} numberOfLines={1}>
                {pairedHost.hostLabel ?? pairedHost.hostId}
              </MonoText>
            </View>
            <View style={styles.kvDivider} />
            <View style={styles.kvRow}>
              <Text style={styles.kvLabel}>Host ID</Text>
              <MonoText style={styles.kvValue} numberOfLines={1}>
                {pairedHost.hostId}
              </MonoText>
            </View>
            {pairedHost.relayUrl && (
              <>
                <View style={styles.kvDivider} />
                <View style={styles.kvRow}>
                  <Text style={styles.kvLabel}>Relay</Text>
                  <MonoText style={styles.kvValueAccent} numberOfLines={1}>
                    {pairedHost.relayUrl}
                  </MonoText>
                </View>
              </>
            )}
          </View>
          <Button
            variant="danger"
            fullWidth
            label="Unpair Host"
            onPress={() => {
              void unpairHost();
            }}
          />
        </View>
      )}

      {/* 2. QR Pairing & Safety-Code Verification Card */}
      <View style={styles.card}>
        <Text style={styles.sectionTitle}>Pair Desktop Host (Safety-Code Verified)</Text>

        {!pendingPair && !isEnrolling && (
          <>
            {!scannerOpen ? (
              <Button
                variant="primary"
                fullWidth
                style={styles.primaryBtn}
                label="Scan Desktop Pairing QR"
                onPress={async () => {
                  if (!permission?.granted) {
                    await requestPermission();
                  }
                  setScannerOpen(true);
                }}
              />
            ) : (
              <View style={styles.cameraWrap}>
                <CameraView
                  style={styles.camera}
                  barcodeScannerSettings={{ barcodeTypes: ["qr"] }}
                  onBarcodeScanned={(event: { data: string }) => handleParsedQr(event.data)}
                />
                <Button
                  variant="danger"
                  fullWidth
                  style={styles.cancelBtn}
                  label="Close Scanner"
                  onPress={() => setScannerOpen(false)}
                />
              </View>
            )}

            <TextInput
              style={styles.input}
              value={manualInput}
              onChangeText={setManualInput}
              placeholder="Or paste pairing JSON payload..."
              placeholderTextColor={colors.textMuted}
              autoCapitalize="none"
              autoCorrect={false}
            />
            <Button
              variant="secondary"
              fullWidth
              style={styles.secondaryBtn}
              label="Verify Pairing Payload"
              onPress={() => handleParsedQr(manualInput)}
              disabled={!manualInput.trim()}
            />
          </>
        )}

        {(pendingPair || isEnrolling) && (
          <View style={[styles.safetyBox, pairExpiry?.expired && styles.safetyBoxExpired]}>
            <View style={styles.safetyHeader}>
              <Text style={styles.safetyTitle}>Confirm Safety Code Matches Desktop</Text>
              <MonoText style={styles.safetyCode}>{derivedSafetyCode ?? "--- ---"}</MonoText>
              <Text style={styles.safetySubtitle}>Derived locally from host X25519 key</Text>
            </View>

            <View style={styles.kvBoxDark}>
              <View style={styles.kvRow}>
                <MonoText style={styles.kvMonoLabel}>Host:</MonoText>
                <MonoText style={styles.kvValue} numberOfLines={1}>
                  {pendingPair?.host_id ?? pairingStatus.hostId ?? "unknown"}
                </MonoText>
              </View>
              <View style={styles.kvDivider} />
              <View style={styles.kvRow}>
                <MonoText style={styles.kvMonoLabel}>Relay:</MonoText>
                <MonoText style={styles.kvValueAccent} numberOfLines={1}>
                  {pendingPair?.relay_url ?? pairingStatus.relayUrl ?? ""}
                </MonoText>
              </View>
            </View>

            {pairExpiry && !isEnrolling && (
              <MonoText style={[styles.mono, pairExpiry.expired && styles.error]}>
                {pairExpiry.expired
                  ? "Pairing QR expired (0s) — generate a fresh code on Desktop."
                  : `QR ${pairExpiry.label}`}
              </MonoText>
            )}

            {isEnrolling || pairingStatus.step === "connected" ? (
              <View style={styles.stepsContainer}>
                <StepRow label="Device & X25519 key registered" status={step1State} />
                <StepRow label="Waiting for desktop host approval..." status={step2State} />
                <StepRow label="Open encrypted Noise IK tunnel" status={step3State} />
              </View>
            ) : (
              <Button
                variant="success"
                fullWidth
                style={styles.confirmBtn}
                label={
                  pairExpiry?.expired
                    ? "Pairing QR Expired — Scan Again"
                    : pairingStatus.step === "error"
                      ? "Retry Pairing"
                      : "Safety Code Matches — Complete Pairing"
                }
                disabled={!deviceKeys || Boolean(pairExpiry?.expired)}
                onPress={() => void handleStartEnrollment()}
              />
            )}

            <Button
              variant="secondary"
              fullWidth
              label="Cancel Pairing"
              onPress={handleCancel}
            />
          </View>
        )}

        {statusMessage && <Text style={styles.success}>{statusMessage}</Text>}
        {activeError && <Text style={styles.error}>{activeError}</Text>}
      </View>

      {/* 3. Paired Devices & Revocation Card */}
      <View style={[styles.card, isReadOnly && styles.cachedCard]}>
        <Text style={styles.sectionTitle}>
          Paired Devices ({state.pairedDevices.length})
        </Text>
        <Text style={styles.syncMeta}>
          {pairedSyncLabel}
          {isReadOnly ? " · Cached (Read-Only)" : ""}
        </Text>
        {revokeGate.reason && (
          <Text style={styles.offlineHint}>{revokeGate.reason}</Text>
        )}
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
              <View key={device.device_id} style={styles.deviceCard}>
                <View style={styles.deviceRow}>
                  <View style={styles.deviceInfo}>
                    <Text style={styles.deviceName} numberOfLines={1}>
                      {device.name} ({device.kind})
                    </Text>
                    <MonoText style={styles.mono} numberOfLines={1} ellipsizeMode="middle">
                      {device.device_id}
                    </MonoText>
                    <Text style={styles.deviceMeta}>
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
                    <Button
                      size="sm"
                      variant="danger"
                      label={isRevoking ? "Revoking..." : "Revoke"}
                      disabled={isRevoking || !revokeGate.allowed}
                      onPress={() => {
                        if (revokeGate.allowed) {
                          void handleRevoke(device.device_id);
                        }
                      }}
                    />
                  )}
                </View>
                {deviceErr && <Text style={styles.error}>{deviceErr}</Text>}
              </View>
            );
          })
        )}
      </View>
    </ScreenLayout>
  );
}

const styles = StyleSheet.create({
  card: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.lg,
    padding: spacing.lg,
    gap: spacing.md,
    marginBottom: spacing.md,
  },
  cardHeaderRow: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    gap: spacing.sm,
  },
  sectionTitle: {
    fontSize: 12,
    fontWeight: "800",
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
    fontSize: 12,
    color: colors.textMuted,
  },
  kvValue: {
    fontSize: 12,
    color: colors.text,
    flexShrink: 1,
    textAlign: "right",
  },
  kvValueAccent: {
    fontSize: 12,
    color: colors.accent,
    flexShrink: 1,
    textAlign: "right",
  },
  mono: { fontSize: 12, color: colors.text, marginBottom: 3 },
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
  primaryBtn: { marginBottom: spacing.sm },
  secondaryBtn: { marginTop: spacing.sm },
  cancelBtn: { marginTop: spacing.sm },
  confirmBtn: { marginTop: spacing.sm },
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
    minHeight: 48,
  },
  safetyBox: {
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.accent,
    borderRadius: radii.lg,
    padding: spacing.lg,
    gap: spacing.md,
  },
  safetyBoxExpired: {
    backgroundColor: colors.dangerBg,
    borderColor: colors.danger,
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
  cachedCard: { opacity: 0.72 },
  syncMeta: { fontFamily: MONO_FONT_FAMILY, fontSize: 11, color: colors.textDim },
  offlineHint: { fontSize: 12, color: colors.warning, fontWeight: "600" },
  success: { color: colors.success, fontSize: 12, fontWeight: "600" },
  error: { color: colors.dangerText, fontSize: 12, lineHeight: 17 },
  deviceCard: {
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.md,
    gap: spacing.xs,
  },
  deviceRow: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    gap: spacing.md,
  },
  deviceInfo: { flex: 1, flexShrink: 1, gap: 2 },
  deviceName: { color: colors.text, fontWeight: "600", fontSize: 15 },
  deviceMeta: { fontSize: 11, color: colors.textDim },
});
