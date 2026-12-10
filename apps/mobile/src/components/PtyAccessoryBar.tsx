import { useState } from "react";
import { StyleSheet, View } from "react-native";
import { useSafeAreaInsets } from "react-native-safe-area-context";
import { colors, spacing } from "../theme/tokens";
import { Button } from "../ui";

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
  const [ctrlArmed, setCtrlArmed] = useState(false);
  const insets = useSafeAreaInsets();

  return (
    <View
      style={[
        styles.bar,
        {
          paddingBottom: Math.max(spacing.sm, insets.bottom),
          paddingLeft: Math.max(spacing.sm, insets.left),
          paddingRight: Math.max(spacing.sm, insets.right),
        },
        !enabled && styles.barDisabled,
      ]}
    >
      <Button
        size="sm"
        variant="secondary"
        mono
        active={ctrlArmed}
        disabled={!enabled}
        label="Ctrl"
        onPress={() => setCtrlArmed((prev) => !prev)}
      />

      {KEYS.map((item) => (
        <Button
          key={item.label}
          size="sm"
          variant="secondary"
          mono
          disabled={!enabled}
          label={item.label}
          onPress={() => {
            setCtrlArmed(false);
            onSendSequence(item.seq);
          }}
        />
      ))}
    </View>
  );
}

const styles = StyleSheet.create({
  bar: {
    flexDirection: "row",
    flexWrap: "wrap",
    gap: spacing.xs,
    paddingTop: spacing.sm,
    backgroundColor: colors.surface,
    borderTopWidth: 1,
    borderTopColor: colors.border,
  },
  barDisabled: {
    opacity: 0.45,
  },
});
