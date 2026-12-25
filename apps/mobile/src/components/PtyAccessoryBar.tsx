// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { Pressable, StyleSheet, Text, View } from "react-native";
import { colors, radii, spacing } from "../theme/tokens";

export interface PtyAccessoryBarProps {
  readonly enabled: boolean;
  readonly onSendSequence: (bytes: string) => void;
}

const KEYS: ReadonlyArray<{ label: string; seq: string }> = [
  { label: "Esc", seq: "\x1b" },
  { label: "Tab", seq: "\t" },
  { label: "Ctrl-C", seq: "\x03" },
  { label: "↑", seq: "\x1b[A" },
  { label: "↓", seq: "\x1b[B" },
  { label: "←", seq: "\x1b[D" },
  { label: "→", seq: "\x1b[C" },
];

export function PtyAccessoryBar({ enabled, onSendSequence }: PtyAccessoryBarProps) {
  return (
    <View style={[styles.bar, !enabled && styles.barDisabled]}>
      {KEYS.map((item) => (
        <Pressable
          key={item.label}
          style={styles.key}
          disabled={!enabled}
          onPress={() => onSendSequence(item.seq)}
        >
          <Text style={styles.keyText}>{item.label}</Text>
        </Pressable>
      ))}
    </View>
  );
}

const styles = StyleSheet.create({
  bar: {
    flexDirection: "row",
    flexWrap: "wrap",
    gap: spacing.xs,
    padding: spacing.sm,
    backgroundColor: colors.surface,
    borderTopWidth: 1,
    borderTopColor: colors.border,
  },
  barDisabled: {
    opacity: 0.35,
  },
  key: {
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm,
  },
  keyText: {
    color: colors.text,
    fontFamily: "Courier",
    fontSize: 12,
    fontWeight: "700",
  },
});
