import { useEffect, useState } from "react";
import { Pressable, StyleSheet, Text, View } from "react-native";
import type { SubagentSummary } from "../protocol/types";
import { colors, radii, spacing } from "../theme/tokens";

export interface SubagentTreeProps {
  readonly subagents: readonly SubagentSummary[];
  /**
   * When true, collapses the subagent list into a one-line summary toggle
   * suitable for dense Inbox cards. Defaults to false (fully expanded).
   */
  readonly compact?: boolean;
}

export function SubagentTree({ subagents, compact = false }: SubagentTreeProps) {
  const [expanded, setExpanded] = useState(false);
  const parentKey = subagents[0]?.parent_session_id ?? "";

  // Reset local collapse state when FlashList recycles the cell for a different session.
  useEffect(() => {
    setExpanded(false);
  }, [parentKey]);

  if (subagents.length === 0) {
    return null;
  }

  const workingCount = subagents.filter((s) => s.status === "working").length;
  const summaryLabel = `${subagents.length} ${subagents.length === 1 ? "sub-agent" : "sub-agents"}${
    workingCount > 0 ? ` • ${workingCount} working` : ""
  }`;

  const showRows = !compact || expanded;

  return (
    <View style={styles.container}>
      {compact ? (
        <Pressable
          style={styles.compactToggle}
          accessibilityRole="button"
          accessibilityState={{ expanded }}
          onPress={(event) => {
            event.stopPropagation?.();
            setExpanded((prev) => !prev);
          }}
        >
          <Text style={styles.compactSummary}>{summaryLabel}</Text>
          <Text style={styles.chevron}>{expanded ? "▴" : "▾"}</Text>
        </Pressable>
      ) : (
        <Text style={styles.heading}>
          Active Swarm / Sub-Agents ({subagents.length})
        </Text>
      )}
      {showRows &&
        subagents.map((sub) => (
          <View key={sub.agent_id} style={styles.row}>
            <View style={styles.branchLine} />
            <View style={styles.body}>
              <View style={styles.titleRow}>
                <Text style={styles.name} numberOfLines={1} ellipsizeMode="tail">
                  {sub.label ?? sub.agent_id}
                </Text>
                <Text style={styles.status} numberOfLines={1}>
                  {sub.status.toUpperCase()}
                </Text>
              </View>
              <Text style={styles.meta} numberOfLines={2}>
                {sub.kind} • {sub.agent_id}
                {sub.attention_observed === false ? " • attention unobserved" : ""}
              </Text>
            </View>
          </View>
        ))}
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
  compactToggle: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    paddingVertical: 2,
  },
  compactSummary: {
    fontSize: 12,
    fontWeight: "600",
    color: colors.textMuted,
  },
  chevron: {
    fontSize: 13,
    color: colors.textMuted,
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
    flexShrink: 1,
  },
  titleRow: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    gap: spacing.sm,
  },
  name: {
    flex: 1,
    flexShrink: 1,
    fontSize: 13,
    fontWeight: "600",
    color: colors.text,
  },
  status: {
    flexShrink: 0,
    fontSize: 10,
    fontWeight: "700",
    color: colors.accent,
  },
  meta: {
    fontSize: 11,
    color: colors.textMuted,
    flexShrink: 1,
  },
});
