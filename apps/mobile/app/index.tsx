import { useMemo, useState } from "react";
import { Pressable, ScrollView, StyleSheet, Text, View } from "react-native";
import { useRouter } from "expo-router";
import { CapabilityBadge } from "@/components/CapabilityBadge";
import { ProbeGapCard } from "@/components/ProbeGapCard";
import { SubagentTree } from "@/components/SubagentTree";
import {
  deriveCapabilityBadges,
  type HarnessKind,
  type SessionSnapshot,
} from "@/protocol/types";
import { useControlPlane } from "@/state/ControlPlaneContext";
import { colors, radii, spacing } from "@/theme/tokens";
import { Button, Chip, MonoText, ScreenLayout } from "@/ui";

type InboxFilter = "all" | "approvals" | "attention" | "gaps" | HarnessKind;

const FILTERS: ReadonlyArray<{ id: InboxFilter; label: string }> = [
  { id: "all", label: "All" },
  { id: "approvals", label: "Approvals" },
  { id: "attention", label: "Attention" },
  { id: "gaps", label: "Gaps" },
  { id: "claude", label: "Claude" },
  { id: "antigravity", label: "Antigravity" },
  { id: "codex", label: "Codex" },
  { id: "manvi", label: "Manvi" },
];

export default function UnifiedInboxScreen() {
  const router = useRouter();
  const { state, dismissBanner, resyncNow } = useControlPlane();
  const [filter, setFilter] = useState<InboxFilter>("all");

  const filteredSessions = useMemo<readonly SessionSnapshot[]>(() => {
    if (filter === "all" || filter === "gaps") return state.sessions;
    if (filter === "approvals") {
      return state.sessions.filter((s) => s.pending_approval_ids.length > 0);
    }
    if (filter === "attention") {
      return state.sessions.filter(
        (s) => Boolean(s.attention) || s.pending_approval_ids.length > 0,
      );
    }
    return state.sessions.filter((s) => s.harness === filter);
  }, [state.sessions, filter]);

  return (
    <ScreenLayout keyboardAvoiding={false}>
      {/* Connection & Header Bar */}
      <View style={styles.topBar}>
        <View style={styles.connWrap}>
          <Text style={styles.connStatus} numberOfLines={1}>
            Relay: {state.connectionState.toUpperCase()}
            {state.resyncing ? " • RESYNCING" : ""}
          </Text>
          <MonoText style={styles.epochMeta} numberOfLines={1}>
            epoch {state.hostEpoch} • seq {state.lastSeq}
          </MonoText>
        </View>
        <View style={styles.topActions}>
          <Button size="sm" variant="secondary" label="Resync" onPress={resyncNow} />
          <Button
            size="sm"
            variant="secondaryAccent"
            label="Pair / Devices"
            onPress={() => router.push("/pair")}
          />
        </View>
      </View>

      {/* Banners (not_applied late decisions, steering_expired, cursor_gap, revoked) */}
      {state.banners.map((banner) => (
        <View
          key={banner.id}
          style={[
            styles.banner,
            banner.severity === "error"
              ? styles.bannerError
              : banner.severity === "warning"
                ? styles.bannerWarn
                : styles.bannerInfo,
          ]}
        >
          <View style={styles.bannerHeader}>
            <Text style={styles.bannerTitle}>{banner.title}</Text>
            <Button
              size="sm"
              variant="ghost"
              label="Dismiss"
              onPress={() => dismissBanner(banner.id)}
            />
          </View>
          <Text style={styles.bannerMsg}>{banner.message}</Text>
        </View>
      ))}

      {/* Pending Approvals Queue */}
      {state.openTickets.length > 0 && (
        <View style={styles.section}>
          <Text style={styles.sectionTitle}>
            Pending Hardware-Signed Approvals ({state.openTickets.length})
          </Text>
          {state.openTickets.map((ticket) => (
            <View key={ticket.ticket_id} style={styles.ticketCard}>
              <View style={styles.rowBetween}>
                <Text style={styles.ticketTool} numberOfLines={1}>
                  {ticket.tool_name}
                </Text>
                <Text style={styles.ticketHarness}>{ticket.harness.toUpperCase()}</Text>
              </View>
              <Text style={styles.ticketSummary} numberOfLines={2}>
                {ticket.summary ?? ticket.cwd}
              </Text>
              <MonoText style={styles.ticketHash} numberOfLines={1} ellipsizeMode="middle">
                sha256: {ticket.input_sha256.slice(0, 16)}…
              </MonoText>
              <Button
                size="sm"
                variant="warning"
                fullWidth
                style={styles.ticketAction}
                label="Inspect Full Bytes & Decide"
                onPress={() =>
                  router.push({
                    pathname: "/approvals/[ticketId]",
                    params: { ticketId: ticket.ticket_id },
                  })
                }
              />
            </View>
          ))}
        </View>
      )}

      {/* ProbeGap Warning Cards — always visible when gaps exist */}
      {state.probeGaps.length > 0 && (
        <View style={styles.section}>
          <Text style={styles.sectionTitle}>Probe Gaps ({state.probeGaps.length})</Text>
          {state.probeGaps.map((gap) => (
            <ProbeGapCard key={gap.id} gap={gap} />
          ))}
        </View>
      )}

      {/* Filter Bar */}
      <ScrollView
        horizontal
        showsHorizontalScrollIndicator={false}
        style={styles.filterScroll}
        contentContainerStyle={styles.filterRow}
      >
        {FILTERS.map((f) => (
          <Chip
            key={f.id}
            label={f.label}
            selected={filter === f.id}
            onPress={() => setFilter(f.id)}
          />
        ))}
      </ScrollView>

      {/* Cross-Repo / Cross-Harness Session Rows */}
      <View style={styles.section}>
        <Text style={styles.sectionTitle}>
          Active Sessions ({filteredSessions.length})
        </Text>
        {filteredSessions.length === 0 ? (
          <View style={styles.emptyCard}>
            <Text style={styles.emptyTitle}>No sessions match "{filter}"</Text>
            <Text style={styles.emptySub}>
              Pair a desktop running `wayloded --relay` (Geek / Squad / Enterprise) to view
              live Claude, Antigravity, Codex, and Manvi sessions.
            </Text>
          </View>
        ) : (
          filteredSessions.map((session) => {
            const badges = deriveCapabilityBadges(session);
            return (
              <Pressable
                key={session.session_key}
                accessibilityRole="button"
                accessibilityLabel={`Open session ${session.repo_label}: ${session.title}`}
                style={styles.sessionCard}
                onPress={() =>
                  router.push({
                    pathname: "/sessions/[key]",
                    params: { key: encodeURIComponent(session.session_key) },
                  })
                }
              >
                <View style={styles.rowBetween}>
                  <Text style={styles.repoName} numberOfLines={1}>
                    {session.repo_label}
                  </Text>
                  <Text style={styles.harnessTag} numberOfLines={1}>
                    {session.harness.toUpperCase()} • {session.presence}
                  </Text>
                </View>

                <Text style={styles.sessionTitle}>{session.title}</Text>
                <MonoText
                  style={styles.branchText}
                  numberOfLines={1}
                  ellipsizeMode="middle"
                >
                  {session.branch ?? "detached"} • {session.worktree_path}
                </MonoText>

                <View style={styles.badgesWrap}>
                  {badges.map((badge) => (
                    <CapabilityBadge key={badge.label} badge={badge} />
                  ))}
                </View>

                {session.attention && (
                  <Text style={styles.attentionLine}>
                    Attention: {session.attention}
                    {session.attention_detail ? ` — ${session.attention_detail}` : ""}
                  </Text>
                )}

                <SubagentTree subagents={session.active_subagents} />
              </Pressable>
            );
          })
        )}
      </View>
    </ScreenLayout>
  );
}

const styles = StyleSheet.create({
  topBar: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    flexWrap: "wrap",
    gap: spacing.sm,
    marginBottom: spacing.md,
  },
  connWrap: { flexShrink: 1 },
  connStatus: { fontSize: 12, fontWeight: "800", color: colors.accent },
  epochMeta: { fontSize: 11, color: colors.textMuted, marginTop: 2 },
  topActions: { flexDirection: "row", flexWrap: "wrap", gap: spacing.sm },
  banner: {
    borderRadius: radii.md,
    borderWidth: 1,
    padding: spacing.md,
    marginBottom: spacing.sm,
  },
  bannerWarn: { backgroundColor: colors.warningBg, borderColor: colors.warning },
  bannerError: { backgroundColor: colors.dangerBg, borderColor: colors.danger },
  bannerInfo: { backgroundColor: colors.infoBg, borderColor: colors.info },
  bannerHeader: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    gap: spacing.sm,
    marginBottom: 4,
  },
  bannerTitle: { color: colors.text, fontWeight: "800", fontSize: 13, flex: 1, flexShrink: 1 },
  bannerMsg: { color: colors.text, fontSize: 12, lineHeight: 17 },
  section: { marginTop: spacing.md },
  sectionTitle: {
    fontSize: 12,
    fontWeight: "800",
    color: colors.textMuted,
    textTransform: "uppercase",
    letterSpacing: 0.4,
    marginBottom: spacing.sm,
  },
  ticketCard: {
    backgroundColor: colors.warningBg,
    borderColor: colors.warning,
    borderWidth: 1,
    borderRadius: radii.md,
    padding: spacing.md,
    marginBottom: spacing.sm,
  },
  ticketTool: { color: colors.warning, fontWeight: "800", fontSize: 15, flexShrink: 1 },
  ticketHarness: { color: colors.textMuted, fontWeight: "700", fontSize: 11, flexShrink: 0 },
  ticketSummary: { color: colors.text, fontSize: 13, marginTop: 4 },
  ticketHash: { color: colors.textMuted, fontSize: 11, marginTop: 6 },
  ticketAction: { marginTop: spacing.sm },
  filterScroll: { marginTop: spacing.sm },
  filterRow: { gap: spacing.xs },
  sessionCard: {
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
  repoName: { color: colors.text, fontWeight: "800", fontSize: 15, flexShrink: 1 },
  harnessTag: { color: colors.accent, fontSize: 11, fontWeight: "700", flexShrink: 0 },
  sessionTitle: { color: colors.text, fontSize: 13, marginTop: 4 },
  branchText: { color: colors.textMuted, fontSize: 11, marginTop: 2 },
  badgesWrap: { flexDirection: "row", flexWrap: "wrap", gap: spacing.xs, marginTop: spacing.sm },
  attentionLine: { color: colors.warning, fontSize: 12, marginTop: spacing.sm, fontWeight: "600" },
  emptyCard: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.lg,
  },
  emptyTitle: { color: colors.text, fontSize: 15, fontWeight: "700" },
  emptySub: { color: colors.textMuted, fontSize: 13, marginTop: 4, lineHeight: 19 },
});
