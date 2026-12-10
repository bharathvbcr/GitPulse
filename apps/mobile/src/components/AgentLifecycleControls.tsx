import { useState } from "react";
import { Pressable, StyleSheet, Text, View } from "react-native";
import type {
  AgentLifecycleAction,
  SessionSnapshot,
} from "../protocol/types";
import { useControlPlane } from "../state/ControlPlaneContext";
import {
  deriveLifecycleActionStates,
  type LifecycleActionState,
} from "../state/lifecycleCapabilities";
import { colors, radii, spacing } from "../theme/tokens";

export { deriveLifecycleActionStates, type LifecycleActionState };

export function AgentLifecycleControls({ session }: { session: SessionSnapshot }) {
  const { launchNativeLifecycleConfirmSheet } = useControlPlane();
  const [busyAction, setBusyAction] = useState<AgentLifecycleAction | null>(null);
  const [statusMessage, setStatusMessage] = useState<string | null>(null);

  const actions = deriveLifecycleActionStates(session);
  const disabledNotes = actions
    .filter((a) => !a.enabled && a.disabledReason)
    .map((a) => `${a.label}: ${a.disabledReason}`);

  const handlePress = async (action: AgentLifecycleAction) => {
    setBusyAction(action);
    setStatusMessage(null);
    try {
      const { sheet, receipt } = await launchNativeLifecycleConfirmSheet(session, action);
      if (sheet.status === "signed" && receipt) {
        setStatusMessage(
          `${action.toUpperCase()} -> ${receipt.status}${receipt.reason ? `: ${receipt.reason}` : ""}`,
        );
      } else if (sheet.status === "cancelled") {
        setStatusMessage(`${action.toUpperCase()} cancelled before biometric signing.`);
      } else {
        setStatusMessage(
          sheet.error_message ?? `Lifecycle action ${action} failed (${sheet.status}).`,
        );
      }
    } catch (err) {
      setStatusMessage(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyAction(null);
    }
  };

  return (
    <View style={styles.card}>
      <Text style={styles.title}>Agent Lifecycle (Hardware P-256 Signed)</Text>
      <View style={styles.btnRow}>
        {actions.map((item) => {
          const isBusy = busyAction === item.action;
          const isDestructive = item.action === "stop" || item.action === "interrupt";
          return (
            <Pressable
              key={item.action}
              style={[
                styles.btn,
                isDestructive && item.enabled && styles.btnDanger,
                (!item.enabled || busyAction !== null) && styles.btnDisabled,
              ]}
              disabled={!item.enabled || busyAction !== null}
              onPress={() => void handlePress(item.action)}
              accessibilityLabel={`${item.label} session ${session.title}`}
            >
              <Text
                style={[
                  styles.btnText,
                  isDestructive && item.enabled && styles.btnTextDanger,
                  (!item.enabled || busyAction !== null) && styles.btnTextDisabled,
                ]}
              >
                {isBusy ? `${item.label}…` : item.label}
              </Text>
            </Pressable>
          );
        })}
      </View>

      {disabledNotes.length > 0 && (
        <View style={styles.reasonsBox}>
          {disabledNotes.map((note) => (
            <Text key={note} style={styles.reasonText}>
              • {note}
            </Text>
          ))}
        </View>
      )}

      {statusMessage && <Text style={styles.statusText}>{statusMessage}</Text>}
    </View>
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
  title: {
    fontSize: 12,
    fontWeight: "800",
    color: colors.textMuted,
    textTransform: "uppercase",
    letterSpacing: 0.4,
    marginBottom: spacing.sm,
  },
  btnRow: {
    flexDirection: "row",
    flexWrap: "wrap",
    gap: spacing.sm,
  },
  btn: {
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.accent,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.xs + 3,
  },
  btnDanger: {
    backgroundColor: colors.dangerBg,
    borderColor: colors.danger,
  },
  btnDisabled: {
    backgroundColor: colors.bg,
    borderColor: colors.border,
    opacity: 0.55,
  },
  btnText: {
    color: colors.accent,
    fontSize: 12,
    fontWeight: "700",
  },
  btnTextDanger: {
    color: colors.danger,
  },
  btnTextDisabled: {
    color: colors.textDim,
  },
  reasonsBox: {
    marginTop: spacing.sm,
    gap: 2,
  },
  reasonText: {
    fontSize: 11,
    color: colors.textMuted,
    lineHeight: 15,
  },
  statusText: {
    marginTop: spacing.sm,
    fontSize: 12,
    color: colors.info,
    fontWeight: "600",
  },
});
