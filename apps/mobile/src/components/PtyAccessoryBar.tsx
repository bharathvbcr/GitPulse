import { useState } from "react";
import {
  ActivityIndicator,
  Platform,
  Pressable,
  StyleSheet,
  Text,
  TextInput,
  View,
} from "react-native";
import {
  applyCtrlModifier,
  buildComposerPayload,
  formatRemainingConsent,
} from "../pty/ptyHelpers";
import { colors, radii, spacing } from "../theme/tokens";

export interface PtyAccessoryBarProps {
  readonly enabled: boolean;
  readonly hasActiveGrant: boolean;
  readonly remainingSec: number;
  readonly auditId?: string;
  readonly signing?: boolean;
  readonly errorMessage?: string | null;
  readonly onUnlock?: () => void;
  readonly onLock?: () => void;
  readonly onSignAndSend: (payload: string, previewLabel: string) => Promise<boolean> | boolean;
}

const QUICK_SIGNALS: ReadonlyArray<{ label: string; seq: string; preview: string }> = [
  { label: "Ctrl-C", seq: "\x03", preview: "^C (SIGINT)" },
  { label: "Esc", seq: "\x1b", preview: "ESC (0x1b)" },
  { label: "Tab", seq: "\t", preview: "TAB (0x09)" },
  { label: "Enter", seq: "\r", preview: "ENTER (\\r)" },
];

const MONO_FONT = Platform.select({
  ios: "Menlo",
  android: "monospace",
  default: "Courier",
});

export function PtyAccessoryBar({
  enabled,
  hasActiveGrant,
  remainingSec,
  auditId,
  signing = false,
  errorMessage = null,
  onUnlock,
  onLock,
  onSignAndSend,
}: PtyAccessoryBarProps) {
  const [draft, setDraft] = useState("");
  const [ctrlArmed, setCtrlArmed] = useState(false);
  const [enterSubmits, setEnterSubmits] = useState(true);

  const canSubmit = enabled && !signing && (draft.length > 0 || enterSubmits);

  const handleSubmitPayload = async (payload: string, previewLabel: string, clearDraft: boolean) => {
    if (!enabled || signing || payload.length === 0) return;
    const sent = await onSignAndSend(payload, previewLabel);
    if (sent && clearDraft) {
      setDraft("");
    }
  };

  const handleDraftChange = (nextText: string) => {
    if (ctrlArmed && nextText.length > draft.length) {
      const inserted = nextText.slice(draft.length);
      const ctrlByte = applyCtrlModifier(inserted[0] ?? "");
      setCtrlArmed(false);
      if (ctrlByte) {
        const ch = (inserted[0] ?? "").toUpperCase();
        void handleSubmitPayload(ctrlByte, `Ctrl-${ch}`, false);
        return;
      }
    }
    setDraft(nextText);
  };

  const handleSendDraft = () => {
    const payload = buildComposerPayload(draft, enterSubmits);
    if (payload.length === 0) return;
    const trimmed = draft.trim();
    const preview =
      trimmed.length > 0
        ? enterSubmits
          ? `${trimmed} ↵`
          : trimmed
        : "ENTER (\\r)";
    void handleSubmitPayload(payload, preview, true);
  };

  return (
    <View style={[styles.card, enabled ? styles.cardUnlocked : styles.cardLocked]}>
      {/* Status & Lock/Unlock Header */}
      <View style={styles.headerRow}>
        <View style={styles.statusRow}>
          <View style={[styles.statusDot, enabled ? styles.dotActive : styles.dotLocked]} />
          <Text style={[styles.statusLabel, enabled ? styles.statusActive : styles.statusLocked]}>
            {enabled
              ? `SIGNED PTY INPUT (${formatRemainingConsent(remainingSec)})`
              : hasActiveGrant
                ? `READ-ONLY · CONSENT READY (${formatRemainingConsent(remainingSec)})`
                : "READ-ONLY PTY STREAM"}
          </Text>
        </View>

        {enabled && onLock ? (
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Lock PTY input back to read-only"
            style={styles.lockBtn}
            onPress={onLock}
          >
            <Text style={styles.lockBtnText}>Lock</Text>
          </Pressable>
        ) : hasActiveGrant && onUnlock ? (
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Biometric step-up to unlock signed PTY input"
            style={styles.unlockBtn}
            onPress={onUnlock}
          >
            <Text style={styles.unlockBtnText}>Biometric Unlock</Text>
          </Pressable>
        ) : null}
      </View>

      {!enabled ? (
        <Text style={styles.lockedHint}>
          {hasActiveGrant
            ? "Desktop consent is active. Complete biometric step-up to compose and sign commands."
            : "Grant time-boxed PTY input consent from Waylode Desktop to enable signed commands."}
        </Text>
      ) : (
        <>
          {/* Dark Monospace Multiline Command Composer */}
          <View style={styles.inputShell}>
            <TextInput
              style={styles.input}
              value={draft}
              onChangeText={handleDraftChange}
              placeholder={
                ctrlArmed
                  ? "Ctrl armed — type a letter (e.g. c, d, l, z)…"
                  : "Type command to sign & send…"
              }
              placeholderTextColor={ctrlArmed ? colors.warning : colors.textDim}
              multiline={!enterSubmits}
              numberOfLines={2}
              autoCapitalize="none"
              autoCorrect={false}
              spellCheck={false}
              editable={enabled && !signing}
              returnKeyType={enterSubmits ? "send" : "default"}
              blurOnSubmit={false}
              onSubmitEditing={enterSubmits ? handleSendDraft : undefined}
            />
          </View>

          {/* Quick Signal Chips + Working Ctrl Modifier + Enter Mode + Sign & Send CTA */}
          <View style={styles.actionRow}>
            <View style={styles.chipGroup}>
              <Pressable
                accessibilityRole="button"
                accessibilityState={{ selected: ctrlArmed }}
                style={[styles.chip, ctrlArmed && styles.chipArmed]}
                disabled={!enabled || signing}
                onPress={() => setCtrlArmed((prev) => !prev)}
              >
                <Text style={[styles.chipText, ctrlArmed && styles.chipTextArmed]}>Ctrl</Text>
              </Pressable>

              {QUICK_SIGNALS.map((item) => (
                <Pressable
                  key={item.label}
                  accessibilityRole="button"
                  style={styles.chip}
                  disabled={!enabled || signing}
                  onPress={() => {
                    setCtrlArmed(false);
                    void handleSubmitPayload(item.seq, item.preview, false);
                  }}
                >
                  <Text style={styles.chipText}>{item.label}</Text>
                </Pressable>
              ))}

              <Pressable
                accessibilityRole="button"
                accessibilityState={{ selected: enterSubmits }}
                style={[styles.chip, !enterSubmits && styles.chipNewline]}
                disabled={!enabled || signing}
                onPress={() => setEnterSubmits((prev) => !prev)}
              >
                <Text style={styles.chipText}>{enterSubmits ? "↵ Send" : "↵ Line"}</Text>
              </Pressable>
            </View>

            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Sign and send command with hardware P-256 key"
              style={[styles.sendBtn, !canSubmit && styles.sendBtnDisabled]}
              disabled={!canSubmit}
              onPress={handleSendDraft}
            >
              {signing ? (
                <ActivityIndicator size="small" color={colors.bg} />
              ) : (
                <Text style={styles.sendBtnText}>Sign & Send</Text>
              )}
            </Pressable>
          </View>

          {auditId ? (
            <Text style={styles.auditMeta} numberOfLines={1}>
              Audit {auditId} · Hardware P-256 signature per command
            </Text>
          ) : null}
        </>
      )}

      {errorMessage ? <Text style={styles.errorText}>{errorMessage}</Text> : null}
    </View>
  );
}

const styles = StyleSheet.create({
  card: {
    backgroundColor: colors.surface,
    borderTopWidth: 2,
    paddingHorizontal: spacing.md,
    paddingTop: spacing.sm + 2,
    paddingBottom: spacing.md,
    gap: spacing.sm,
  },
  cardUnlocked: {
    borderTopColor: colors.warning,
  },
  cardLocked: {
    borderTopColor: colors.border,
  },
  headerRow: {
    flexDirection: "row",
    alignItems: "center",
    justifyContent: "space-between",
    gap: spacing.sm,
  },
  statusRow: {
    flexDirection: "row",
    alignItems: "center",
    gap: spacing.xs + 2,
    flexShrink: 1,
  },
  statusDot: {
    width: 8,
    height: 8,
    borderRadius: radii.pill,
  },
  dotActive: {
    backgroundColor: colors.warning,
  },
  dotLocked: {
    backgroundColor: colors.textDim,
  },
  statusLabel: {
    fontSize: 11,
    fontWeight: "800",
    letterSpacing: 0.4,
  },
  statusActive: {
    color: colors.warning,
  },
  statusLocked: {
    color: colors.textMuted,
  },
  lockBtn: {
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.xs + 1,
  },
  lockBtnText: {
    color: colors.text,
    fontSize: 12,
    fontWeight: "700",
  },
  unlockBtn: {
    backgroundColor: colors.warning,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.xs + 2,
  },
  unlockBtnText: {
    color: colors.bg,
    fontSize: 12,
    fontWeight: "800",
  },
  lockedHint: {
    color: colors.textMuted,
    fontSize: 12,
    lineHeight: 17,
  },
  inputShell: {
    backgroundColor: "#040E1F",
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.sm + 2,
    paddingVertical: spacing.xs + 2,
  },
  input: {
    color: colors.text,
    fontFamily: MONO_FONT,
    fontSize: 13,
    lineHeight: 18,
    minHeight: 42,
    maxHeight: 88,
    textAlignVertical: "top",
    padding: 0,
  },
  actionRow: {
    flexDirection: "row",
    alignItems: "center",
    justifyContent: "space-between",
    gap: spacing.sm,
    flexWrap: "wrap",
  },
  chipGroup: {
    flexDirection: "row",
    flexWrap: "wrap",
    gap: spacing.xs + 2,
    flexShrink: 1,
  },
  chip: {
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.sm + 2,
    paddingVertical: spacing.xs + 3,
  },
  chipArmed: {
    borderColor: colors.warning,
    backgroundColor: colors.warningBg,
  },
  chipNewline: {
    borderColor: colors.accent,
    backgroundColor: colors.infoBg,
  },
  chipText: {
    color: colors.text,
    fontFamily: MONO_FONT,
    fontSize: 11,
    fontWeight: "700",
  },
  chipTextArmed: {
    color: colors.warning,
  },
  sendBtn: {
    backgroundColor: colors.warning,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.md + 2,
    paddingVertical: spacing.sm,
    minWidth: 108,
    alignItems: "center",
    justifyContent: "center",
  },
  sendBtnDisabled: {
    opacity: 0.45,
  },
  sendBtnText: {
    color: colors.bg,
    fontSize: 13,
    fontWeight: "800",
  },
  auditMeta: {
    color: colors.textDim,
    fontFamily: MONO_FONT,
    fontSize: 10,
  },
  errorText: {
    color: colors.danger,
    fontSize: 12,
    lineHeight: 16,
  },
});

