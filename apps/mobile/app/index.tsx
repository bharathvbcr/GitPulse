import { useCallback, useMemo, useState } from "react";
import {
  Pressable,
  RefreshControl,
  ScrollView,
  StyleSheet,
  Text,
  View,
} from "react-native";
import { FlashList } from "@shopify/flash-list";
import { useRouter } from "expo-router";
import { CapabilityBadge } from "@/components/CapabilityBadge";
import { ProbeGapCard } from "@/components/ProbeGapCard";
import { SubagentTree } from "@/components/SubagentTree";
import {
  deriveCapabilityBadges,
  type BannerAlert,
} from "@/protocol/types";
import { useControlPlane } from "@/state/ControlPlaneContext";
import {
  buildInboxFeedItems,
  computeInboxFilterCounts,
  formatTicketExpiry,
  getFilterLabel,
  INBOX_FILTERS,
  type InboxFeedItem,
  type InboxFilter,
} from "@/state/inboxSelectors";
import { colors, radii, spacing } from "@/theme/tokens";

const STICKY_FILTER_INDICES = [0];

function highestBannerSeverity(banners: readonly BannerAlert[]): BannerAlert["severity"] {
  if (banners.some((b) => b.severity === "error")) return "error";
  if (banners.some((b) => b.severity === "warning")) return "warning";
  return "info";
}

function presenceAccentColor(presence: string): string {
  if (presence === "waiting_approval") return colors.warning;
  if (presence === "running") return colors.success;
  if (presence === "idle" || presence === "parked") return colors.textMuted;
  return colors.accent;
}

export default function UnifiedInboxScreen() {
  const router = useRouter();
  const { state, dismissBanner, resyncNow } = useControlPlane();
  const [filter, setFilter] = useState<InboxFilter>("all");
  const [alertsExpanded, setAlertsExpanded] = useState(false);

  const filterCounts = useMemo(
    () =>
      computeInboxFilterCounts({
        sessions: state.sessions,
        openTickets: state.openTickets,
        probeGaps: state.probeGaps,
      }),
    [state.sessions, state.openTickets, state.probeGaps],
  );

  const feedItems = useMemo<InboxFeedItem[]>(
    () =>
      buildInboxFeedItems(
        {
          sessions: state.sessions,
          openTickets: state.openTickets,
          probeGaps: state.probeGaps,
        },
        filter,
      ),
    [state.sessions, state.openTickets, state.probeGaps, filter],
  );

  const listExtraData = useMemo(
    () => ({ filter, filterCounts }),
    [filter, filterCounts],
  );

  const renderHeader = useCallback(() => {
    const banners = state.banners;
    const summarySeverity = banners.length > 0 ? highestBannerSeverity(banners) : "info";
    const summaryStyle =
      summarySeverity === "error"
        ? styles.bannerError
        : summarySeverity === "warning"
          ? styles.bannerWarn
          : styles.bannerInfo;
    const summaryTextStyle =
      summarySeverity === "error"
        ? styles.alertTextError
        : summarySeverity === "warning"
          ? styles.alertTextWarn
          : styles.alertTextInfo;

    return (
      <View style={styles.headerWrap}>
        {/* Connection & Header Bar */}
        <View style={styles.topBar}>
          <View style={styles.topStatusCol}>
            <View style={styles.connRow}>
              <View
                style={[
                  styles.connDot,
                  state.connectionState === "connected"
                    ? styles.connDotConnected
                    : state.connectionState === "revoked"
                      ? styles.connDotError
                      : styles.connDotIdle,
                ]}
              />
              <Text style={styles.connStatus} numberOfLines={1}>
                Relay: {state.connectionState.toUpperCase()}
                {state.resyncing ? " • RESYNCING" : ""}
              </Text>
            </View>
            <Text style={styles.epochMeta}>
              epoch {state.hostEpoch} • seq {state.lastSeq}
            </Text>
          </View>
          <View style={styles.topActions}>
            <Pressable style={styles.smallBtn} onPress={resyncNow}>
              <Text style={styles.smallBtnText}>Resync</Text>
            </Pressable>
            <Pressable
              style={[styles.smallBtn, styles.accentBtn]}
              onPress={() => router.push("/pair")}
            >
              <Text style={[styles.smallBtnText, styles.accentBtnText]}>Pair / Devices</Text>
            </Pressable>
          </View>
        </View>

        {/* Alert Banners: single banner inline, multiple banners collapsed into expandable summary */}
        {banners.length === 1 && (
          <View
            style={[
              styles.banner,
              banners[0].severity === "error"
                ? styles.bannerError
                : banners[0].severity === "warning"
                  ? styles.bannerWarn
                  : styles.bannerInfo,
            ]}
          >
            <View style={styles.bannerHeader}>
              <Text style={styles.bannerTitle}>{banners[0].title}</Text>
              <Pressable onPress={() => dismissBanner(banners[0].id)}>
                <Text style={styles.dismiss}>Dismiss</Text>
              </Pressable>
            </View>
            <Text style={styles.bannerMsg}>{banners[0].message}</Text>
          </View>
        )}

        {banners.length > 1 && (
          <View style={[styles.banner, summaryStyle]}>
            <View style={styles.alertSummaryRow}>
              <Text style={[styles.alertSummaryText, summaryTextStyle]} numberOfLines={1}>
                {banners.length} alerts • {banners[0].title}
              </Text>
              <Pressable
                accessibilityRole="button"
                accessibilityState={{ expanded: alertsExpanded }}
                onPress={() => setAlertsExpanded((prev) => !prev)}
              >
                <Text style={[styles.alertToggleText, summaryTextStyle]}>
                  {alertsExpanded ? "Collapse" : "Expand"}
                </Text>
              </Pressable>
            </View>
            {alertsExpanded && (
              <View style={styles.alertList}>
                {banners.map((banner) => (
                  <View key={banner.id} style={styles.alertItem}>
                    <View style={styles.bannerHeader}>
                      <Text style={styles.bannerTitle}>{banner.title}</Text>
                      <Pressable onPress={() => dismissBanner(banner.id)}>
                        <Text style={styles.dismiss}>Dismiss</Text>
                      </Pressable>
                    </View>
                    <Text style={styles.bannerMsg}>{banner.message}</Text>
                  </View>
                ))}
              </View>
            )}
          </View>
        )}
      </View>
    );
  }, [
    state.banners,
    state.connectionState,
    state.resyncing,
    state.hostEpoch,
    state.lastSeq,
    alertsExpanded,
    dismissBanner,
    resyncNow,
    router,
  ]);

  const renderItem = useCallback(
    ({ item }: { item: InboxFeedItem }) => {
      switch (item.type) {
        case "filter_bar":
          return (
            <View style={styles.stickyFilterWrap}>
              <ScrollView
                horizontal
                showsHorizontalScrollIndicator={false}
                contentContainerStyle={styles.filterRow}
              >
                {INBOX_FILTERS.map((f) => {
                  const active = filter === f.id;
                  const count = filterCounts[f.id] ?? 0;
                  return (
                    <Pressable
                      key={f.id}
                      accessibilityRole="button"
                      accessibilityState={{ selected: active }}
                      style={[styles.filterChip, active && styles.filterChipActive]}
                      onPress={() => setFilter(f.id)}
                    >
                      <Text style={[styles.filterText, active && styles.filterTextActive]}>
                        {f.label} ({count})
                      </Text>
                    </Pressable>
                  );
                })}
              </ScrollView>
            </View>
          );

        case "section_header":
          return (
            <View style={styles.sectionHeader}>
              <Text style={styles.sectionTitle}>
                {item.title} ({item.count})
              </Text>
              {item.subtitle && (
                <Text style={styles.sectionSubtitle}>{item.subtitle}</Text>
              )}
            </View>
          );

        case "approval": {
          const { ticket } = item;
          const expiryLabel = formatTicketExpiry(ticket.expires_at);
          return (
            <Pressable
              style={styles.ticketCard}
              onPress={() =>
                router.push({
                  pathname: "/approvals/[ticketId]",
                  params: { ticketId: ticket.ticket_id },
                })
              }
            >
              <View style={styles.rowBetween}>
                <Text style={styles.ticketTool}>{ticket.tool_name}</Text>
                <View style={styles.ticketHarnessPill}>
                  <Text style={styles.ticketHarness}>{ticket.harness.toUpperCase()}</Text>
                </View>
              </View>
              <Text style={styles.ticketSummary} numberOfLines={2}>
                {ticket.summary ?? ticket.cwd}
              </Text>
              <Text style={styles.ticketHash}>
                {expiryLabel} • sha256: {ticket.input_sha256.slice(0, 12)}…
              </Text>
            </Pressable>
          );
        }

        case "probe_gap":
          return (
            <View style={styles.cardHorizontalPad}>
              <ProbeGapCard gap={item.gap} showFootnote={false} />
            </View>
          );

        case "session": {
          const { session } = item;
          const badges = deriveCapabilityBadges(session);
          const tagColor = presenceAccentColor(session.presence);
          return (
            <Pressable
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
                <Text style={[styles.harnessTag, { color: tagColor }]}>
                  {session.harness.toUpperCase()} • {session.presence.toUpperCase()}
                </Text>
              </View>

              <Text style={styles.sessionTitle}>{session.title}</Text>
              <Text style={styles.branchText} numberOfLines={1}>
                {session.branch ?? "detached"} • {session.worktree_path}
              </Text>

              {badges.length > 0 && (
                <View style={styles.badgesWrap}>
                  {badges.map((badge) => (
                    <CapabilityBadge key={badge.label} badge={badge} />
                  ))}
                </View>
              )}

              {session.attention && (
                <Text style={styles.attentionLine}>
                  Attention: {session.attention}
                  {session.attention_detail ? ` — ${session.attention_detail}` : ""}
                </Text>
              )}

              <SubagentTree subagents={session.active_subagents} compact />
            </Pressable>
          );
        }

        case "empty": {
          const isFiltered = item.filter !== "all";
          const filterLabel = getFilterLabel(item.filter);
          return (
            <View style={styles.emptyCard}>
              {isFiltered ? (
                <>
                  <Text style={styles.emptyTitle}>No items match "{filterLabel}"</Text>
                  <Text style={styles.emptySub}>
                    {item.hasAnyData
                      ? "Switch filters or clear the active filter to see all approvals, probe gaps, and sessions."
                      : `There are currently no ${filterLabel.toLowerCase()} items in your inbox.`}
                  </Text>
                  <Pressable
                    style={styles.clearFilterBtn}
                    accessibilityRole="button"
                    onPress={() => setFilter("all")}
                  >
                    <Text style={styles.clearFilterBtnText}>Clear filter</Text>
                  </Pressable>
                </>
              ) : (
                <>
                  <Text style={styles.emptyTitle}>No active sessions yet</Text>
                  <Text style={styles.emptySub}>
                    Pair a desktop running `wayloded --relay` (Geek / Squad / Enterprise) to
                    view live Claude, Antigravity, Codex, and Manvi sessions.
                  </Text>
                </>
              )}
            </View>
          );
        }
      }
    },
    [filter, filterCounts, router],
  );

  return (
    <View style={styles.screen}>
      <FlashList<InboxFeedItem>
        data={feedItems}
        keyExtractor={(item: InboxFeedItem) => item.id}
        getItemType={(item: InboxFeedItem) => item.type}
        stickyHeaderIndices={STICKY_FILTER_INDICES}
        extraData={listExtraData}
        ListHeaderComponent={renderHeader}
        renderItem={renderItem}
        contentContainerStyle={styles.content}
        refreshControl={
          <RefreshControl
            refreshing={state.resyncing}
            onRefresh={resyncNow}
            tintColor={colors.accent}
            colors={[colors.accent]}
          />
        }
      />
    </View>
  );
}

const styles = StyleSheet.create({
  screen: { flex: 1, backgroundColor: colors.bg },
  content: { paddingBottom: 48 },
  headerWrap: {
    paddingHorizontal: spacing.lg,
    paddingTop: spacing.md,
  },
  topBar: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm + 2,
    marginBottom: spacing.sm,
    gap: spacing.sm,
  },
  topStatusCol: { flex: 1, minWidth: 0 },
  connRow: { flexDirection: "row", alignItems: "center", gap: 6 },
  connDot: { width: 8, height: 8, borderRadius: radii.pill },
  connDotConnected: { backgroundColor: colors.accent },
  connDotError: { backgroundColor: colors.danger },
  connDotIdle: { backgroundColor: colors.textDim },
  connStatus: { fontSize: 12, fontWeight: "800", color: colors.accent, flexShrink: 1 },
  epochMeta: { fontSize: 11, fontFamily: "Courier", color: colors.textDim, marginTop: 2 },
  topActions: { flexDirection: "row", gap: spacing.sm, flexShrink: 0 },
  smallBtn: {
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.xs + 2,
  },
  accentBtn: { borderColor: colors.accent },
  smallBtnText: { color: colors.text, fontSize: 12, fontWeight: "700" },
  accentBtnText: { color: colors.accent },
  banner: {
    borderRadius: radii.md,
    borderWidth: 1,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm + 2,
    marginBottom: spacing.sm,
  },
  bannerWarn: { backgroundColor: colors.warningBg, borderColor: colors.warning },
  bannerError: { backgroundColor: colors.dangerBg, borderColor: colors.danger },
  bannerInfo: { backgroundColor: colors.infoBg, borderColor: colors.info },
  bannerHeader: { flexDirection: "row", justifyContent: "space-between", marginBottom: 4 },
  bannerTitle: { color: colors.text, fontWeight: "800", fontSize: 13 },
  dismiss: { color: colors.textMuted, fontSize: 12, fontWeight: "600" },
  bannerMsg: { color: colors.text, fontSize: 12, lineHeight: 17 },
  alertSummaryRow: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    gap: spacing.sm,
  },
  alertSummaryText: { fontSize: 12, fontWeight: "700", flex: 1 },
  alertToggleText: {
    fontSize: 12,
    fontWeight: "700",
    textDecorationLine: "underline",
  },
  alertTextWarn: { color: colors.warning },
  alertTextError: { color: colors.danger },
  alertTextInfo: { color: colors.info },
  alertList: {
    marginTop: spacing.sm,
    paddingTop: spacing.sm,
    borderTopWidth: 1,
    borderTopColor: colors.border,
    gap: spacing.sm,
  },
  alertItem: {
    paddingBottom: spacing.xs,
  },
  stickyFilterWrap: {
    backgroundColor: colors.bg,
    paddingHorizontal: spacing.lg,
    paddingVertical: spacing.sm,
    borderBottomWidth: StyleSheet.hairlineWidth,
    borderBottomColor: colors.border,
  },
  filterRow: { gap: spacing.xs },
  filterChip: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.pill,
    paddingHorizontal: spacing.md,
    paddingVertical: 6,
  },
  filterChipActive: { backgroundColor: colors.infoBg, borderColor: colors.accent },
  filterText: { color: colors.textMuted, fontSize: 12, fontWeight: "600" },
  filterTextActive: { color: colors.accent },
  sectionHeader: {
    paddingHorizontal: spacing.lg,
    marginTop: spacing.md,
    marginBottom: spacing.sm,
  },
  sectionTitle: {
    fontSize: 11,
    fontWeight: "800",
    color: colors.textMuted,
    textTransform: "uppercase",
    letterSpacing: 0.5,
  },
  sectionSubtitle: {
    fontSize: 12,
    color: colors.textMuted,
    marginTop: 2,
  },
  cardHorizontalPad: {
    paddingHorizontal: spacing.lg,
  },
  ticketCard: {
    backgroundColor: colors.surface,
    borderColor: colors.warning,
    borderWidth: 1,
    borderRadius: radii.md,
    padding: spacing.md,
    marginHorizontal: spacing.lg,
    marginBottom: spacing.sm,
  },
  ticketTool: { color: colors.text, fontWeight: "800", fontSize: 15 },
  ticketHarnessPill: {
    backgroundColor: colors.warningBg,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.sm,
    paddingVertical: 2,
  },
  ticketHarness: { color: colors.warning, fontWeight: "700", fontSize: 11 },
  ticketSummary: { color: colors.text, fontSize: 13, marginTop: 4 },
  ticketHash: { color: colors.warning, fontFamily: "Courier", fontSize: 11, marginTop: 6 },
  sessionCard: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.md,
    marginHorizontal: spacing.lg,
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
  branchText: { color: colors.textDim, fontFamily: "Courier", fontSize: 11, marginTop: 2 },
  badgesWrap: { flexDirection: "row", flexWrap: "wrap", gap: spacing.xs, marginTop: spacing.sm },
  attentionLine: { color: colors.warning, fontSize: 12, marginTop: spacing.sm, fontWeight: "600" },
  emptyCard: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.lg,
    marginHorizontal: spacing.lg,
    marginTop: spacing.md,
  },
  emptyTitle: { color: colors.text, fontSize: 15, fontWeight: "700" },
  emptySub: { color: colors.textMuted, fontSize: 13, marginTop: 4, lineHeight: 19 },
  clearFilterBtn: {
    alignSelf: "flex-start",
    marginTop: spacing.md,
    backgroundColor: colors.infoBg,
    borderWidth: 1,
    borderColor: colors.accent,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.xs + 2,
  },
  clearFilterBtnText: {
    color: colors.accent,
    fontSize: 12,
    fontWeight: "700",
  },
});
