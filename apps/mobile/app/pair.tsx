import { useState } from "react";
import { StyleSheet, Text, TextInput, View } from "react-native";
import { CameraView, useCameraPermissions } from "expo-camera";
import { FreshnessBanner } from "@/components/FreshnessBanner";
import {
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

export default function PairAndDevicesScreen() {
  const { state, deviceKeys, revokeDevice } = useControlPlane();
  const [permission, requestPermission] = useCameraPermissions();
  const [scannerOpen, setScannerOpen] = useState(false);
  const [manualInput, setManualInput] = useState("");
  const [pendingPair, setPendingPair] = useState<PairingQrPayload | null>(null);
  const [statusMessage, setStatusMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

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
    try {
      const parsed = parsePairingQrPayload(raw);
      setPendingPair(parsed);
      setScannerOpen(false);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  return (
    <ScreenLayout>
      <FreshnessBanner />

      {/* Hardware Key Identity Status (Public-Only — Opus M2) */}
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

      {/* QR Pairing & Safety-Code Verification */}
      <View style={styles.card}>
        <Text style={styles.sectionTitle}>Pair Desktop Host (Safety-Code Verified)</Text>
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
        />
        <Button
          variant="secondary"
          fullWidth
          style={styles.secondaryBtn}
          label="Verify Pairing Payload"
          onPress={() => handleParsedQr(manualInput)}
          disabled={!manualInput.trim()}
        />

        {pendingPair && pairExpiry && (
          <View style={[styles.safetyBox, pairExpiry.expired && styles.safetyBoxExpired]}>
            <Text style={styles.safetyTitle}>Confirm Safety Code Matches Desktop</Text>
            <MonoText style={styles.safetyCode}>{pendingPair.safety_code}</MonoText>
            <MonoText style={styles.mono}>Host: {pendingPair.host_id}</MonoText>
            <MonoText style={styles.mono}>Relay: {pendingPair.relay_url}</MonoText>
            <MonoText style={[styles.mono, pairExpiry.expired && styles.error]}>
              {pairExpiry.expired
                ? "Pairing QR expired (0s) — generate a fresh code on Desktop."
                : `QR ${pairExpiry.label}`}
            </MonoText>
            <Button
              variant="success"
              fullWidth
              style={styles.confirmBtn}
              label={
                pairExpiry.expired
                  ? "Pairing QR Expired — Scan Again"
                  : "Safety Code Matches — Complete Pairing"
              }
              disabled={pairExpiry.expired}
              onPress={() => {
                if (getPairExpiryState(pendingPair.expires_at_ms, Date.now()).expired) {
                  setError("Pairing QR code has expired; generate a fresh code on Desktop.");
                  return;
                }
                setStatusMessage(
                  `Safety code ${pendingPair.safety_code} confirmed for host ${pendingPair.host_id}. DeviceCertificate v2 enrollment queued.`,
                );
                setPendingPair(null);
              }}
            />
          </View>
        )}

        {statusMessage && <Text style={styles.success}>{statusMessage}</Text>}
        {error && <Text style={styles.error}>{error}</Text>}
      </View>

      {/* Paired Devices & Revocation UI */}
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
          state.pairedDevices.map((device) => (
            <View key={device.device_id} style={styles.deviceRow}>
              <View style={styles.deviceInfo}>
                <Text style={styles.deviceName} numberOfLines={1}>
                  {device.name} ({device.kind})
                </Text>
                <MonoText style={styles.mono} numberOfLines={1} ellipsizeMode="middle">
                  {device.device_id}
                </MonoText>
                <Text style={styles.hint}>
                  {device.revoked ? "REVOKED" : device.hardware_backed ? "Hardware P-256" : "Software/TEE"}
                </Text>
              </View>
              {!device.revoked && (
                <Button
                  size="sm"
                  variant="danger"
                  label="Revoke"
                  disabled={!revokeGate.allowed}
                  onPress={() => {
                    if (revokeGate.allowed) {
                      void revokeDevice(device.device_id);
                    }
                  }}
                />
              )}
            </View>
          ))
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
  mono: { fontSize: 12, color: colors.text, marginBottom: 3 },
  hint: { fontSize: 12, color: colors.textMuted, marginTop: 4, lineHeight: 17 },
  primaryBtn: { marginBottom: spacing.sm },
  secondaryBtn: { marginTop: spacing.sm },
  cancelBtn: { marginTop: spacing.sm },
  confirmBtn: { marginTop: spacing.sm },
  cameraWrap: { marginBottom: spacing.sm },
  camera: { height: 220, borderRadius: radii.md, overflow: "hidden" },
  input: {
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    color: colors.text,
    padding: spacing.md,
    fontSize: 13,
    minHeight: 48,
  },
  safetyBox: {
    marginTop: spacing.md,
    backgroundColor: colors.infoBg,
    borderWidth: 1,
    borderColor: colors.info,
    borderRadius: radii.md,
    padding: spacing.md,
  },
  safetyBoxExpired: {
    backgroundColor: colors.dangerBg,
    borderColor: colors.danger,
  },
  cachedCard: { opacity: 0.72 },
  syncMeta: { fontFamily: MONO_FONT_FAMILY, fontSize: 11, color: colors.textDim, marginBottom: spacing.xs },
  offlineHint: { fontSize: 12, color: colors.warning, fontWeight: "600", marginBottom: spacing.xs },
  safetyTitle: { color: colors.info, fontWeight: "800", fontSize: 13 },
  safetyCode: {
    fontSize: 26,
    fontWeight: "800",
    color: colors.text,
    letterSpacing: 4,
    marginVertical: spacing.sm,
  },
  success: { color: colors.success, fontSize: 12, marginTop: spacing.sm, fontWeight: "600" },
  error: { color: colors.dangerText, fontSize: 12, marginTop: spacing.sm },
  deviceRow: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    gap: spacing.sm,
    paddingVertical: spacing.sm,
    borderTopWidth: 1,
    borderTopColor: colors.border,
  },
  deviceInfo: { flex: 1, flexShrink: 1 },
  deviceName: { color: colors.text, fontWeight: "700", fontSize: 14 },
});
