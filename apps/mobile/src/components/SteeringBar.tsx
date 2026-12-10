import { useEffect, useRef, useState } from "react";
import { ActivityIndicator, StyleSheet, Text, TextInput, View } from "react-native";
import type {
  SessionSnapshot,
  SteeringConfirmResp,
  SteeringPreviewResp,
} from "../protocol/types";
import { useControlPlane } from "../state/ControlPlaneContext";
import {
  getSteeringActionGate,
  getSteeringSessionFingerprint,
} from "../state/freshness";
import { colors, radii, spacing } from "../theme/tokens";
import { Button, MonoText } from "../ui";

function makeRequestId(): string {
  return `steer-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
}

/**
 * Two-step `preview` -> `confirm` steering bar (Opus Section 4).
 * Carries `expect_route` and idempotent `request_id`, displays honest
 * `Queued (next turn)` + 2h TTL alerts for idle Antigravity sessions,
 * disables actions when offline/resyncing, invalidates cached previews
 * whenever the underlying session state updates, shows a pending host confirmation
 * state after biometric signing, and never clears the draft until the host confirms
 * `delivered` or `queued` via `steering_confirm_resp`.
 */
export function SteeringBar({ session }: { session: SessionSnapshot }) {
  const { state, previewSteering, launchNativeSteeringConfirmSheet } = useControlPlane();
  const [draft, setDraft] = useState("");
  const [preview, setPreview] = useState<SteeringPreviewResp | null>(null);
  const [receipt, setReceipt] = useState<SteeringConfirmResp | null>(null);
  const [staleNotice, setStaleNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const sessionFingerprint = getSteeringSessionFingerprint(session);
  const prevFingerprintRef = useRef(sessionFingerprint);
  const prevSessionKeyRef = useRef(session.session_key);

  useEffect(() => {
    if (prevSessionKeyRef.current !== session.session_key) {
      prevSessionKeyRef.current = session.session_key;
      prevFingerprintRef.current = sessionFingerprint;
      setPreview(null);
      setReceipt(null);
      setError(null);
      setStaleNotice(null);
      return;
    }
    if (prevFingerprintRef.current !== sessionFingerprint) {
      prevFingerprintRef.current = sessionFingerprint;
      setPreview((current) => {
        if (current) {
          setStaleNotice(
            "Session state updated — cached route preview cleared. Run route preview again before sending.",
          );
        }
        return null;
      });
    }
  }, [session.session_key, sessionFingerprint]);

  const gate = getSteeringActionGate({
    connectionState: state.connectionState,
    resyncing: state.resyncing,
    busy,
    hasDraft: Boolean(draft.trim()),
  });
  const isConnected = state.connectionState === "connected";
  const activeConfirmMutation = preview
    ? state.pendingMutations[`confirm:${preview.request_id}`]
    : undefined;
  const awaitingHostConfirmation = activeConfirmMutation?.status === "pending_host";

  const handlePreview = async () => {
    const trimmed = draft.trim();
    if (!trimmed || !gate.canPreview) return;
    setBusy(true);
    setError(null);
    setStaleNotice(null);
    setReceipt(null);
    try {
      const resp = await previewSteering({
        request_id: makeRequestId(),
        session_key: session.session_key,
        text: trimmed,
      });
      setPreview(resp);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const handleConfirm = async () => {
    if (!preview || !gate.canConfirm) return;
    setBusy(true);
    setError(null);
    setReceipt(null);
    try {
      const { sheet, receipt: confirmReceipt } = await launchNativeSteeringConfirmSheet(
        session,
        preview,
        draft.trim(),
      );
      if (sheet.status !== "signed") {
        if (sheet.status !== "cancelled") {
          setError(sheet.error_message ?? `Native signing failed (${sheet.status}).`);
        }
        return;
      }
      if (confirmReceipt) {
        setReceipt(confirmReceipt);
        if (confirmReceipt.status === "delivered" || confirmReceipt.status === "queued") {
          setDraft("");
          setPreview(null);
        } else {
          setError(
            confirmReceipt.reason ??
              `Host did not deliver steering (${confirmReceipt.status}). Draft preserved for retry.`,
          );
        }
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <View style={[styles.container, gate.reason && styles.containerMuted]}>
      <Text style={styles.label}>2-Step Confirmed Steering</Text>
      {!isConnected ? (
        <View style={styles.offlineBanner}>
          <Text style={styles.offlineText}>
            Tunnel is {state.connectionState.toUpperCase()}. Steering requires a connected host
            tunnel and cannot be sent offline.
          </Text>
        </View>
      ) : (
        gate.reason && <Text style={styles.offlineNotice}>{gate.reason}</Text>
      )}
      <TextInput
        style={styles.input}
        value={draft}
        onChangeText={(next: string) => {
          setDraft(next);
          if (preview) setPreview(null);
          if (staleNotice) setStaleNotice(null);
        }}
        placeholder={`Steer ${session.harness} session...`}
        placeholderTextColor={colors.textMuted}
        editable={!gate.reason && !awaitingHostConfirmation}
        multiline
      />

      {!preview ? (
        <Button
          variant="primary"
          fullWidth
          style={styles.primaryBtn}
          label={
            busy
              ? "Requesting Live Route Preview..."
              : gate.reason ?? "Step 1: Preview Delivery Route"
          }
          onPress={handlePreview}
          disabled={!gate.canPreview}
          loading={busy}
        />
      ) : (
        <View style={styles.previewCard}>
          <Text style={styles.previewTitle}>
            Route: {preview.expect_route} ({preview.delivery_mode})
          </Text>
          {preview.delivery_mode === "queued_next_turn" && (
            <Text style={styles.warning}>
              Queued (next turn) — no native idle wake. TTL:{" "}
              {Math.round((preview.queued_ttl_sec ?? 7200) / 60)} min. You will be alerted if
              it expires.
            </Text>
          )}
          {preview.warning && <Text style={styles.warning}>{preview.warning}</Text>}
          <MonoText style={styles.reqId} numberOfLines={1} ellipsizeMode="middle">
            Idempotent ID: {preview.request_id}
          </MonoText>

          {awaitingHostConfirmation ? (
            <View style={styles.pendingCard}>
              <View style={styles.pendingHeader}>
                <ActivityIndicator size="small" color={colors.warning} />
                <Text style={styles.pendingTitle}>Awaiting Host Confirmation</Text>
              </View>
              <Text style={styles.pendingBody}>
                Signed with hardware P-256 and sent over Noise IK tunnel. Draft will clear only
                after the host confirms delivery or queueing.
              </Text>
            </View>
          ) : (
            <View style={styles.confirmRow}>
              <Button
                variant="secondary"
                style={styles.cancelBtn}
                label="Edit"
                onPress={() => setPreview(null)}
                disabled={busy}
              />
              <Button
                variant="success"
                style={styles.confirmBtn}
                label={
                  busy
                    ? "Signing & Awaiting Host..."
                    : gate.reason ??
                      (error ? "Retry Sign & Send" : "Step 2: Biometric Sign & Send")
                }
                onPress={handleConfirm}
                disabled={!gate.canConfirm}
                loading={busy}
              />
            </View>
          )}
        </View>
      )}

      {staleNotice && <Text style={styles.warning}>{staleNotice}</Text>}

      {receipt && (receipt.status === "delivered" || receipt.status === "queued") && (
        <View style={styles.receipt}>
          <Text style={styles.receiptText}>
            [HOST CONFIRMED: {receipt.status.toUpperCase()}]{" "}
            {receipt.reason ?? `Route: ${receipt.route_used ?? "n/a"}`}
          </Text>
        </View>
      )}
      {error && (
        <View style={styles.errorBox}>
          <Text style={styles.error}>{error}</Text>
          {preview && gate.canConfirm && (
            <Button
              size="sm"
              variant="secondary"
              style={styles.retryBtn}
              label="Retry"
              onPress={handleConfirm}
            />
          )}
        </View>
      )}
    </View>
  );
}

const styles = StyleSheet.create({
  container: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.md,
    marginTop: spacing.xs,
  },
  containerMuted: {
    opacity: 0.78,
  },
  label: {
    fontSize: 12,
    fontWeight: "800",
    color: colors.textMuted,
    textTransform: "uppercase",
    letterSpacing: 0.4,
    marginBottom: spacing.sm,
  },
  offlineNotice: {
    fontSize: 12,
    fontWeight: "700",
    color: colors.warning,
    marginBottom: spacing.xs,
  },
  offlineBanner: {
    backgroundColor: colors.warningBg,
    borderWidth: 1,
    borderColor: colors.warning,
    borderRadius: radii.sm,
    padding: spacing.sm,
    marginBottom: spacing.sm,
  },
  offlineText: {
    color: colors.warning,
    fontSize: 12,
    fontWeight: "600",
  },
  input: {
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    color: colors.text,
    padding: spacing.md,
    minHeight: 84,
    textAlignVertical: "top",
    fontSize: 14,
  },
  primaryBtn: {
    marginTop: spacing.md,
  },
  previewCard: {
    marginTop: spacing.md,
    backgroundColor: colors.surfaceElevated,
    borderRadius: radii.sm,
    padding: spacing.md,
    borderWidth: 1,
    borderColor: colors.accent,
  },
  previewTitle: {
    fontSize: 13,
    fontWeight: "700",
    color: colors.text,
  },
  warning: {
    marginTop: spacing.xs,
    fontSize: 12,
    color: colors.warning,
  },
  reqId: {
    marginTop: spacing.xs,
    fontSize: 11,
    color: colors.textMuted,
  },
  pendingCard: {
    marginTop: spacing.sm,
    backgroundColor: colors.warningBg,
    borderWidth: 1,
    borderColor: colors.warning,
    borderLeftWidth: 4,
    borderRadius: radii.sm,
    padding: spacing.sm,
  },
  pendingHeader: {
    flexDirection: "row",
    alignItems: "center",
    gap: spacing.sm,
  },
  pendingTitle: {
    color: colors.text,
    fontSize: 13,
    fontWeight: "700",
  },
  pendingBody: {
    color: colors.textMuted,
    fontSize: 12,
    marginTop: spacing.xs,
    lineHeight: 17,
  },
  confirmRow: {
    flexDirection: "row",
    flexWrap: "wrap",
    gap: spacing.sm,
    marginTop: spacing.md,
  },
  cancelBtn: {
    flex: 1,
  },
  confirmBtn: {
    flex: 2,
  },
  receipt: {
    marginTop: spacing.sm,
    padding: spacing.sm,
    borderRadius: radii.sm,
    backgroundColor: colors.successBg,
    borderWidth: 1,
    borderColor: colors.success,
  },
  receiptText: {
    color: colors.success,
    fontSize: 12,
    fontWeight: "600",
  },
  errorBox: {
    marginTop: spacing.sm,
    padding: spacing.sm,
    borderRadius: radii.sm,
    backgroundColor: colors.dangerBg,
    borderWidth: 1,
    borderColor: colors.danger,
  },
  error: {
    color: colors.dangerText,
    fontSize: 12,
  },
  retryBtn: {
    marginTop: spacing.xs,
    alignSelf: "flex-start",
  },
});
