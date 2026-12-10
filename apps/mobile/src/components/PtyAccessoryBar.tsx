import { useState } from "react";
import { Pressable, ScrollView, StyleSheet, Text } from "react-native";
import {
  applyCtrlModifier,
  PTY_ACCESSORY_KEYS,
  resolveAccessorySequence,
  type PtyAccessoryKey,
} from "../pty/ptyInputHelpers";
import { colors, radii, spacing } from "../theme/tokens";

export { applyCtrlModifier, PTY_ACCESSORY_KEYS, resolveAccessorySequence, type PtyAccessoryKey };

export interface PtyAccessoryBarProps {
  readonly enabled: boolean;
  readonly onSendSequence: (bytes: string) => void;
  readonly ctrlArmed?: boolean;
  readonly onCtrlArmedChange?: (armed: boolean) => void;
}

export function PtyAccessoryBar({
  enabled,
  onSendSequence,
  ctrlArmed: controlledCtrlArmed,
  onCtrlArmedChange,
}: PtyAccessoryBarProps) {
  const [uncontrolledCtrlArmed, setUncontrolledCtrlArmed] = useState(false);
  const ctrlArmed = controlledCtrlArmed ?? uncontrolledCtrlArmed;

  const setCtrlArmed = (next: boolean) => {
    if (onCtrlArmedChange) {
      onCtrlArmedChange(next);
    } else {
      setUncontrolledCtrlArmed(next);
    }
  };

  return (
    <ScrollView
      horizontal
      showsHorizontalScrollIndicator={false}
      style={[styles.barContainer, !enabled && styles.barDisabled]}
      contentContainerStyle={styles.barContent}
      keyboardShouldPersistTaps="always"
    >
      <Pressable
        accessibilityRole="button"
        accessibilityState={{ selected: ctrlArmed, disabled: !enabled }}
        style={[styles.key, ctrlArmed && styles.keyArmed]}
        disabled={!enabled}
        onPress={() => setCtrlArmed(!ctrlArmed)}
      >
        <Text style={[styles.keyText, ctrlArmed && styles.keyTextArmed]}>Ctrl</Text>
      </Pressable>

      {PTY_ACCESSORY_KEYS.map((item) => (
        <Pressable
          key={item.label}
          accessibilityRole="button"
          accessibilityState={{ disabled: !enabled }}
          style={styles.key}
          disabled={!enabled}
          onPress={() => {
            const seq = resolveAccessorySequence(item, ctrlArmed);
            setCtrlArmed(false);
            onSendSequence(seq);
          }}
        >
          <Text style={styles.keyText}>{item.label}</Text>
        </Pressable>
      ))}
    </ScrollView>
  );
}

const styles = StyleSheet.create({
  barContainer: {
    flexGrow: 0,
    backgroundColor: "#111c2d",
    borderTopWidth: 1,
    borderTopColor: "#3e484f",
  },
  barContent: {
    flexDirection: "row",
    alignItems: "center",
    gap: spacing.xs,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm,
  },
  barDisabled: {
    opacity: 0.35,
  },
  key: {
    minHeight: 36,
    justifyContent: "center",
    alignItems: "center",
    backgroundColor: "#1f2a3c",
    borderWidth: 1,
    borderColor: "#3e484f",
    borderRadius: radii.sm,
    paddingHorizontal: 10,
  },
  keyArmed: {
    borderColor: colors.accent,
    backgroundColor: colors.accent,
  },
  keyText: {
    color: "#d8e3fb",
    fontFamily: "Courier",
    fontSize: 12,
    fontWeight: "600",
  },
  keyTextArmed: {
    color: "#00354a",
    fontWeight: "700",
  },
});
