import { useEffect, useState } from "react";
import { ScrollView, StyleSheet, TextInput, View } from "react-native";
import { useSafeAreaInsets } from "react-native-safe-area-context";
import { colors, radii, spacing } from "../theme/tokens";
import { Button, MONO_FONT_FAMILY } from "../ui";
import {
  handleComposerChange,
  handleComposerSubmit,
  handleSpecialKeyPress,
} from "./ptyKeyboard";

export interface PtyAccessoryBarProps {
  readonly enabled: boolean;
  readonly onSendSequence: (bytes: string) => void;
}

export const PTY_SPECIAL_KEYS: ReadonlyArray<{ label: string; seq: string }> = [
  { label: "Enter", seq: "\r" },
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
  const [draft, setDraft] = useState("");

  // Clear armed modifier and composer draft whenever the session relocks.
  useEffect(() => {
    if (!enabled) {
      setCtrlArmed(false);
      setDraft("");
    }
  }, [enabled]);

  const onChangeText = (nextText: string) => {
    const res = handleComposerChange({
      enabled,
      previousDraft: draft,
      nextText,
      ctrlArmed,
    });
    setCtrlArmed(res.nextCtrlArmed);
    setDraft(res.nextDraft);
    if (res.sequence !== null) {
      onSendSequence(res.sequence);
    }
  };

  const onSubmitComposer = () => {
    const res = handleComposerSubmit({ enabled, draft, ctrlArmed });
    setCtrlArmed(res.nextCtrlArmed);
    setDraft(res.nextDraft);
    if (res.sequence !== null) {
      onSendSequence(res.sequence);
    }
  };

  const onPressSpecialKey = (seq: string) => {
    const res = handleSpecialKeyPress({ enabled, seq, draft });
    setCtrlArmed(res.nextCtrlArmed);
    if (res.sequence !== null) {
      onSendSequence(res.sequence);
    }
  };

  return (
    <View
      style={[
        styles.container,
        {
          paddingBottom: Math.max(spacing.sm, insets.bottom),
          paddingLeft: Math.max(spacing.sm, insets.left),
          paddingRight: Math.max(spacing.sm, insets.right),
        },
        !enabled && styles.containerDisabled,
      ]}
    >
      {/* Native text composer with Send button */}
      <View style={styles.composerRow}>
        <TextInput
          style={styles.input}
          value={draft}
          editable={enabled}
          onChangeText={onChangeText}
          onSubmitEditing={onSubmitComposer}
          placeholder={
            !enabled
              ? "Read-only — unlock to type…"
              : ctrlArmed
                ? "Ctrl armed — press a letter (a–z)…"
                : "Type command or input…"
          }
          placeholderTextColor={colors.textMuted}
          autoCapitalize="none"
          autoCorrect={false}
          spellCheck={false}
          returnKeyType="send"
          blurOnSubmit={false}
          accessibilityLabel="PTY command input"
        />
        <Button
          size="sm"
          variant="primary"
          disabled={!enabled || draft.length === 0}
          label="Send"
          accessibilityLabel="Send PTY input"
          onPress={onSubmitComposer}
        />
      </View>

      {/* Special keys + working Ctrl toggle */}
      <ScrollView
        horizontal
        showsHorizontalScrollIndicator={false}
        contentContainerStyle={styles.keyRow}
        keyboardShouldPersistTaps="always"
      >
        <Button
          size="sm"
          variant="secondary"
          mono
          active={ctrlArmed}
          disabled={!enabled}
          label={ctrlArmed ? "Ctrl●" : "Ctrl"}
          accessibilityLabel="Ctrl"
          onPress={() => {
            if (!enabled) return;
            setCtrlArmed((prev) => !prev);
          }}
        />

        {PTY_SPECIAL_KEYS.map((item) => (
          <Button
            key={item.label}
            size="sm"
            variant="secondary"
            mono
            disabled={!enabled}
            label={item.label}
            onPress={() => onPressSpecialKey(item.seq)}
          />
        ))}
      </ScrollView>
    </View>
  );
}

const styles = StyleSheet.create({
  container: {
    backgroundColor: colors.surface,
    borderTopWidth: 1,
    borderTopColor: colors.border,
    paddingTop: spacing.xs,
    gap: spacing.xs,
  },
  containerDisabled: {
    opacity: 0.45,
  },
  composerRow: {
    flexDirection: "row",
    alignItems: "center",
    gap: spacing.xs,
  },
  input: {
    flex: 1,
    backgroundColor: colors.bg,
    color: colors.text,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.sm,
    paddingVertical: 7,
    fontFamily: MONO_FONT_FAMILY,
    fontSize: 13,
  },
  keyRow: {
    flexDirection: "row",
    alignItems: "center",
    gap: spacing.xs,
  },
});
