import { useState } from "react";
import { Pressable, StyleSheet, Text, View } from "react-native";
import {
  formatNanoUsd,
  type SessionSnapshot,
  type SessionSpendTelemetry,
  type SessionStopAckPayload,
  type SpendBreakerConfigWire,
} from "@/protocol/types";
import { colors, radii, spacing } from "@/theme/tokens";

export interface SessionSpendPanelProps {
  readonly session: SessionSnapshot;
  readonly sessionSpend: SessionSpendTelemetry | null;
  readonly breakerConfig: SpendBreakerConfigWire | null;
  readonly lastStopAck: SessionStopAckPayload | null;
  readonly onStopSession: () => Promise<void>;
  readonly onOpenBreakers: () => void;
}

export function SessionSpendPanel({
  session,
  sessionSpend,
  breakerConfig,
  lastStopAck,
  onStopSession,
  onOpenBreakers,
}: SessionSpendPanelProps) {
  const [stopping, setStopping] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const matchingAck =
    lastStopAck && lastStopAck.result.session_key === session.session_key
      ? lastStopAck
      : null;

  const handleStop = async () => {
    setErrorMsg(null);
    setStopping(true);
    try {
      await onStopSession();
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      setStopping(false);
    }
  };

  return (
    <View
      style={[
        styles.card,
        sessionSpend?.tripped ? styles.cardTripped : undefined,
      ]}
    >
      <View style={styles.rowBetween}>
        <Text style={styles.heading}>SESSION SPEND & STOP</Text>
        {sessionSpend?.tripped && (
          <Text style={styles.trippedBadge}>CAP TRIPPED</Text>
        )}
      </View>

      {sessionSpend ? (
        <>
          <View style={styles.metricsRow}>
            <View style={styles.metricCol}>
              <Text style={styles.metricLabel}>Session Cost</Text>
              <Text style={styles.metricValue}>
                {formatNanoUsd(sessionSpend.cost_nano_usd)}
              </Text>
            </View>
            <View style={styles.metricCol}>
              <Text style={styles.metricLabel}>Burn Rate</Text>
              <Text style={styles.metricValue}>
                {formatNanoUsd(sessionSpend.burn_rate_nano_usd_per_hour)}/hr
              </Text>
            </View>
            <View style={styles.metricCol}>
              <Text style={styles.metricLabel}>Session Cap</Text>
              <Text style={styles.metricValue}>
                {breakerConfig?.session_cap_nano_usd
                  ? formatNanoUsd(breakerConfig.session_cap_nano_usd)
                  : "None"}
              </Text>
            </View>
          </View>
          <Text style={styles.tokensLine}>
            Model: {sessionSpend.model} • In {sessionSpend.input_tokens.toLocaleString()} • Out{" "}
            {sessionSpend.output_tokens.toLocaleString()}
          </Text>
        </>
      ) : (
        <Text style={styles.emptySpend}>
          No spend recorded yet for this session.
        </Text>
      )}

      <View style={styles.actionsRow}>
        <Pressable style={styles.capsBtn} onPress={onOpenBreakers}>
          <Text style={styles.capsBtnText}>Edit Caps</Text>
        </Pressable>
        <Pressable
          style={[styles.stopBtn, stopping && styles.stopBtnDisabled]}
          onPress={() => void handleStop()}
          disabled={stopping}
        >
          <Text style={styles.stopBtnText}>
            {stopping ? "Signing Stop…" : "Stop Session"}
          </Text>
        </Pressable>
      </View>

      {errorMsg && <Text style={styles.errorText}>{errorMsg}</Text>}

      {matchingAck && (
        <Text style={styles.ackLine}>
          Last stop: {matchingAck.result.outcome}
          {matchingAck.result.detail ? ` — ${matchingAck.result.detail}` : ""}
        </Text>
      )}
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
  cardTripped: {
    borderColor: colors.danger,
    backgroundColor: colors.dangerBg,
  },
  rowBetween: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    marginBottom: spacing.sm,
  },
  heading: {
    fontSize: 11,
    fontWeight: "800",
    color: colors.textMuted,
    letterSpacing: 0.4,
  },
  trippedBadge: {
    fontSize: 10,
    fontWeight: "800",
    color: colors.danger,
  },
  metricsRow: {
    flexDirection: "row",
    justifyContent: "space-between",
    gap: spacing.sm,
  },
  metricCol: {
    flex: 1,
  },
  metricLabel: {
    fontSize: 11,
    color: colors.textMuted,
  },
  metricValue: {
    fontSize: 15,
    fontWeight: "800",
    color: colors.text,
    marginTop: 2,
  },
  tokensLine: {
    fontSize: 11,
    fontFamily: "Courier",
    color: colors.textDim,
    marginTop: spacing.sm,
  },
  emptySpend: {
    fontSize: 12,
    color: colors.textMuted,
  },
  actionsRow: {
    flexDirection: "row",
    gap: spacing.sm,
    marginTop: spacing.md,
  },
  capsBtn: {
    flex: 1,
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    paddingVertical: spacing.sm,
    alignItems: "center",
  },
  capsBtnText: {
    color: colors.text,
    fontSize: 12,
    fontWeight: "700",
  },
  stopBtn: {
    flex: 1,
    backgroundColor: colors.warningBg,
    borderWidth: 1,
    borderColor: colors.warning,
    borderRadius: radii.sm,
    paddingVertical: spacing.sm,
    alignItems: "center",
  },
  stopBtnDisabled: {
    opacity: 0.6,
  },
  stopBtnText: {
    color: colors.warning,
    fontSize: 12,
    fontWeight: "800",
  },
  errorText: {
    marginTop: spacing.xs,
    color: colors.danger,
    fontSize: 11,
  },
  ackLine: {
    marginTop: spacing.sm,
    color: colors.textMuted,
    fontSize: 11,
    fontFamily: "Courier",
  },
});
