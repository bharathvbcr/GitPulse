import { useEffect, useMemo, useState } from "react";
import { Pressable, StyleSheet, Text, TextInput, View } from "react-native";
import type { SteeringOutboxItem } from "../client/MutationOutbox";
import type { SessionSnapshot, SteeringPreviewResp } from "../protocol/types";
import { useControlPlane } from "../state/ControlPlaneContext";
import { colors, radii, spacing } from "../theme/tokens";

function makeRequestId(): string {
  return `steer-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
}

export function formatExpiryCountdown(expiresAtSec: number, nowMs: number): string {
  const remainingSec = Math.max(0, expiresAtSec - Math.floor(nowMs / 1000));
  if (remainingSec <= 0) return "Expired";
  const mins = Math.floor(remainingSec / 60);
  const secs = remainingSec % 60;
  if (mins > 0) {
    return `Expires in ${mins}m ${secs}s`;
  }
  return `Expires in ${secs}s`;
}

/**
 * Two-step `preview` -> `confirm` steering bar (Opus Section 4).
 * Carries `expect_route` and idempotent `request_id`, persists signed steering requests in
 * `MutationOutbox` across transient disconnects, and never fabricates local `[DELIVERED]`
 * receipts before authoritative host `steering_confirm_resp`.
 */
export function SteeringBar({ session }: { session: SessionSnapshot }) {
  const {
    state,
    previewSteering,
    launchNativeSteeringConfirmSheet,
    cancelOutboxItem,
    retryOutboxItem,
  } = useControlPlane();
  const [draft, setDraft] = useState("");
  const [preview, setPreview] = useState<SteeringPreviewResp | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [retryingId, setRetryingId] = useState<string | null>(null);
  const [nowMs, setNowMs] = useState(() => Date.now());

  const isConnected = state.connectionState === "connected";

  const sessionOutboxItems = useMemo<readonly SteeringOutboxItem[]>(
    () =>
      state.outbox.filter(
        (item): item is SteeringOutboxItem =>
          item.kind === "steering" && item.session_key === session.session_key,
      ),
    [state.outbox, session.session_key],
  );

  const hasActiveOutbox = sessionOutboxItems.some(
    (item) => item.status === "awaiting_reconnect" || item.status === "pending_host",
  );

  useEffect(() => {
    if (!hasActiveOutbox) return;
    const id = setInterval(() => setNowMs(Date.now()), 1000);
    return () => clearInterval(id);
  }, [hasActiveOutbox]);

  // Clear stale preview if tunnel disconnects before signing
  useEffect(() => {
    if (!isConnected && preview) {
      setPreview(null);
    }
  }, [isConnected, preview]);

  const handlePreview = async () => {
    const trimmed = draft.trim();
    if (!trimmed || !isConnected) return;
    setBusy(true);
    setError(null);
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
    try {
      const { sheet, outboxItem } = await launchNativeSteeringConfirmSheet(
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
      if (outboxItem) {
        // Signed payload is now tracked visibly in the outbox card (pending_host / awaiting_reconnect / host_confirmed)
        setDraft("");
        setPreview(null);
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const handleRetry = async (requestId: string) => {
    setRetryingId(requestId);
    setError(null);
    try {
      await retryOutboxItem("steering", requestId);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setRetryingId(null);
    }
  };

  return (
    <View style={styles.container}>
      <Text style={styles.label}>2-Step Confirmed Steering</Text>

      {/* Durable Outbox Cards for this session */}
      {sessionOutboxItems.slice(0, 3).map((item) => {
        const isAwaiting = item.status === "awaiting_reconnect";
        const isPending = item.status === "pending_host";
        const isConfirmed = item.status === "host_confirmed";
        const isExpiredOrRejected = item.status === "expired" || item.status === "rejected";
        const countdown = formatExpiryCountdown(item.expires_at, nowMs);

        return (
          <View
            key={item.request_id}
            style={[
              styles.outboxCard,
              isAwaiting && styles.outboxCardAwaiting,
              isPending && styles.outboxCardPending,
              isConfirmed && styles.outboxCardConfirmed,
              isExpiredOrRejected && styles.outboxCardError,
            ]}
          >
            <View style={styles.outboxHeader}>
              <View style={styles.outboxStatusRow}>
                <View
                  style={[
                    styles.statusDot,
                    isAwaiting && styles.dotAmber,
                    isPending && styles.dotInfo,
                    isConfirmed && styles.dotSuccess,
                    isExpiredOrRejected && styles.dotDanger,
                  ]}
                />
                <Text
                  style={[
                    styles.outboxStatusText,
                    isAwaiting && styles.textAmber,
                    isPending && styles.textInfo,
                    isConfirmed && styles.textSuccess,
                    isExpiredOrRejected && styles.textDanger,
                  ]}
                >
                  {isAwaiting
                    ? "Awaiting Reconnect"
                    : isPending
                      ? "Pending Host Confirmation"
                      : isConfirmed
                        ? item.host_receipt?.status === "queued"
                          ? "Host Queued (Next Turn)"
                          : "Host Confirmed"
                        : item.status === "expired"
                          ? "Expired"
                          : item.status === "cancelled"
                            ? "Cancelled"
                            : "Rejected by Host"}
                </Text>
              </View>
              {(isAwaiting || isPending) && (
                <Text style={styles.expiryTimer}>{countdown}</Text>
              )}
            </View>

            <Text style={styles.outboxQuote}>“{item.text}”</Text>
            <Text style={styles.outboxMeta}>
              Route: {item.expect_route} • Signed P-256
            </Text>

            <Text style={styles.outboxHelper}>
              {isAwaiting
                ? "Not yet confirmed by host. Will send automatically when tunnel reconnects."
                : isPending
                  ? "Sent to host over Noise IK tunnel. Waiting for authoritative host confirmation."
                  : isConfirmed
                    ? item.host_receipt?.reason ??
                      `Confirmed via ${item.host_receipt?.route_used ?? item.expect_route}.`
                    : item.reason ?? `Status: ${item.status}.`}
            </Text>

            {isAwaiting && (
              <View style={styles.outboxActions}>
                <Pressable
                  style={styles.outboxCancelBtn}
                  onPress={() => cancelOutboxItem("steering", item.request_id)}
                >
                  <Text style={styles.outboxCancelText}>Cancel</Text>
                </Pressable>
                <Pressable
                  style={styles.outboxRetryBtn}
                  disabled={retryingId === item.request_id}
                  onPress={() => void handleRetry(item.request_id)}
                >
                  <Text style={styles.outboxRetryText}>
                    {retryingId === item.request_id ? "Retrying..." : "Retry Now"}
                  </Text>
                </Pressable>
              </View>
            )}
          </View>
        );
      })}

      <TextInput
        style={styles.input}
        value={draft}
        onChangeText={(next: string) => {
          setDraft(next);
          if (preview) setPreview(null);
        }}
        placeholder={`Steer ${session.harness} session...`}
        placeholderTextColor={colors.textDim}
        multiline
      />

      {!preview ? (
        <Pressable
          style={[
            styles.primaryBtn,
            (!isConnected || !draft.trim() || busy) && styles.disabledBtn,
          ]}
          onPress={handlePreview}
          disabled={!isConnected || !draft.trim() || busy}
        >
          <Text style={[styles.btnText, !isConnected && styles.disabledBtnTitle]}>
            {busy ? "Checking route..." : "Step 1: Preview Delivery Route"}
          </Text>
          {!isConnected && (
            <Text style={styles.disconnectedSub}>Tunnel disconnected</Text>
          )}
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

          <View style={styles.confirmRow}>
            <Pressable style={styles.cancelBtn} onPress={() => setPreview(null)} disabled={busy}>
              <Text style={styles.btnText}>Edit</Text>
            </Pressable>
            <Pressable style={styles.confirmBtn} onPress={handleConfirm} disabled={busy}>
              <Text style={styles.btnText}>
                {busy ? "Signing..." : "Step 2: Biometric Sign & Send"}
              </Text>
            </Pressable>
          </View>
        </View>
      )}

      {error && <Text style={styles.error}>{error}</Text>}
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
    fontSize: 15,
    fontWeight: "700",
    color: colors.text,
    marginBottom: spacing.md,
  },
  outboxCard: {
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.md,
    marginBottom: spacing.md,
    gap: spacing.sm,
  },
  outboxCardAwaiting: {
    borderColor: colors.warning,
  },
  outboxCardPending: {
    borderColor: colors.accent,
  },
  outboxCardConfirmed: {
    borderColor: colors.success,
  },
  outboxCardError: {
    borderColor: colors.danger,
  },
  outboxHeader: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    gap: spacing.sm,
  },
  outboxStatusRow: {
    flexDirection: "row",
    alignItems: "center",
    gap: spacing.sm,
  },
  statusDot: {
    width: 6,
    height: 6,
    borderRadius: 3,
    backgroundColor: colors.textDim,
  },
  dotAmber: { backgroundColor: colors.warning },
  dotInfo: { backgroundColor: colors.accent },
  dotSuccess: { backgroundColor: colors.success },
  dotDanger: { backgroundColor: colors.danger },
  outboxStatusText: {
    fontFamily: "Courier",
    fontSize: 12,
    fontWeight: "600",
    color: colors.textMuted,
  },
  textAmber: { color: colors.warning },
  textInfo: { color: colors.accent },
  textSuccess: { color: colors.success },
  textDanger: { color: colors.danger },
  expiryTimer: {
    fontFamily: "Courier",
    fontSize: 11,
    color: colors.textMuted,
  },
  outboxQuote: {
    color: colors.text,
    fontSize: 14,
    lineHeight: 20,
  },
  outboxMeta: {
    fontFamily: "Courier",
    fontSize: 11,
    color: colors.textMuted,
  },
  outboxHelper: {
    color: colors.textMuted,
    fontSize: 12,
    lineHeight: 18,
  },
  outboxActions: {
    flexDirection: "row",
    gap: spacing.sm,
    marginTop: spacing.xs,
  },
  outboxCancelBtn: {
    flex: 1,
    minHeight: 44,
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    alignItems: "center",
    justifyContent: "center",
    paddingHorizontal: spacing.md,
  },
  outboxCancelText: {
    color: colors.text,
    fontWeight: "600",
    fontSize: 14,
  },
  outboxRetryBtn: {
    flex: 1,
    minHeight: 44,
    backgroundColor: colors.accent,
    borderRadius: radii.sm,
    alignItems: "center",
    justifyContent: "center",
    paddingHorizontal: spacing.md,
  },
  outboxRetryText: {
    color: colors.bg,
    fontWeight: "700",
    fontSize: 14,
  },
  input: {
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    color: colors.text,
    padding: spacing.sm + 2,
    minHeight: 72,
    fontSize: 14,
  },
  primaryBtn: {
    marginTop: spacing.sm + 2,
    minHeight: 44,
    backgroundColor: colors.accent,
    paddingVertical: spacing.sm + 2,
    paddingHorizontal: spacing.md,
    borderRadius: radii.sm,
    alignItems: "center",
    justifyContent: "center",
  },
  disabledBtn: {
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
    opacity: 0.75,
  },
  btnText: {
    color: colors.text,
    fontWeight: "700",
    fontSize: 14,
  },
  disabledBtnTitle: {
    color: colors.textMuted,
  },
  disconnectedSub: {
    fontFamily: "Courier",
    fontSize: 11,
    color: colors.textDim,
    marginTop: 2,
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
  error: {
    marginTop: spacing.xs,
    color: colors.danger,
    fontSize: 12,
  },
});
