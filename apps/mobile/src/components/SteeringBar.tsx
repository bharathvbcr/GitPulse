import { useState } from "react";
import { StyleSheet, Text, TextInput, View } from "react-native";
import type {
  SessionSnapshot,
  SteeringConfirmResp,
  SteeringPreviewResp,
} from "../protocol/types";
import { useControlPlane } from "../state/ControlPlaneContext";
import { colors, radii, spacing } from "../theme/tokens";
import { Button, MonoText } from "../ui";

function makeRequestId(): string {
  return `steer-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
}

/**
 * Two-step `preview` -> `confirm` steering bar (Opus Section 4).
 * Carries `expect_route` and idempotent `request_id`, and displays honest
 * `Queued (next turn)` + 2h TTL alerts for idle Antigravity sessions.
 */
export function SteeringBar({ session }: { session: SessionSnapshot }) {
  const { previewSteering, launchNativeSteeringConfirmSheet } = useControlPlane();
  const [draft, setDraft] = useState("");
  const [preview, setPreview] = useState<SteeringPreviewResp | null>(null);
  const [receipt, setReceipt] = useState<SteeringConfirmResp | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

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
      <TextInput
        style={styles.input}
        value={draft}
        onChangeText={(next: string) => {
          setDraft(next);
          if (preview) setPreview(null);
        }}
        placeholder={`Steer ${session.harness} session...`}
        placeholderTextColor={colors.textMuted}
        multiline
      />

      {!preview ? (
        <Button
          variant="primary"
          fullWidth
          style={styles.primaryBtn}
          label={busy ? "Checking route..." : "Step 1: Preview Delivery Route"}
          onPress={handlePreview}
          disabled={!draft.trim() || busy}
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
              label={busy ? "Signing..." : "Step 2: Biometric Sign & Send"}
              onPress={handleConfirm}
              disabled={busy}
              loading={busy}
            />
          </View>
        </View>
      )}

      {receipt && (
        <View style={styles.receipt}>
          <Text style={styles.receiptText}>
            [{receipt.status.toUpperCase()}] {receipt.reason ?? `Route: ${receipt.route_used ?? "n/a"}`}
          </Text>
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
    marginTop: spacing.xs,
  },
  label: {
    fontSize: 12,
    fontWeight: "800",
    color: colors.textMuted,
    textTransform: "uppercase",
    letterSpacing: 0.4,
    marginBottom: spacing.sm,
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
    backgroundColor: colors.infoBg,
  },
  receiptText: {
    color: colors.info,
    fontSize: 12,
    fontWeight: "600",
  },
  error: {
    marginTop: spacing.xs,
    color: colors.dangerText,
    fontSize: 12,
  },
});
