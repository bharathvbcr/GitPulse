import { useState } from "react";
import { ActivityIndicator, Pressable, StyleSheet, Text, TextInput, View } from "react-native";
import type {
  SessionSnapshot,
  SteeringConfirmResp,
  SteeringPreviewResp,
} from "../protocol/types";
import { useControlPlane } from "../state/ControlPlaneContext";
import { colors, radii, spacing } from "../theme/tokens";

function makeRequestId(): string {
  return `steer-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
}

/**
 * Two-step `preview` -> `confirm` steering bar (Opus Section 4).
 * Carries `expect_route` and idempotent `request_id`, shows a pending host confirmation
 * state after biometric signing, and never clears the draft until the host confirms
 * `delivered` or `queued` via `steering_confirm_resp`.
 */
export function SteeringBar({ session }: { session: SessionSnapshot }) {
  const { state, previewSteering, launchNativeSteeringConfirmSheet } = useControlPlane();
  const [draft, setDraft] = useState("");
  const [preview, setPreview] = useState<SteeringPreviewResp | null>(null);
  const [receipt, setReceipt] = useState<SteeringConfirmResp | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const isConnected = state.connectionState === "connected";
  const activeConfirmMutation = preview
    ? state.pendingMutations[`confirm:${preview.request_id}`]
    : undefined;
  const awaitingHostConfirmation = activeConfirmMutation?.status === "pending_host";

  const handlePreview = async () => {
    const trimmed = draft.trim();
    if (!trimmed) return;
    setBusy(true);
    setError(null);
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
    if (!preview) return;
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
    <View style={styles.container}>
      <Text style={styles.label}>2-Step Confirmed Steering</Text>
      {!isConnected && (
        <View style={styles.offlineBanner}>
          <Text style={styles.offlineText}>
            Tunnel is {state.connectionState.toUpperCase()}. Steering requires a connected host
            tunnel and cannot be sent offline.
          </Text>
        </View>
      )}
      <TextInput
        style={styles.input}
        value={draft}
        onChangeText={(next: string) => {
          setDraft(next);
          if (preview) setPreview(null);
        }}
        placeholder={`Steer ${session.harness} session...`}
        placeholderTextColor={colors.textDim}
        editable={!awaitingHostConfirmation}
        multiline
      />

      {!preview ? (
        <Pressable
          style={[styles.primaryBtn, (!draft.trim() || busy || !isConnected) && styles.disabled]}
          onPress={handlePreview}
          disabled={!draft.trim() || busy || !isConnected}
        >
          <Text style={styles.btnText}>
            {busy ? "Requesting Live Route Preview..." : "Step 1: Preview Delivery Route"}
          </Text>
        </Pressable>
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
          <Text style={styles.reqId}>Idempotent ID: {preview.request_id}</Text>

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
              <Pressable style={styles.cancelBtn} onPress={() => setPreview(null)} disabled={busy}>
                <Text style={styles.btnText}>Edit</Text>
              </Pressable>
              <Pressable
                style={[styles.confirmBtn, (!isConnected || busy) && styles.disabled]}
                onPress={handleConfirm}
                disabled={busy || !isConnected}
              >
                <Text style={styles.btnText}>
                  {busy
                    ? "Signing & Awaiting Host..."
                    : error
                      ? "Retry Sign & Send"
                      : "Step 2: Biometric Sign & Send"}
                </Text>
              </Pressable>
            </View>
          )}
        </View>
      )}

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
          {preview && !busy && isConnected && (
            <Pressable style={styles.retryBtn} onPress={handleConfirm}>
              <Text style={styles.retryText}>Retry</Text>
            </Pressable>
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
    marginTop: spacing.md,
  },
  label: {
    fontSize: 12,
    fontWeight: "800",
    color: colors.textMuted,
    textTransform: "uppercase",
    marginBottom: spacing.sm,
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
    padding: spacing.sm,
    minHeight: 68,
    fontSize: 14,
  },
  primaryBtn: {
    marginTop: spacing.sm,
    backgroundColor: colors.accent,
    paddingVertical: spacing.md,
    borderRadius: radii.sm,
    alignItems: "center",
  },
  disabled: {
    opacity: 0.45,
  },
  btnText: {
    color: colors.text,
    fontWeight: "700",
    fontSize: 14,
  },
  previewCard: {
    marginTop: spacing.sm,
    backgroundColor: colors.surfaceElevated,
    borderRadius: radii.sm,
    padding: spacing.sm,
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
    fontFamily: "Courier",
    fontSize: 11,
    color: colors.textDim,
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
    gap: spacing.sm,
    marginTop: spacing.sm,
  },
  cancelBtn: {
    flex: 1,
    backgroundColor: colors.border,
    paddingVertical: spacing.sm,
    borderRadius: radii.sm,
    alignItems: "center",
  },
  confirmBtn: {
    flex: 2,
    backgroundColor: colors.success,
    paddingVertical: spacing.sm,
    borderRadius: radii.sm,
    alignItems: "center",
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
    color: colors.danger,
    fontSize: 12,
  },
  retryBtn: {
    marginTop: spacing.xs,
    alignSelf: "flex-start",
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.xs,
    borderRadius: radii.sm,
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
  },
  retryText: {
    color: colors.text,
    fontSize: 12,
    fontWeight: "700",
  },
});
