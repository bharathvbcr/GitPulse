import { useMemo, useState } from "react";
import { Pressable, ScrollView, StyleSheet, Text, View } from "react-native";
import { useRouter } from "expo-router";
import { CapabilityBadge } from "@/components/CapabilityBadge";
import {
  FreshnessBanner,
  RelativeUpdateStamp,
  TicketExpiryBadge,
} from "@/components/FreshnessBanner";
import { ProbeGapCard } from "@/components/ProbeGapCard";
import { SubagentTree } from "@/components/SubagentTree";
import {
  filterInboxSessions,
  formatDirtyFilesBadge,
  type InboxFilter,
} from "@/inbox/filterSessions";
import {
  deriveCapabilityBadges,
  getSessionDirtyFileCount,
  type SessionSnapshot,
} from "@/protocol/types";
import { useControlPlane } from "@/state/ControlPlaneContext";
import { colors, radii, spacing } from "@/theme/tokens";
import { Button, Chip, MONO_FONT_FAMILY, MonoText, ScreenLayout } from "@/ui";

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
  const { state, dismissBanner } = useControlPlane();
  const [filter, setFilter] = useState<InboxFilter>("all");
  const isReadOnly = state.connectionState !== "connected";

  const filteredSessions = useMemo<readonly SessionSnapshot[]>(
    () => filterInboxSessions(state.sessions, state.probeGaps, filter),
    [state.sessions, state.probeGaps, filter],
  );

  return (
    <ScreenLayout keyboardAvoiding={false}>
      {/* Shared Connection & Snapshot Freshness Banner */}
      <FreshnessBanner
        rightAction={
          <Button
            size="sm"
            variant="secondaryAccent"
            label="Pair / Devices"
            onPress={() => router.push("/pair")}
          />
        }
      />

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
            <View
              key={ticket.ticket_id}
              style={[styles.ticketCard, isReadOnly && styles.cachedCard]}
            >
              <View style={styles.rowBetween}>
                <Text style={styles.ticketTool} numberOfLines={1}>
                  {ticket.tool_name}
                </Text>
                <View style={styles.ticketBadges}>
                  <Text style={styles.ticketHarness}>{ticket.harness.toUpperCase()}</Text>
                  <TicketExpiryBadge expiresAtSec={ticket.expires_at} />
                </View>
              </View>
              <Text style={styles.ticketSummary} numberOfLines={2}>
                {ticket.summary ?? ticket.cwd}
              </Text>
              <MonoText style={styles.ticketHash} numberOfLines={1} ellipsizeMode="middle">
                sha256: {ticket.input_sha256.slice(0, 16)}…
              </MonoText>
              {isReadOnly && (
                <View style={styles.ticketFooter}>
                  <Text style={styles.ticketFooterText}>
                    {state.connectionState === "revoked"
                      ? "Revoked · Signing disabled"
                      : "Offline · Signing disabled"}
                  </Text>
                </View>
              )}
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
        <View style={[styles.section, isReadOnly && styles.cachedSection]}>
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
            const dirtyCount = getSessionDirtyFileCount(session);
            const dirtyBadge = formatDirtyFilesBadge(dirtyCount);
            return (
              <Pressable
                key={session.session_key}
                accessibilityRole="button"
                accessibilityLabel={`Open session ${session.repo_label}: ${session.title}`}
                style={[styles.sessionCard, isReadOnly && styles.cachedCard]}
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
                  <View
                    style={[
                      styles.dirtyBadge,
                      dirtyBadge.tone === "dirty"
                        ? styles.dirtyBadgeWarn
                        : dirtyBadge.tone === "clean"
                          ? styles.dirtyBadgeClean
                          : styles.dirtyBadgeUnknown,
                    ]}
                  >
                    <Text
                      style={[
                        styles.dirtyBadgeText,
                        dirtyBadge.tone === "dirty"
                          ? styles.dirtyBadgeTextWarn
                          : styles.dirtyBadgeTextClean,
                      ]}
                    >
                      {dirtyBadge.label}
                    </Text>
                  </View>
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

                <RelativeUpdateStamp timestampMs={session.updated_at_ms} cached={isReadOnly} />
              </Pressable>
            );
          })
        )}
      </View>
    </ScreenLayout>
  );
}

const styles = StyleSheet.create({
  cachedCard: { opacity: 0.72 },
  cachedSection: { opacity: 0.72 },
  ticketBadges: { flexDirection: "row", alignItems: "center", gap: spacing.xs, flexShrink: 0 },
  ticketFooter: {
    marginTop: spacing.sm,
    paddingTop: spacing.xs,
    borderTopWidth: 1,
    borderTopColor: colors.border,
  },
  ticketFooterText: {
    color: colors.textMuted,
    fontFamily: MONO_FONT_FAMILY,
    fontSize: 11,
  },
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
  dirtyBadge: {
    borderWidth: 1,
    borderRadius: radii.pill,
    paddingHorizontal: spacing.sm,
    paddingVertical: 2,
  },
  dirtyBadgeWarn: {
    backgroundColor: colors.warningBg,
    borderColor: colors.warning,
  },
  dirtyBadgeClean: {
    backgroundColor: colors.surfaceElevated,
    borderColor: colors.border,
  },
  dirtyBadgeUnknown: {
    backgroundColor: colors.surface,
    borderColor: colors.border,
    borderStyle: "dashed",
  },
  dirtyBadgeText: {
    fontSize: 11,
    fontWeight: "700",
  },
  dirtyBadgeTextWarn: {
    color: colors.warning,
  },
  dirtyBadgeTextClean: {
    color: colors.textMuted,
  },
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
