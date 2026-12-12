import { useState } from "react";
import { Pressable, ScrollView, StyleSheet, Text, TextInput, View } from "react-native";
import { useSafeAreaInsets } from "react-native-safe-area-context";
import type {
  SessionSnapshot,
  SteeringConfirmResp,
  SteeringPreviewResp,
} from "../protocol/types";
import { useControlPlane } from "../state/ControlPlaneContext";
import { colors, fonts, radii, spacing, touchTargets } from "../theme/tokens";

function makeRequestId(): string {
  return `steer-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
}

/**
 * Two-step `preview` -> `confirm` steering bar (Opus Section 4).
 * Carries `expect_route` and idempotent `request_id`, and displays honest
 * `Queued (next turn)` + 2h TTL alerts for idle Antigravity sessions.
 */
export function SteeringBar({
  session,
  docked = false,
}: {
  session: SessionSnapshot;
  docked?: boolean;
}) {
  const { previewSteering, launchNativeSteeringConfirmSheet } = useControlPlane();
  const insets = useSafeAreaInsets();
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

  const body = (
    <>
      <Text style={styles.label}>2-Step Confirmed Steering</Text>
      <TextInput
        style={[styles.input, docked && styles.dockedInput]}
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
          style={[styles.primaryBtn, (!draft.trim() || busy) && styles.disabled]}
          onPress={handlePreview}
          disabled={!draft.trim() || busy}
        >
          <Text style={styles.primaryBtnText}>
            {busy ? "Checking route..." : "Step 1: Preview Delivery Route"}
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

          <View style={styles.confirmRow}>
            <Pressable style={styles.cancelBtn} onPress={() => setPreview(null)} disabled={busy}>
              <Text style={styles.btnText}>Edit</Text>
            </Pressable>
            <Pressable style={styles.confirmBtn} onPress={handleConfirm} disabled={busy}>
              <Text style={styles.confirmBtnText}>
                {busy ? "Signing..." : "Step 2: Biometric Sign & Send"}
              </Text>
            </Pressable>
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
    </>
  );

  if (docked) {
    return (
      <View style={styles.dockedContainer}>
        <ScrollView
          bounces={false}
          keyboardShouldPersistTaps="handled"
          contentContainerStyle={[
            styles.dockedContent,
            { paddingBottom: spacing.md + insets.bottom },
          ]}
        >
          {body}
        </ScrollView>
      </View>
    );
  }

  return <View style={styles.container}>{body}</View>;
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
  dockedContainer: {
    backgroundColor: colors.surface,
    borderTopWidth: 1,
    borderTopColor: colors.border,
    maxHeight: "65%",
  },
  dockedContent: {
    paddingHorizontal: spacing.lg,
    paddingTop: spacing.md,
  },
  label: {
    fontSize: 12,
    fontWeight: "800",
    color: colors.textMuted,
    textTransform: "uppercase",
    marginBottom: spacing.sm,
  },
  input: {
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    color: colors.text,
    padding: spacing.sm,
    minHeight: 68,
    maxHeight: 120,
    fontSize: 14,
  },
  dockedInput: {
    minHeight: touchTargets.minHeight,
  },
  primaryBtn: {
    marginTop: spacing.sm,
    minHeight: touchTargets.minHeight,
    justifyContent: "center",
    backgroundColor: colors.accent,
    paddingVertical: spacing.sm,
    paddingHorizontal: spacing.md,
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
  primaryBtnText: {
    color: colors.onAccent,
    fontWeight: "800",
    fontSize: 14,
  },
  confirmBtnText: {
    color: colors.onSuccess,
    fontWeight: "800",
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
    fontFamily: fonts.mono,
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
    minHeight: touchTargets.minHeight,
    justifyContent: "center",
    backgroundColor: colors.border,
    paddingVertical: spacing.sm,
    paddingHorizontal: spacing.md,
    borderRadius: radii.sm,
    alignItems: "center",
  },
  confirmBtn: {
    flex: 2,
    minHeight: touchTargets.minHeight,
    justifyContent: "center",
    backgroundColor: colors.success,
    paddingVertical: spacing.sm,
    paddingHorizontal: spacing.md,
    borderRadius: radii.sm,
    alignItems: "center",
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
    color: colors.danger,
    fontSize: 12,
  },
});
