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
import {
  FreshnessBanner,
  RelativeUpdateStamp,
  TicketExpiryBadge,
} from "@/components/FreshnessBanner";
import { ProbeGapCard } from "@/components/ProbeGapCard";
import { SessionSpendBadge } from "@/components/SessionSpendBadge";
import { SubagentTree } from "@/components/SubagentTree";
import { formatDirtyFilesBadge } from "@/inbox/filterSessions";
import {
  deriveCapabilityBadges,
  getSessionDirtyFileCount,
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
import { Button, Chip, MONO_FONT_FAMILY, MonoText, ScreenLayout } from "@/ui";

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
  const isReadOnly = state.connectionState !== "connected";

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
    () => ({ filter, filterCounts, isReadOnly, connectionState: state.connectionState }),
    [filter, filterCounts, isReadOnly, state.connectionState],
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
              <Button
                size="sm"
                variant="ghost"
                label="Dismiss"
                onPress={() => dismissBanner(banners[0].id)}
              />
            </View>
            <Text style={styles.bannerMsg}>{banners[0].message}</Text>
            {banners[0].session_key && (
              <Pressable
                style={styles.bannerLink}
                onPress={() =>
                  router.push({
                    pathname: "/sessions/[key]",
                    params: { key: encodeURIComponent(banners[0].session_key!) },
                  })
                }
              >
                <Text style={styles.bannerLinkText}>Inspect Session →</Text>
              </Pressable>
            )}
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
                      <Button
                        size="sm"
                        variant="ghost"
                        label="Dismiss"
                        onPress={() => dismissBanner(banner.id)}
                      />
                    </View>
                    <Text style={styles.bannerMsg}>{banner.message}</Text>
                    {banner.session_key && (
                      <Pressable
                        style={styles.bannerLink}
                        onPress={() =>
                          router.push({
                            pathname: "/sessions/[key]",
                            params: { key: encodeURIComponent(banner.session_key!) },
                          })
                        }
                      >
                        <Text style={styles.bannerLinkText}>Inspect Session →</Text>
                      </Pressable>
                    )}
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
    alertsExpanded,
    dismissBanner,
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
                  const count = filterCounts[f.id] ?? 0;
                  return (
                    <Chip
                      key={f.id}
                      label={`${f.label} (${count})`}
                      selected={filter === f.id}
                      onPress={() => setFilter(f.id)}
                    />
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
          const openTicket = () =>
            router.push({
              pathname: "/approvals/[ticketId]",
              params: { ticketId: ticket.ticket_id },
            });
          return (
            <Pressable
              style={[styles.ticketCard, isReadOnly && styles.cachedCard]}
              accessibilityRole="button"
              accessibilityLabel={`Open approval ${ticket.tool_name}: ${expiryLabel}`}
              onPress={openTicket}
            >
              <View style={styles.rowBetween}>
                <Text style={styles.ticketTool} numberOfLines={1}>
                  {ticket.tool_name}
                </Text>
                <View style={styles.ticketBadges}>
                  <View style={styles.ticketHarnessPill}>
                    <Text style={styles.ticketHarness}>{ticket.harness.toUpperCase()}</Text>
                  </View>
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
                onPress={openTicket}
              />
            </Pressable>
          );
        }

        case "probe_gap":
          return (
            <View style={[styles.cardHorizontalPad, isReadOnly && styles.cachedSection]}>
              <ProbeGapCard gap={item.gap} showFootnote={false} />
            </View>
          );

        case "session": {
          const { session } = item;
          const badges = deriveCapabilityBadges(session);
          const tagColor = presenceAccentColor(session.presence);
          const dirtyBadge = formatDirtyFilesBadge(getSessionDirtyFileCount(session));
          return (
            <Pressable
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
                <Text style={[styles.harnessTag, { color: tagColor }]} numberOfLines={1}>
                  {session.harness.toUpperCase()} • {session.presence.toUpperCase()}
                </Text>
              </View>

              <Text style={styles.sessionTitle}>{session.title}</Text>
              <MonoText style={styles.branchText} numberOfLines={1} ellipsizeMode="middle">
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

              <SessionSpendBadge spend={session.spend} />

              {session.attention && (
                <Text style={styles.attentionLine}>
                  Attention: {session.attention}
                  {session.attention_detail ? ` — ${session.attention_detail}` : ""}
                </Text>
              )}

              <SubagentTree subagents={session.active_subagents} compact />

              <RelativeUpdateStamp timestampMs={session.updated_at_ms} cached={isReadOnly} />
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
    [filter, filterCounts, isReadOnly, state.connectionState, router],
  );

  return (
    <ScreenLayout scroll={false} padded={false} keyboardAvoiding={false}>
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
  content: { paddingBottom: 48 },
  headerWrap: {
    paddingHorizontal: spacing.lg,
    paddingTop: spacing.md,
  },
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
  bannerHeader: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    gap: spacing.sm,
    marginBottom: 4,
  },
  bannerTitle: { color: colors.text, fontWeight: "800", fontSize: 13, flex: 1, flexShrink: 1 },
  bannerMsg: { color: colors.text, fontSize: 12, lineHeight: 17 },
  bannerLink: { marginTop: spacing.xs + 2, alignSelf: "flex-start" },
  bannerLinkText: { color: colors.accent, fontSize: 12, fontWeight: "700" },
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
  ticketHash: { color: colors.warning, fontSize: 11, marginTop: 6 },
  ticketAction: { marginTop: spacing.sm },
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
  branchText: { color: colors.textDim, fontSize: 11, marginTop: 2 },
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
