import { Pressable, StyleSheet, Text, View } from "react-native";
import type { SubagentSummary } from "../protocol/types";
import { colors, radii, spacing } from "../theme/tokens";

export interface SubagentTreeProps {
  readonly subagents: readonly SubagentSummary[];
  readonly canStop?: boolean;
  readonly stopDisabledReason?: string;
  readonly busySubagentId?: string | null;
  readonly onStopSubagent?: (subagent: SubagentSummary) => void;
}

export function SubagentTree({
  subagents,
  canStop = false,
  stopDisabledReason,
  busySubagentId = null,
  onStopSubagent,
}: SubagentTreeProps) {
  if (subagents.length === 0) {
    return null;
  }

  return (
    <View style={styles.container}>
      <Text style={styles.heading}>
        Active Swarm / Sub-Agents ({subagents.length})
      </Text>
      {subagents.map((sub) => {
        const isBusy = busySubagentId === sub.agent_id;
        return (
          <View key={sub.agent_id} style={styles.row}>
            <View style={styles.branchLine} />
            <View style={styles.body}>
              <View style={styles.titleRow}>
                <Text style={styles.name}>{sub.label ?? sub.agent_id}</Text>
                <View style={styles.rightControls}>
                  <Text style={styles.status}>{sub.status.toUpperCase()}</Text>
                  {onStopSubagent && (
                    <Pressable
                      style={[
                        styles.stopBtn,
                        (!canStop || isBusy) && styles.stopBtnDisabled,
                      ]}
                      disabled={!canStop || isBusy}
                      onPress={() => onStopSubagent(sub)}
                      accessibilityLabel={`Stop sub-agent ${sub.label ?? sub.agent_id}`}
                    >
                      <Text
                        style={[
                          styles.stopBtnText,
                          (!canStop || isBusy) && styles.stopBtnTextDisabled,
                        ]}
                      >
                        {isBusy ? "Stopping…" : "Stop"}
                      </Text>
                    </Pressable>
                  )}
                </View>
              </View>
              <Text style={styles.meta}>
                {sub.kind} • {sub.agent_id}
                {sub.attention_observed === false ? " • attention unobserved" : ""}
              </Text>
              {onStopSubagent && !canStop && stopDisabledReason && (
                <Text style={styles.disabledHint}>{stopDisabledReason}</Text>
              )}
            </View>
          </View>
        );
      })}
    </View>
  );
}

const styles = StyleSheet.create({
  container: {
    marginTop: spacing.sm,
    paddingTop: spacing.sm,
    borderTopWidth: 1,
    borderTopColor: colors.border,
  },
  heading: {
    fontSize: 11,
    fontWeight: "700",
    color: colors.textMuted,
    marginBottom: spacing.xs,
    textTransform: "uppercase",
    letterSpacing: 0.4,
  },
  row: {
    flexDirection: "row",
    alignItems: "stretch",
    marginBottom: spacing.xs,
  },
  branchLine: {
    width: 2,
    backgroundColor: colors.accent,
    borderRadius: radii.sm,
    marginRight: spacing.sm,
  },
  body: {
    flex: 1,
  },
  titleRow: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    gap: spacing.sm,
  },
  rightControls: {
    flexDirection: "row",
    alignItems: "center",
    gap: spacing.sm,
  },
  name: {
    fontSize: 13,
    fontWeight: "600",
    color: colors.text,
    flexShrink: 1,
  },
  status: {
    fontSize: 10,
    fontWeight: "700",
    color: colors.accent,
  },
  stopBtn: {
    backgroundColor: colors.dangerBg,
    borderWidth: 1,
    borderColor: colors.danger,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.sm,
    paddingVertical: 3,
  },
  stopBtnDisabled: {
    backgroundColor: colors.surfaceElevated,
    borderColor: colors.border,
    opacity: 0.6,
  },
  stopBtnText: {
    color: colors.danger,
    fontSize: 11,
    fontWeight: "700",
  },
  stopBtnTextDisabled: {
    color: colors.textDim,
  },
  meta: {
    fontSize: 11,
    color: colors.textDim,
  },
  disabledHint: {
    fontSize: 10,
    color: colors.textMuted,
    marginTop: 2,
  },
});
