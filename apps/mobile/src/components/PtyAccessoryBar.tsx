import { useState } from "react";
import { Platform, Pressable, StyleSheet, Text, View } from "react-native";
import { applyCtrlModifier, PTY_ACCESSORY_KEYS } from "../terminal/ptyInput";
import { radii, spacing } from "../theme/tokens";

export { applyCtrlModifier, PTY_ACCESSORY_KEYS };

export interface PtyAccessoryBarProps {
  readonly enabled: boolean;
  readonly onSendSequence: (bytes: string) => void;
  readonly ctrlArmed?: boolean;
  readonly onCtrlArmedChange?: (armed: boolean) => void;
}

const MONO_FONT = Platform.select({
  ios: "Menlo",
  android: "monospace",
  default: "Courier",
});

export function PtyAccessoryBar({
  enabled,
  onSendSequence,
  ctrlArmed: controlledCtrlArmed,
  onCtrlArmedChange,
}: PtyAccessoryBarProps) {
  const [internalCtrlArmed, setInternalCtrlArmed] = useState(false);
  const ctrlArmed = controlledCtrlArmed ?? internalCtrlArmed;

  const setCtrlArmed = (next: boolean) => {
    if (controlledCtrlArmed === undefined) {
      setInternalCtrlArmed(next);
    }
    onCtrlArmedChange?.(next);
  };

  return (
    <View style={[styles.bar, !enabled && styles.barDisabled]}>
      <Pressable
        style={[styles.key, ctrlArmed && styles.keyArmed]}
        disabled={!enabled}
        accessibilityRole="button"
        accessibilityState={{ selected: ctrlArmed, disabled: !enabled }}
        onPress={() => setCtrlArmed(!ctrlArmed)}
      >
        <Text style={[styles.keyText, ctrlArmed && styles.keyTextArmed]}>Ctrl</Text>
      </Pressable>

      {PTY_ACCESSORY_KEYS.map((item) => (
        <Pressable
          key={item.label}
          style={[styles.key, item.tone === "danger" && styles.keyDanger]}
          disabled={!enabled}
          accessibilityRole="button"
          accessibilityState={{ disabled: !enabled }}
          onPress={() => {
            const outbound = ctrlArmed ? (applyCtrlModifier(item.seq) ?? item.seq) : item.seq;
            if (ctrlArmed) {
              setCtrlArmed(false);
            }
            onSendSequence(outbound);
          }}
        >
          <Text style={[styles.keyText, item.tone === "danger" && styles.keyTextDanger]}>
            {item.label}
          </Text>
        </Pressable>
      ))}
    </View>
  );
}

const styles = StyleSheet.create({
  bar: {
    flexDirection: "row",
    flexWrap: "wrap",
    gap: 6,
    paddingHorizontal: spacing.sm,
    paddingVertical: spacing.sm,
    backgroundColor: "#111c2d",
    borderTopWidth: 1,
    borderTopColor: "rgba(62, 72, 79, 0.4)",
  },
  barDisabled: {
    opacity: 0.4,
  },
  key: {
    backgroundColor: "#152031",
    borderWidth: 1,
    borderColor: "rgba(62, 72, 79, 0.55)",
    borderRadius: radii.sm,
    paddingHorizontal: 10,
    paddingVertical: 7,
    minWidth: 34,
    alignItems: "center",
    justifyContent: "center",
  },
  keyArmed: {
    borderColor: "#38bdf8",
    backgroundColor: "#38bdf8",
  },
  keyDanger: {
    borderColor: "rgba(255, 185, 95, 0.4)",
    backgroundColor: "rgba(255, 185, 95, 0.1)",
  },
  keyText: {
    color: "#d9e3fd",
    fontFamily: MONO_FONT,
    fontSize: 11,
    fontWeight: "700",
  },
  keyTextArmed: {
    color: "#003549",
  },
  keyTextDanger: {
    color: "#ffb95f",
  },
});
