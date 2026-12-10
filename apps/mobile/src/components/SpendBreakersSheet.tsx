import { useEffect, useState } from "react";
import { Modal, Pressable, StyleSheet, Switch, Text, TextInput, View } from "react-native";
import {
  formatNanoUsd,
  MAX_SPEND_CAP_NANO_USD,
  type SpendBreakerConfigWire,
  type SpendBreakerStatusWire,
} from "@/protocol/types";
import { colors, radii, spacing } from "@/theme/tokens";

const MAX_SPEND_CAP_USD = MAX_SPEND_CAP_NANO_USD / 1_000_000_000;

export interface SpendBreakersSheetProps {
  readonly visible: boolean;
  readonly breakerConfig: SpendBreakerConfigWire | null;
  readonly breakerStatus: SpendBreakerStatusWire | null;
  readonly onClose: () => void;
  readonly onSubmitPolicy: (params: {
    enabled: boolean;
    dailyCapNanoUsd?: number;
    sessionCapNanoUsd?: number;
  }) => Promise<void>;
}

function nanoToInputString(nano?: number): string {
  if (nano === undefined || nano === null || nano <= 0) return "";
  return (nano / 1_000_000_000).toFixed(2);
}

export function parseUsdCapInput(raw: string): { ok: true; nanoUsd?: number } | { ok: false; error: string } {
  const trimmed = raw.trim();
  if (trimmed.length === 0) {
    return { ok: true, nanoUsd: undefined };
  }
  const parsed = Number(trimmed);
  if (!Number.isFinite(parsed) || parsed <= 0) {
    return { ok: false, error: "Cap must be a positive USD amount." };
  }
  if (parsed > MAX_SPEND_CAP_USD) {
    return { ok: false, error: `Cap cannot exceed $${MAX_SPEND_CAP_USD.toLocaleString()}.` };
  }
  const nanoUsd = Math.round(parsed * 1_000_000_000);
  if (!Number.isSafeInteger(nanoUsd) || nanoUsd <= 0 || nanoUsd > MAX_SPEND_CAP_NANO_USD) {
    return { ok: false, error: "Cap value is out of supported bounds." };
  }
  return { ok: true, nanoUsd };
}

export function SpendBreakersSheet({
  visible,
  breakerConfig,
  breakerStatus,
  onClose,
  onSubmitPolicy,
}: SpendBreakersSheetProps) {
  const [enabled, setEnabled] = useState(breakerConfig?.enabled ?? true);
  const [dailyInput, setDailyInput] = useState(
    nanoToInputString(breakerConfig?.daily_cap_nano_usd),
  );
  const [sessionInput, setSessionInput] = useState(
    nanoToInputString(breakerConfig?.session_cap_nano_usd),
  );
  const [saving, setSaving] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  useEffect(() => {
    if (visible) {
      setEnabled(breakerConfig?.enabled ?? true);
      setDailyInput(nanoToInputString(breakerConfig?.daily_cap_nano_usd));
      setSessionInput(nanoToInputString(breakerConfig?.session_cap_nano_usd));
      setErrorMsg(null);
    }
  }, [visible, breakerConfig]);

  const handleSave = async () => {
    setErrorMsg(null);
    const daily = parseUsdCapInput(dailyInput);
    if (!daily.ok) {
      setErrorMsg(`Daily cap: ${daily.error}`);
      return;
    }
    const session = parseUsdCapInput(sessionInput);
    if (!session.ok) {
      setErrorMsg(`Session cap: ${session.error}`);
      return;
    }
    setSaving(true);
    try {
      await onSubmitPolicy({
        enabled,
        dailyCapNanoUsd: daily.nanoUsd,
        sessionCapNanoUsd: session.nanoUsd,
      });
      onClose();
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  return (
    <Modal
      visible={visible}
      transparent
      animationType="slide"
      onRequestClose={onClose}
    >
      <View style={styles.backdrop}>
        <View style={styles.sheet}>
          <View style={styles.headerRow}>
            <Text style={styles.title}>Spend & Circuit Breakers</Text>
            <Pressable onPress={onClose}>
              <Text style={styles.closeText}>Close</Text>
            </Pressable>
          </View>

          <Text style={styles.subtitle}>
            Updates are validated on desktop and require hardware P-256 biometric signing.
          </Text>

          {breakerStatus && (
            <View
              style={[
                styles.statusBox,
                breakerStatus.tripped ? styles.statusBoxTripped : undefined,
              ]}
            >
              <Text style={styles.statusText}>
                Status:{" "}
                {breakerStatus.tripped
                  ? "TRIPPED"
                  : breakerStatus.armed
                    ? "ARMED"
                    : "DISABLED"}
              </Text>
              {breakerStatus.reason && (
                <Text style={styles.statusDetail}>{breakerStatus.reason}</Text>
              )}
            </View>
          )}

          <View style={styles.toggleRow}>
            <View>
              <Text style={styles.label}>Arm Spend Breakers</Text>
              <Text style={styles.hint}>
                Automatically trip alerts when daily or per-session caps are reached.
              </Text>
            </View>
            <Switch value={enabled} onValueChange={setEnabled} />
          </View>

          <Text style={styles.label}>Daily Host Cap (USD)</Text>
          <TextInput
            style={styles.input}
            value={dailyInput}
            onChangeText={setDailyInput}
            keyboardType="decimal-pad"
            placeholder={
              breakerConfig?.daily_cap_nano_usd
                ? formatNanoUsd(breakerConfig.daily_cap_nano_usd)
                : "e.g. 25.00 (blank = unset)"
            }
            placeholderTextColor={colors.textDim}
          />

          <Text style={styles.label}>Per-Session Cap (USD)</Text>
          <TextInput
            style={styles.input}
            value={sessionInput}
            onChangeText={setSessionInput}
            keyboardType="decimal-pad"
            placeholder={
              breakerConfig?.session_cap_nano_usd
                ? formatNanoUsd(breakerConfig.session_cap_nano_usd)
                : "e.g. 5.00 (blank = unset)"
            }
            placeholderTextColor={colors.textDim}
          />

          {errorMsg && <Text style={styles.errorText}>{errorMsg}</Text>}

          <View style={styles.footerRow}>
            <Pressable style={styles.cancelBtn} onPress={onClose}>
              <Text style={styles.cancelBtnText}>Cancel</Text>
            </Pressable>
            <Pressable
              style={[styles.saveBtn, saving && styles.saveBtnDisabled]}
              onPress={() => void handleSave()}
              disabled={saving}
            >
              <Text style={styles.saveBtnText}>
                {saving ? "Signing Update…" : "Sign & Update Caps"}
              </Text>
            </Pressable>
          </View>
        </View>
      </View>
    </Modal>
  );
}

const styles = StyleSheet.create({
  backdrop: {
    flex: 1,
    backgroundColor: "rgba(0, 0, 0, 0.72)",
    justifyContent: "flex-end",
  },
  sheet: {
    backgroundColor: colors.surface,
    borderTopLeftRadius: radii.lg,
    borderTopRightRadius: radii.lg,
    borderWidth: 1,
    borderColor: colors.border,
    padding: spacing.lg,
    paddingBottom: spacing.xl,
  },
  headerRow: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
  },
  title: {
    color: colors.text,
    fontSize: 17,
    fontWeight: "800",
  },
  closeText: {
    color: colors.textMuted,
    fontSize: 13,
    fontWeight: "600",
  },
  subtitle: {
    color: colors.textMuted,
    fontSize: 12,
    marginTop: 4,
    marginBottom: spacing.md,
  },
  statusBox: {
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    padding: spacing.sm,
    marginBottom: spacing.md,
  },
  statusBoxTripped: {
    backgroundColor: colors.dangerBg,
    borderColor: colors.danger,
  },
  statusText: {
    color: colors.text,
    fontSize: 12,
    fontWeight: "800",
  },
  statusDetail: {
    color: colors.textMuted,
    fontSize: 11,
    marginTop: 2,
  },
  toggleRow: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    marginBottom: spacing.md,
    gap: spacing.sm,
  },
  label: {
    color: colors.text,
    fontSize: 13,
    fontWeight: "700",
    marginBottom: 4,
  },
  hint: {
    color: colors.textDim,
    fontSize: 11,
    maxWidth: 240,
  },
  input: {
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    color: colors.text,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm,
    fontSize: 14,
    fontFamily: "Courier",
    marginBottom: spacing.md,
  },
  errorText: {
    color: colors.danger,
    fontSize: 12,
    marginBottom: spacing.sm,
  },
  footerRow: {
    flexDirection: "row",
    gap: spacing.sm,
    marginTop: spacing.xs,
  },
  cancelBtn: {
    flex: 1,
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    paddingVertical: spacing.sm + 2,
    alignItems: "center",
  },
  cancelBtnText: {
    color: colors.text,
    fontSize: 13,
    fontWeight: "700",
  },
  saveBtn: {
    flex: 2,
    backgroundColor: colors.infoBg,
    borderWidth: 1,
    borderColor: colors.accent,
    borderRadius: radii.sm,
    paddingVertical: spacing.sm + 2,
    alignItems: "center",
  },
  saveBtnDisabled: {
    opacity: 0.6,
  },
  saveBtnText: {
    color: colors.accent,
    fontSize: 13,
    fontWeight: "800",
  },
});
