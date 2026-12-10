import { useEffect, useState } from "react";
import { Pressable, ScrollView, StyleSheet, Text, TextInput, View } from "react-native";
import { colors, radii, spacing } from "../theme/tokens";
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
    <View style={[styles.container, !enabled && styles.containerDisabled]}>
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
        <Pressable
          style={[styles.sendBtn, (!enabled || draft.length === 0) && styles.sendBtnDisabled]}
          disabled={!enabled || draft.length === 0}
          onPress={onSubmitComposer}
          accessibilityRole="button"
          accessibilityLabel="Send PTY input"
        >
          <Text style={styles.sendBtnText}>Send</Text>
        </Pressable>
      </View>

      {/* Special keys + working Ctrl toggle */}
      <ScrollView
        horizontal
        showsHorizontalScrollIndicator={false}
        contentContainerStyle={styles.keyRow}
        keyboardShouldPersistTaps="always"
      >
        <Pressable
          style={[styles.key, ctrlArmed && styles.keyArmed]}
          disabled={!enabled}
          onPress={() => {
            if (!enabled) return;
            setCtrlArmed((prev) => !prev);
          }}
          accessibilityRole="button"
          accessibilityState={{ disabled: !enabled, selected: ctrlArmed }}
        >
          <Text style={[styles.keyText, ctrlArmed && styles.keyTextArmed]}>
            {ctrlArmed ? "Ctrl●" : "Ctrl"}
          </Text>
        </Pressable>

        {PTY_SPECIAL_KEYS.map((item) => (
          <Pressable
            key={item.label}
            style={styles.key}
            disabled={!enabled}
            onPress={() => onPressSpecialKey(item.seq)}
            accessibilityRole="button"
            accessibilityState={{ disabled: !enabled }}
          >
            <Text style={styles.keyText}>{item.label}</Text>
          </Pressable>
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
    paddingHorizontal: spacing.sm,
    paddingTop: spacing.xs,
    paddingBottom: spacing.sm,
    gap: spacing.xs,
  },
  containerDisabled: {
    opacity: 0.4,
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
    fontFamily: "Courier",
    fontSize: 13,
  },
  sendBtn: {
    backgroundColor: colors.accent,
    paddingHorizontal: spacing.md,
    paddingVertical: 8,
    borderRadius: radii.sm,
    alignItems: "center",
    justifyContent: "center",
  },
  sendBtnDisabled: {
    opacity: 0.45,
  },
  sendBtnText: {
    color: colors.bg,
    fontSize: 12,
    fontWeight: "800",
  },
  keyRow: {
    flexDirection: "row",
    alignItems: "center",
    gap: spacing.xs,
  },
  key: {
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.md,
    paddingVertical: 7,
  },
  keyArmed: {
    borderColor: colors.accent,
    backgroundColor: colors.infoBg,
  },
  keyText: {
    color: colors.text,
    fontFamily: "Courier",
    fontSize: 12,
    fontWeight: "700",
  },
  keyTextArmed: {
    color: colors.accent,
  },
});
