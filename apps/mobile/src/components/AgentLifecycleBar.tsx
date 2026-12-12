import { useState } from "react";
import { Pressable, StyleSheet, Text, View } from "react-native";
import type { AgentLifecycleAction } from "@waylode/crypto";
import type { AgentLifecycleResp, SessionSnapshot } from "../protocol/types";
import { useControlPlane } from "../state/ControlPlaneContext";
import { colors, radii, spacing } from "../theme/tokens";
import { MONO_FONT_FAMILY } from "../ui";

/**
 * Compact hardware-signed lifecycle control bar (Interrupt / Stop / Resume).
 * Routes every action through the native biometric confirmation sheet so the
 * host verifies P-256 signature + nonce before interrupting, stopping, or
 * resuming a runner, terminal, or Codex session.
 */
export function AgentLifecycleBar({ session }: { session: SessionSnapshot }) {
  const { launchNativeLifecycleSheet } = useControlPlane();
  const [busyAction, setBusyAction] = useState<AgentLifecycleAction | null>(null);
  const [receipt, setReceipt] = useState<AgentLifecycleResp | null>(null);
  const [error, setError] = useState<string | null>(null);

  const canResume = session.capabilities.supports_idle_wake;
  const isBusy = busyAction !== null;

  const triggerAction = async (action: AgentLifecycleAction) => {
    setBusyAction(action);
    setError(null);
    setReceipt(null);
    try {
      const { sheet, resp } = await launchNativeLifecycleSheet(session, action);
      if (sheet.status !== "signed") {
        if (sheet.status !== "cancelled") {
          setError(sheet.error_message ?? `Native signing failed (${sheet.status}).`);
        }
        return;
      }
      if (resp) {
        setReceipt(resp);
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusyAction(null);
    }
  };

  return (
    <View style={styles.container}>
      <View style={styles.headerRow}>
        <Text style={styles.label}>Agent Controls</Text>
        <Text style={styles.presenceText}>
          {session.presence}
          {session.fully_idle ? " • idle" : ""}
        </Text>
      </View>

      <View style={styles.buttonRow}>
        <Pressable
          style={[styles.btn, styles.warnBtn, isBusy && styles.disabled]}
          onPress={() => void triggerAction("interrupt")}
          disabled={isBusy}
          accessibilityRole="button"
          accessibilityLabel="Interrupt agent"
        >
          <Text style={[styles.btnText, styles.warnBtnText]}>
            {busyAction === "interrupt" ? "Signing…" : "Interrupt"}
          </Text>
        </Pressable>

        <Pressable
          style={[styles.btn, styles.dangerBtn, isBusy && styles.disabled]}
          onPress={() => void triggerAction("stop")}
          disabled={isBusy}
          accessibilityRole="button"
          accessibilityLabel="Stop agent"
        >
          <Text style={[styles.btnText, styles.dangerBtnText]}>
            {busyAction === "stop" ? "Signing…" : "Stop"}
          </Text>
        </Pressable>

        <Pressable
          style={[
            styles.btn,
            styles.resumeBtn,
            (!canResume || isBusy) && styles.disabled,
          ]}
          onPress={() => void triggerAction("resume")}
          disabled={!canResume || isBusy}
          accessibilityRole="button"
          accessibilityLabel="Resume agent"
        >
          <Text style={[styles.btnText, styles.resumeBtnText]}>
            {busyAction === "resume" ? "Signing…" : "Resume"}
          </Text>
        </Pressable>
      </View>

      {!canResume && (
        <Text style={styles.hint}>
          Resume requires native idle-wake support (unavailable on {session.harness}).
        </Text>
      )}

      {receipt && (
        <View
          style={[
            styles.receipt,
            receipt.status === "applied" ? styles.receiptOk : styles.receiptWarn,
          ]}
        >
          <Text
            style={[
              styles.receiptText,
              receipt.status === "applied" ? styles.receiptOkText : styles.receiptWarnText,
            ]}
          >
            [{receipt.status.toUpperCase()}] {receipt.action}
            {receipt.reason ? ` — ${receipt.reason}` : ""}
          </Text>
        </View>
      )}

      {error && <Text style={styles.error}>{error}</Text>}
    </View>
  );
}

const styles = StyleSheet.create({
  container: {
    marginTop: spacing.md,
    paddingTop: spacing.md,
    borderTopWidth: 1,
    borderTopColor: colors.border,
  },
  headerRow: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    marginBottom: spacing.xs,
  },
  label: {
    fontSize: 11,
    fontWeight: "800",
    color: colors.textMuted,
    textTransform: "uppercase",
    letterSpacing: 0.4,
  },
  presenceText: {
    fontSize: 11,
    fontFamily: MONO_FONT_FAMILY,
    color: colors.textDim,
  },
  buttonRow: {
    flexDirection: "row",
    gap: spacing.xs,
  },
  btn: {
    flex: 1,
    borderWidth: 1,
    borderRadius: radii.sm,
    paddingVertical: spacing.sm,
    alignItems: "center",
  },
  warnBtn: {
    backgroundColor: colors.warningBg,
    borderColor: colors.warning,
  },
  dangerBtn: {
    backgroundColor: colors.dangerBg,
    borderColor: colors.danger,
  },
  resumeBtn: {
    backgroundColor: colors.infoBg,
    borderColor: colors.accent,
  },
  disabled: {
    opacity: 0.45,
  },
  btnText: {
    fontSize: 12,
    fontWeight: "700",
  },
  warnBtnText: {
    color: colors.warning,
  },
  dangerBtnText: {
    color: colors.danger,
  },
  resumeBtnText: {
    color: colors.accent,
  },
  hint: {
    marginTop: spacing.xs,
    fontSize: 11,
    color: colors.textDim,
  },
  receipt: {
    marginTop: spacing.sm,
    padding: spacing.xs + 2,
    borderRadius: radii.sm,
    borderWidth: 1,
  },
  receiptOk: {
    backgroundColor: colors.infoBg,
    borderColor: colors.info,
  },
  receiptWarn: {
    backgroundColor: colors.warningBg,
    borderColor: colors.warning,
  },
  receiptText: {
    fontSize: 12,
    fontWeight: "600",
  },
  receiptOkText: {
    color: colors.info,
  },
  receiptWarnText: {
    color: colors.warning,
  },
  error: {
    marginTop: spacing.xs,
    fontSize: 12,
    color: colors.danger,
  },
});
