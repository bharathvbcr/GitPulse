import { useState } from "react";
import { Pressable, ScrollView, StyleSheet, Text, TextInput, View } from "react-native";
import {
  applyCtrlPrefix,
  buildStagedCommandPayload,
  PTY_QUICK_SIGNALS,
} from "../pty/ptyComposer";
import { colors, radii, spacing } from "../theme/tokens";

export interface PtyAccessoryBarProps {
  readonly enabled: boolean;
  readonly signing?: boolean;
  readonly onSubmitPayload: (payload: string, description: string) => void | Promise<void>;
}

/**
 * Staged PTY command composer & quick signal bar (Opus P0-7).
 *
 * Strictly disabled when read-only (`!enabled`). When unlocked:
 * - Quick signal chips (`Esc`, `Tab`, `Enter`, `Ctrl-C`, `Ctrl-D`) trigger P-256 signing & send.
 * - `Ctrl` prefix toggle converts the next typed single character (or single-char submission)
 *   into its single-byte ASCII control code (`0x00`–`0x1f`) and automatically disarms.
 * - `TextInput` + `Sign & Send` composes a command with `\r` (Enter) appended and signs
 *   the exact payload with hardware P-256 before transmission.
 */
export function PtyAccessoryBar({
  enabled,
  signing = false,
  onSubmitPayload,
}: PtyAccessoryBarProps) {
  const [draft, setDraft] = useState("");
  const [ctrlArmed, setCtrlArmed] = useState(false);

  const controlsDisabled = !enabled || signing;

  const handleDraftChange = (nextText: string) => {
    if (ctrlArmed && nextText.length === 1) {
      const ctrlByte = applyCtrlPrefix(nextText);
      if (ctrlByte !== null) {
        setCtrlArmed(false);
        setDraft("");
        void onSubmitPayload(ctrlByte, `Ctrl-${nextText.toUpperCase()}`);
        return;
      }
    }
    setDraft(nextText);
  };

  const handleSignAndSend = async () => {
    if (controlsDisabled) return;
    const built = buildStagedCommandPayload({
      draft,
      ctrlArmed,
      appendEnter: true,
    });
    if (!built) return;
    setCtrlArmed(false);
    setDraft("");
    await onSubmitPayload(built.payload, built.description);
  };

  return (
    <View style={[styles.container, !enabled && styles.containerDisabled]}>
      {/* Quick signal chips + working Ctrl prefix toggle */}
      <ScrollView
        horizontal
        showsHorizontalScrollIndicator={false}
        contentContainerStyle={styles.chipRow}
        keyboardShouldPersistTaps="handled"
      >
        <Pressable
          accessibilityRole="button"
          accessibilityState={{ disabled: controlsDisabled, selected: ctrlArmed }}
          style={[styles.chip, ctrlArmed && styles.chipArmed]}
          disabled={controlsDisabled}
          onPress={() => setCtrlArmed((prev) => !prev)}
        >
          <Text style={[styles.chipText, ctrlArmed && styles.chipTextArmed]}>
            {ctrlArmed ? "Ctrl •" : "Ctrl"}
          </Text>
        </Pressable>

        {PTY_QUICK_SIGNALS.map((item) => (
          <Pressable
            key={item.label}
            accessibilityRole="button"
            accessibilityState={{ disabled: controlsDisabled }}
            style={styles.chip}
            disabled={controlsDisabled}
            onPress={() => {
              setCtrlArmed(false);
              void onSubmitPayload(item.seq, item.description);
            }}
          >
            <Text style={styles.chipText}>{item.label}</Text>
          </Pressable>
        ))}
      </ScrollView>

      {/* Staged command input + Sign & Send */}
      <View style={styles.composerRow}>
        <TextInput
          style={styles.input}
          value={draft}
          onChangeText={handleDraftChange}
          editable={!controlsDisabled}
          placeholder={
            !enabled
              ? "Read-only — unlock to compose"
              : ctrlArmed
                ? "Ctrl armed — press a key (e.g. c, z, l)..."
                : "Type command (Enter appended)..."
          }
          placeholderTextColor={colors.textDim}
          autoCapitalize="none"
          autoCorrect={false}
          spellCheck={false}
          returnKeyType="send"
          onSubmitEditing={() => {
            void handleSignAndSend();
          }}
        />
        <Pressable
          accessibilityRole="button"
          accessibilityState={{ disabled: controlsDisabled || draft.length === 0 }}
          style={[
            styles.sendBtn,
            (controlsDisabled || draft.length === 0) && styles.sendBtnDisabled,
          ]}
          disabled={controlsDisabled || draft.length === 0}
          onPress={() => {
            void handleSignAndSend();
          }}
        >
          <Text style={styles.sendBtnText}>{signing ? "Signing..." : "Sign & Send"}</Text>
        </Pressable>
      </View>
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
    opacity: 0.45,
  },
  chipRow: {
    flexDirection: "row",
    alignItems: "center",
    gap: spacing.xs,
    paddingVertical: 2,
  },
  chip: {
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.sm,
    paddingVertical: 6,
  },
  chipArmed: {
    borderColor: colors.accent,
    backgroundColor: colors.infoBg,
  },
  chipText: {
    color: colors.text,
    fontFamily: "Courier",
    fontSize: 12,
    fontWeight: "700",
  },
  chipTextArmed: {
    color: colors.accent,
  },
  composerRow: {
    flexDirection: "row",
    alignItems: "center",
    gap: spacing.xs,
  },
  input: {
    flex: 1,
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    color: colors.text,
    fontFamily: "Courier",
    fontSize: 13,
    paddingHorizontal: spacing.sm,
    paddingVertical: spacing.sm,
  },
  sendBtn: {
    backgroundColor: colors.warning,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm,
    alignItems: "center",
    justifyContent: "center",
  },
  sendBtnDisabled: {
    opacity: 0.45,
  },
  sendBtnText: {
    color: colors.bg,
    fontWeight: "800",
    fontSize: 12,
  },
});
