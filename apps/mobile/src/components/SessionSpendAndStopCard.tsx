import { useState } from "react";
import { Pressable, StyleSheet, Text, View } from "react-native";
import {
  formatNanoUsd,
  formatTokenCount,
  getBreakerBadge,
  getCapProgress,
  getRemoteStopAvailability,
} from "../protocol/spend";
import type { SessionSnapshot, SessionStopAck, SessionStopMode } from "../protocol/types";
import { useControlPlane } from "../state/ControlPlaneContext";
import { colors, radii, spacing } from "../theme/tokens";
import { MONO_FONT_FAMILY } from "../ui";

const TONE_STYLES = {
  success: { bg: colors.successBg, border: colors.success, fg: colors.success },
  warning: { bg: colors.warningBg, border: colors.warning, fg: colors.warning },
  danger: { bg: colors.dangerBg, border: colors.danger, fg: colors.danger },
  neutral: { bg: colors.surfaceElevated, border: colors.border, fg: colors.textMuted },
} as const;

function CapBar({
  label,
  costNano,
  capNano,
  tone,
}: {
  label: string;
  costNano: number;
  capNano?: number;
  tone: "success" | "warning" | "danger" | "neutral";
}) {
  const progress = getCapProgress(costNano, capNano);
  const fillColor =
    tone === "danger"
      ? colors.danger
      : tone === "warning"
        ? colors.warning
        : colors.accent;

  return (
    <View style={styles.capBlock}>
      <View style={styles.rowBetween}>
        <Text style={styles.capLabel}>{label}</Text>
        <Text style={styles.capValue}>
          {formatNanoUsd(costNano)}
          {capNano !== undefined ? ` / ${formatNanoUsd(capNano)}` : " (no cap)"}
        </Text>
      </View>
      {progress !== null && (
        <View style={styles.track}>
          <View
            style={[
              styles.fill,
              { width: `${Math.round(progress * 100)}%`, backgroundColor: fillColor },
            ]}
          />
        </View>
      )}
    </View>
  );
}

/**
 * Spend & Circuit Breaker breakdown plus standalone hardware-signed Interrupt Turn
 * and Stop Session controls. Operates completely independently of `SteeringBar`,
 * open approval tickets, and Desktop `pty.input` consent.
 */
export function SessionSpendAndStopCard({
  session,
  lastStopAck,
}: {
  session: SessionSnapshot;
  lastStopAck?: SessionStopAck;
}) {
  const { launchNativeStopConfirmSheet } = useControlPlane();
  const [busyMode, setBusyMode] = useState<SessionStopMode | null>(null);
  const [localError, setLocalError] = useState<string | null>(null);

  const spend = session.spend;
  const breaker = spend ? getBreakerBadge(spend) : null;
  const breakerPalette = breaker ? TONE_STYLES[breaker.tone] : TONE_STYLES.neutral;
  const stopAvail = getRemoteStopAvailability(session);

  const handleStop = async (mode: SessionStopMode) => {
    if (!stopAvail.supported || busyMode !== null) {
      return;
    }
    setBusyMode(mode);
    setLocalError(null);
    try {
      const { sheet } = await launchNativeStopConfirmSheet(session, mode);
      if (sheet.status !== "signed" && sheet.status !== "cancelled") {
        setLocalError(sheet.error_message ?? `Hardware signing failed (${sheet.status}).`);
      }
    } catch (err) {
      setLocalError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyMode(null);
    }
  };

  return (
    <View style={styles.card}>
      <View style={styles.rowBetween}>
        <Text style={styles.sectionTitle}>Spend & Circuit Breaker</Text>
        {breaker && (
          <View
            style={[
              styles.breakerPill,
              { backgroundColor: breakerPalette.bg, borderColor: breakerPalette.border },
            ]}
          >
            <Text style={[styles.breakerPillText, { color: breakerPalette.fg }]}>
              {breaker.label}
            </Text>
          </View>
        )}
      </View>

      {spend ? (
        <View style={styles.spendBody}>
          <CapBar
            label="Session Spend"
            costNano={spend.cost_nano_usd}
            capNano={spend.session_cap_nano_usd}
            tone={
              spend.breaker_state === "tripped_session"
                ? "danger"
                : spend.breaker_state === "warning"
                  ? "warning"
                  : "success"
            }
          />
          <CapBar
            label="Daily Spend"
            costNano={spend.daily_cost_nano_usd}
            capNano={spend.daily_cap_nano_usd}
            tone={
              spend.breaker_state === "tripped_daily"
                ? "danger"
                : spend.breaker_state === "warning"
                  ? "warning"
                  : "success"
            }
          />

          <View style={styles.tokensGrid}>
            <View style={styles.tokenCell}>
              <Text style={styles.tokenLabel}>Input</Text>
              <Text style={styles.tokenValue}>{formatTokenCount(spend.input_tokens)}</Text>
            </View>
            <View style={styles.tokenCell}>
              <Text style={styles.tokenLabel}>Output</Text>
              <Text style={styles.tokenValue}>{formatTokenCount(spend.output_tokens)}</Text>
            </View>
            <View style={styles.tokenCell}>
              <Text style={styles.tokenLabel}>Cache Read</Text>
              <Text style={styles.tokenValue}>
                {formatTokenCount(spend.cache_read_tokens ?? 0)}
              </Text>
            </View>
            <View style={styles.tokenCell}>
              <Text style={styles.tokenLabel}>Cache Write</Text>
              <Text style={styles.tokenValue}>
                {formatTokenCount(spend.cache_creation_tokens ?? 0)}
              </Text>
            </View>
          </View>

          {spend.model && <Text style={styles.modelMeta}>Model: {spend.model}</Text>}
          {spend.breaker_reason && (
            <Text style={[styles.breakerReason, { color: breakerPalette.fg }]}>
              {spend.breaker_reason}
            </Text>
          )}
        </View>
      ) : (
        <Text style={styles.emptySpend}>
          No spend telemetry reported yet by desktop for this session.
        </Text>
      )}

      <View style={styles.stopSection}>
        <View style={styles.rowBetween}>
          <Text style={styles.sectionTitle}>Emergency Remote Stop</Text>
          <Text style={styles.channelTag}>{stopAvail.channelLabel}</Text>
        </View>

        {!stopAvail.supported && stopAvail.reason && (
          <Text style={styles.unsupportedNote}>{stopAvail.reason}</Text>
        )}

        <View style={styles.stopButtonsRow}>
          <Pressable
            style={[
              styles.interruptBtn,
              (!stopAvail.supported || busyMode !== null) && styles.disabledBtn,
            ]}
            disabled={!stopAvail.supported || busyMode !== null}
            onPress={() => void handleStop("interrupt_turn")}
          >
            <Text style={styles.interruptBtnText}>
              {busyMode === "interrupt_turn" ? "Signing..." : "Interrupt Turn"}
            </Text>
          </Pressable>
          <Pressable
            style={[
              styles.stopBtn,
              (!stopAvail.supported || busyMode !== null) && styles.disabledBtn,
            ]}
            disabled={!stopAvail.supported || busyMode !== null}
            onPress={() => void handleStop("stop_session")}
          >
            <Text style={styles.stopBtnText}>
              {busyMode === "stop_session" ? "Signing..." : "Stop Session"}
            </Text>
          </Pressable>
        </View>

        <Text style={styles.signingHint}>
          Requires biometric hardware P-256 signature. Works with zero open approval tickets and
          never unlocks PTY input.
        </Text>

        {lastStopAck && (
          <View style={styles.ackBox}>
            <Text style={styles.ackText}>
              Last stop [{lastStopAck.outcome.toUpperCase()}]:{" "}
              {lastStopAck.reason ?? `${lastStopAck.mode} acknowledged`}
            </Text>
          </View>
        )}

        {localError && <Text style={styles.errorText}>{localError}</Text>}
      </View>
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
  rowBetween: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    gap: spacing.sm,
  },
  sectionTitle: {
    fontSize: 12,
    fontWeight: "800",
    color: colors.textMuted,
    textTransform: "uppercase",
    letterSpacing: 0.4,
  },
  breakerPill: {
    borderWidth: 1,
    borderRadius: radii.pill,
    paddingHorizontal: spacing.sm,
    paddingVertical: 2,
  },
  breakerPillText: {
    fontSize: 11,
    fontWeight: "800",
  },
  spendBody: {
    marginTop: spacing.sm,
    gap: spacing.sm,
  },
  capBlock: {
    gap: 4,
  },
  capLabel: {
    color: colors.textMuted,
    fontSize: 12,
    fontWeight: "600",
  },
  capValue: {
    color: colors.text,
    fontFamily: MONO_FONT_FAMILY,
    fontSize: 12,
    fontWeight: "700",
  },
  track: {
    height: 6,
    borderRadius: radii.pill,
    backgroundColor: colors.surfaceElevated,
    overflow: "hidden",
  },
  fill: {
    height: "100%",
    borderRadius: radii.pill,
  },
  tokensGrid: {
    flexDirection: "row",
    flexWrap: "wrap",
    gap: spacing.sm,
    marginTop: spacing.xs,
  },
  tokenCell: {
    flexGrow: 1,
    minWidth: "42%",
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    padding: spacing.sm,
  },
  tokenLabel: {
    color: colors.textDim,
    fontSize: 11,
    fontWeight: "600",
  },
  tokenValue: {
    color: colors.text,
    fontFamily: MONO_FONT_FAMILY,
    fontSize: 13,
    fontWeight: "700",
    marginTop: 2,
  },
  modelMeta: {
    color: colors.textDim,
    fontFamily: MONO_FONT_FAMILY,
    fontSize: 11,
  },
  breakerReason: {
    fontSize: 12,
    fontWeight: "600",
    lineHeight: 17,
  },
  emptySpend: {
    color: colors.textMuted,
    fontSize: 12,
    marginTop: spacing.sm,
  },
  stopSection: {
    marginTop: spacing.md,
    paddingTop: spacing.md,
    borderTopWidth: 1,
    borderTopColor: colors.border,
  },
  channelTag: {
    color: colors.textDim,
    fontFamily: MONO_FONT_FAMILY,
    fontSize: 11,
  },
  unsupportedNote: {
    color: colors.warning,
    fontSize: 12,
    marginTop: spacing.xs,
    lineHeight: 17,
  },
  stopButtonsRow: {
    flexDirection: "row",
    gap: spacing.sm,
    marginTop: spacing.sm,
  },
  interruptBtn: {
    flex: 1,
    backgroundColor: colors.warningBg,
    borderWidth: 1,
    borderColor: colors.warning,
    borderRadius: radii.sm,
    paddingVertical: spacing.sm + 2,
    alignItems: "center",
  },
  interruptBtnText: {
    color: colors.warning,
    fontSize: 13,
    fontWeight: "800",
  },
  stopBtn: {
    flex: 1,
    backgroundColor: colors.dangerBg,
    borderWidth: 1,
    borderColor: colors.danger,
    borderRadius: radii.sm,
    paddingVertical: spacing.sm + 2,
    alignItems: "center",
  },
  stopBtnText: {
    color: colors.danger,
    fontSize: 13,
    fontWeight: "800",
  },
  disabledBtn: {
    opacity: 0.4,
  },
  signingHint: {
    color: colors.textDim,
    fontSize: 11,
    marginTop: spacing.xs + 2,
    lineHeight: 16,
  },
  ackBox: {
    marginTop: spacing.sm,
    backgroundColor: colors.infoBg,
    borderRadius: radii.sm,
    padding: spacing.sm,
  },
  ackText: {
    color: colors.info,
    fontSize: 12,
    fontWeight: "600",
  },
  errorText: {
    marginTop: spacing.xs,
    color: colors.danger,
    fontSize: 12,
  },
});
