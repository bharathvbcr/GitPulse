import { useState } from "react";
import { Pressable, StyleSheet, Text, View } from "react-native";
import {
  formatNanoUsd,
  type EmergencyStopAllAckPayload,
  type SpendBreakerConfigWire,
  type SpendTelemetrySnapshot,
} from "@/protocol/types";
import { colors, radii, spacing } from "@/theme/tokens";

export interface BudgetKillSwitchBarProps {
  readonly spendSummary: SpendTelemetrySnapshot | null;
  readonly breakerConfig: SpendBreakerConfigWire | null;
  readonly lastEmergencyStopAck: EmergencyStopAllAckPayload | null;
  readonly activeSessionCount: number;
  readonly onOpenBreakers: () => void;
  readonly onEmergencyStopAll: () => Promise<void>;
}

export function BudgetKillSwitchBar({
  spendSummary,
  breakerConfig,
  lastEmergencyStopAck,
  activeSessionCount,
  onOpenBreakers,
  onEmergencyStopAll,
}: BudgetKillSwitchBarProps) {
  const [stopping, setStopping] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const todayNano = spendSummary?.today_cost_nano_usd ?? 0;
  const burnRateNano = spendSummary?.host_burn_rate_nano_usd_per_hour ?? 0;
  const effectiveBreakers = breakerConfig ?? spendSummary?.breakers ?? null;
  const status = spendSummary?.breaker_status ?? null;
  const dailyCapNano = effectiveBreakers?.daily_cap_nano_usd;

  const capProgressPct =
    dailyCapNano && dailyCapNano > 0
      ? Math.min(100, Math.round((todayNano / dailyCapNano) * 100))
      : null;

  const badgeText = status?.tripped
    ? "BREAKER TRIPPED"
    : effectiveBreakers?.enabled
      ? "BREAKERS ARMED"
      : "BREAKERS OFF";

  const handleStopAll = async () => {
    setErrorMsg(null);
    setStopping(true);
    try {
      await onEmergencyStopAll();
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      setStopping(false);
    }
  };

  return (
    <View
      style={[
        styles.container,
        status?.tripped ? styles.containerTripped : undefined,
      ]}
    >
      <View style={styles.headerRow}>
        <View>
          <Text style={styles.eyebrow}>HOST BUDGET & KILL SWITCH</Text>
          <View style={styles.spendRow}>
            <Text style={styles.spendValue}>{formatNanoUsd(todayNano)}</Text>
            {dailyCapNano ? (
              <Text style={styles.capText}> / {formatNanoUsd(dailyCapNano)} daily</Text>
            ) : (
              <Text style={styles.capText}> today</Text>
            )}
          </View>
        </View>

        <View
          style={[
            styles.statusPill,
            status?.tripped
              ? styles.statusPillTripped
              : effectiveBreakers?.enabled
                ? styles.statusPillArmed
                : styles.statusPillOff,
          ]}
        >
          <Text
            style={[
              styles.statusPillText,
              status?.tripped
                ? styles.statusTextTripped
                : effectiveBreakers?.enabled
                  ? styles.statusTextArmed
                  : styles.statusTextOff,
            ]}
          >
            {badgeText}
          </Text>
        </View>
      </View>

      <Text style={styles.metaLine}>
        {spendSummary
          ? `Burn: ${formatNanoUsd(burnRateNano)}/hr • Month: ${formatNanoUsd(spendSummary.month_cost_nano_usd)} • ${activeSessionCount} active`
          : `Awaiting spend telemetry • ${activeSessionCount} active`}
      </Text>

      {capProgressPct !== null && (
        <View style={styles.progressTrack}>
          <View
            style={[
              styles.progressFill,
              {
                width: `${capProgressPct}%`,
                backgroundColor: status?.tripped
                  ? colors.danger
                  : capProgressPct >= 80
                    ? colors.warning
                    : colors.accent,
              },
            ]}
          />
        </View>
      )}

      {status?.tripped && status.reason && (
        <Text style={styles.trippedReason}>{status.reason}</Text>
      )}

      <View style={styles.actionsRow}>
        <Pressable style={styles.breakersBtn} onPress={onOpenBreakers}>
          <Text style={styles.breakersBtnText}>Spend & Breakers</Text>
        </Pressable>
        <Pressable
          style={[styles.killBtn, stopping && styles.killBtnDisabled]}
          onPress={() => void handleStopAll()}
          disabled={stopping}
        >
          <Text style={styles.killBtnText}>
            {stopping ? "Signing Stop All…" : "Stop All Agents"}
          </Text>
        </Pressable>
      </View>

      {errorMsg && <Text style={styles.errorText}>{errorMsg}</Text>}

      {lastEmergencyStopAck && (
        <View style={styles.ackBox}>
          <Text style={styles.ackTitle}>
            Last Kill-All ({lastEmergencyStopAck.accepted ? "Executed" : "Rejected"})
          </Text>
          {lastEmergencyStopAck.results.length === 0 ? (
            <Text style={styles.ackRow}>
              {lastEmergencyStopAck.reason ?? "No active controllable sessions found."}
            </Text>
          ) : (
            lastEmergencyStopAck.results.map((r) => (
              <Text key={`${r.harness}:${r.session_key}`} style={styles.ackRow}>
                • {r.session_key} ({r.harness}): {r.outcome}
                {r.detail ? ` — ${r.detail}` : ""}
              </Text>
            ))
          )}
        </View>
      )}
    </View>
  );
}

const styles = StyleSheet.create({
  container: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.md,
    marginBottom: spacing.md,
  },
  containerTripped: {
    borderColor: colors.danger,
    backgroundColor: colors.dangerBg,
  },
  headerRow: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "flex-start",
    gap: spacing.sm,
  },
  eyebrow: {
    fontSize: 10,
    fontWeight: "800",
    color: colors.textMuted,
    letterSpacing: 0.5,
  },
  spendRow: {
    flexDirection: "row",
    alignItems: "baseline",
    marginTop: 2,
  },
  spendValue: {
    fontSize: 20,
    fontWeight: "800",
    color: colors.text,
  },
  capText: {
    fontSize: 12,
    color: colors.textMuted,
  },
  statusPill: {
    borderRadius: radii.pill,
    borderWidth: 1,
    paddingHorizontal: spacing.sm,
    paddingVertical: 3,
  },
  statusPillTripped: {
    backgroundColor: colors.dangerBg,
    borderColor: colors.danger,
  },
  statusPillArmed: {
    backgroundColor: colors.successBg,
    borderColor: colors.success,
  },
  statusPillOff: {
    backgroundColor: colors.surfaceElevated,
    borderColor: colors.border,
  },
  statusPillText: {
    fontSize: 10,
    fontWeight: "800",
  },
  statusTextTripped: { color: colors.danger },
  statusTextArmed: { color: colors.success },
  statusTextOff: { color: colors.textMuted },
  metaLine: {
    fontSize: 11,
    fontFamily: "Courier",
    color: colors.textMuted,
    marginTop: spacing.xs,
  },
  progressTrack: {
    height: 6,
    borderRadius: radii.pill,
    backgroundColor: colors.surfaceElevated,
    overflow: "hidden",
    marginTop: spacing.sm,
  },
  progressFill: {
    height: "100%",
    borderRadius: radii.pill,
  },
  trippedReason: {
    fontSize: 12,
    color: colors.danger,
    fontWeight: "700",
    marginTop: spacing.xs,
  },
  actionsRow: {
    flexDirection: "row",
    gap: spacing.sm,
    marginTop: spacing.md,
  },
  breakersBtn: {
    flex: 1,
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    paddingVertical: spacing.sm,
    alignItems: "center",
  },
  breakersBtnText: {
    color: colors.text,
    fontSize: 12,
    fontWeight: "700",
  },
  killBtn: {
    flex: 1,
    backgroundColor: colors.dangerBg,
    borderWidth: 1,
    borderColor: colors.danger,
    borderRadius: radii.sm,
    paddingVertical: spacing.sm,
    alignItems: "center",
  },
  killBtnDisabled: {
    opacity: 0.6,
  },
  killBtnText: {
    color: colors.danger,
    fontSize: 12,
    fontWeight: "800",
  },
  errorText: {
    marginTop: spacing.xs,
    color: colors.danger,
    fontSize: 11,
  },
  ackBox: {
    marginTop: spacing.sm,
    backgroundColor: colors.surfaceElevated,
    borderRadius: radii.sm,
    padding: spacing.sm,
    borderWidth: 1,
    borderColor: colors.border,
  },
  ackTitle: {
    color: colors.text,
    fontSize: 11,
    fontWeight: "800",
    marginBottom: 4,
  },
  ackRow: {
    color: colors.textMuted,
    fontSize: 11,
    fontFamily: "Courier",
  },
});
