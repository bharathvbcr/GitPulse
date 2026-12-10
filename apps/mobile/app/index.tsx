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
import { CollapsibleAlertBanner } from "@/components/CollapsibleAlertBanner";
import { ProbeGapCard } from "@/components/ProbeGapCard";
import { SubagentTree } from "@/components/SubagentTree";
import {
  deriveCapabilityBadges,
  type ApprovalTicket,
  type ProbeGap,
  type SessionSnapshot,
} from "@/protocol/types";
import { useControlPlane } from "@/state/ControlPlaneContext";
import {
  filterProbeGaps,
  filterSessions,
  filterTickets,
  formatTicketExpiry,
  getEmptyStateModel,
  getFilterCounts,
  getSegmentCounts,
  getUrgencyStripModel,
  INBOX_FILTERS,
  INBOX_SEGMENTS,
  PROBE_GAP_FOOTNOTE,
  type InboxFilter,
  type InboxSegment,
} from "@/state/inboxSelectors";
import { colors, radii, spacing } from "@/theme/tokens";

function getConnectionDotColor(connectionState: string): string {
  switch (connectionState) {
    case "connected":
      return colors.success;
    case "connecting":
    case "handshaking":
      return colors.warning;
    case "revoked":
      return colors.danger;
    default:
      return colors.textDim;
  }
}

function getPresenceColor(session: SessionSnapshot): string {
  if (session.presence === "waiting_approval" || session.pending_approval_ids.length > 0) {
    return colors.warning;
  }
  if (session.presence === "running") {
    return colors.success;
  }
  return colors.textMuted;
}

export default function UnifiedInboxScreen() {
  const router = useRouter();
  const { state, dismissBanner, resyncNow } = useControlPlane();
  const [segment, setSegment] = useState<InboxSegment>("sessions");
  const [filter, setFilter] = useState<InboxFilter>("all");

  const segmentCounts = useMemo(
    () => getSegmentCounts(state),
    [state.sessions, state.openTickets, state.probeGaps],
  );

  const filterCounts = useMemo(
    () => getFilterCounts(state, segment),
    [state.sessions, state.openTickets, state.probeGaps, segment],
  );

  const filteredSessions = useMemo(
    () => filterSessions(state.sessions, filter),
    [state.sessions, filter],
  );

  const filteredTickets = useMemo(
    () => filterTickets(state.openTickets, filter),
    [state.openTickets, filter],
  );

  const filteredGaps = useMemo(
    () => filterProbeGaps(state.probeGaps, state.sessions, filter),
    [state.probeGaps, state.sessions, filter],
  );

  const nowSec = Math.floor(Date.now() / 1000);
  const urgencyStrip = useMemo(
    () => getUrgencyStripModel(state.openTickets, state.probeGaps, nowSec),
    [state.openTickets, state.probeGaps, nowSec],
  );

  const isPairedOrConnected =
    state.connectionState === "connected" ||
    state.pairedDevices.length > 0 ||
    state.hostEpoch > 0;

  const activeSegmentTotal =
    segment === "sessions"
      ? segmentCounts.sessions
      : segment === "approvals"
        ? segmentCounts.approvals
        : segmentCounts.gaps;

  const emptyState = useMemo(
    () =>
      getEmptyStateModel({
        segment,
        filter,
        segmentTotal: activeSegmentTotal,
        isPairedOrConnected,
      }),
    [segment, filter, activeSegmentTotal, isPairedOrConnected],
  );

  const handleUrgencyStripPress = useCallback(() => {
    if (!urgencyStrip) return;
    setSegment(urgencyStrip.targetSegment);
    setFilter("all");
  }, [urgencyStrip]);

  const refreshControl = (
    <RefreshControl
      refreshing={state.resyncing}
      onRefresh={resyncNow}
      tintColor={colors.accent}
      colors={[colors.accent]}
    />
  );

  const renderEmpty = useCallback(
    () => (
      <View style={styles.emptyCard}>
        <Text style={styles.emptyTitle}>{emptyState.title}</Text>
        <Text style={styles.emptySub}>{emptyState.subtitle}</Text>
        {emptyState.showClearFilter && (
          <Pressable
            style={styles.emptyActionBtn}
            onPress={() => setFilter("all")}
            accessibilityRole="button"
          >
            <Text style={styles.emptyActionText}>Clear filter</Text>
          </Pressable>
        )}
        {emptyState.showPairAction && (
          <Pressable
            style={styles.emptyActionBtn}
            onPress={() => router.push("/pair")}
            accessibilityRole="button"
          >
            <Text style={styles.emptyActionText}>Pair / Devices</Text>
          </Pressable>
        )}
      </View>
    ),
    [emptyState, router],
  );

  const renderSessionItem = useCallback(
    ({ item: session }: { item: SessionSnapshot }) => {
      const badges = deriveCapabilityBadges(session);
      const presenceColor = getPresenceColor(session);
      const displayPresence =
        session.pending_approval_ids.length > 0 && session.presence !== "waiting_approval"
          ? "WAITING_APPROVAL"
          : session.presence.toUpperCase();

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
            <Text style={[styles.harnessTag, { color: presenceColor }]} numberOfLines={1}>
              {session.harness.toUpperCase()} • {displayPresence}
            </Text>
          </View>

          <Text style={styles.sessionTitle}>{session.title}</Text>

          <View style={styles.branchBox}>
            <Text style={styles.branchText} numberOfLines={1}>
              {session.branch ?? "detached"} • {session.worktree_path}
            </Text>
          </View>

          <View style={styles.badgesWrap}>
            {badges.map((badge) => (
              <CapabilityBadge key={badge.label} badge={badge} />
            ))}
          </View>

          {session.attention && (
            <View style={styles.attentionRow}>
              <View style={styles.attentionDot} />
              <Text style={styles.attentionLine}>
                Attention: {session.attention}
                {session.attention_detail ? ` — ${session.attention_detail}` : ""}
              </Text>
            </View>
          )}

          <SubagentTree
            subagents={session.active_subagents}
            compact
            resetKey={session.session_key}
          />
        </Pressable>
      );
    },
    [router],
  );

  const renderTicketItem = useCallback(
    ({ item: ticket }: { item: ApprovalTicket }) => (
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
          <Text style={styles.ticketHarness}>
            {ticket.harness.toUpperCase()} • {formatTicketExpiry(ticket.expires_at, nowSec)}
          </Text>
        </View>
        <Text style={styles.ticketSummary} numberOfLines={2}>
          {ticket.summary ?? ticket.cwd}
        </Text>
        <Text style={styles.ticketHash}>
          sha256: {ticket.input_sha256.slice(0, 16)}… • Tap to inspect full bytes
        </Text>
      </Pressable>
    ),
    [nowSec, router],
  );

  const renderGapItem = useCallback(
    ({ item: gap }: { item: ProbeGap }) => <ProbeGapCard gap={gap} />,
    [],
  );

  const sessionsHeader =
    urgencyStrip !== null ? (
      <Pressable
        style={[
          styles.urgencyStrip,
          urgencyStrip.tone === "danger"
            ? styles.urgencyStripDanger
            : styles.urgencyStripWarning,
        ]}
        onPress={handleUrgencyStripPress}
        accessibilityRole="button"
        accessibilityLabel={`${urgencyStrip.text}. Review in ${urgencyStrip.targetSegment} tab`}
      >
        <Text style={styles.urgencyText} numberOfLines={1}>
          {urgencyStrip.text}
        </Text>
        <Text
          style={[
            styles.urgencyCta,
            urgencyStrip.tone === "danger" ? styles.urgencyCtaDanger : undefined,
          ]}
        >
          Review ›
        </Text>
      </Pressable>
    ) : null;

  const gapsHeader =
    state.probeGaps.length > 0 ? (
      <View style={styles.gapsFootnoteBox}>
        <Text style={styles.gapsFootnoteText}>{PROBE_GAP_FOOTNOTE}</Text>
      </View>
    ) : null;

  return (
    <View style={styles.screen}>
      <View style={styles.headerContainer}>
        {/* 1. Compact Connection Status Row */}
        <View style={styles.topBar}>
          <View style={styles.connWrap}>
            <View style={styles.connRow}>
              <View
                style={[
                  styles.connDot,
                  { backgroundColor: getConnectionDotColor(state.connectionState) },
                ]}
              />
              <Text style={styles.connStatus} numberOfLines={1}>
                Relay: {state.connectionState.toUpperCase()}
                {state.resyncing ? " • RESYNCING" : ""}
              </Text>
            </View>
            <Text style={styles.epochMeta} numberOfLines={1}>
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

        {/* 2. Collapsible Alert Banner */}
        <CollapsibleAlertBanner banners={state.banners} onDismiss={dismissBanner} />

        {/* 3. Three-Way Segmented Control */}
        <View style={styles.segmentedControl} accessibilityRole="tablist">
          {INBOX_SEGMENTS.map((seg) => {
            const isActive = segment === seg.id;
            const count =
              seg.id === "sessions"
                ? segmentCounts.sessions
                : seg.id === "approvals"
                  ? segmentCounts.approvals
                  : segmentCounts.gaps;
            const countStyle =
              !isActive && count > 0
                ? seg.id === "approvals"
                  ? styles.segmentCountWarning
                  : seg.id === "gaps"
                    ? styles.segmentCountDanger
                    : undefined
                : undefined;

            return (
              <Pressable
                key={seg.id}
                style={[styles.segmentTab, isActive && styles.segmentTabActive]}
                onPress={() => setSegment(seg.id)}
                accessibilityRole="tab"
                accessibilityState={{ selected: isActive }}
              >
                <Text
                  style={[styles.segmentLabel, isActive && styles.segmentLabelActive]}
                  numberOfLines={1}
                >
                  {seg.label}{" "}
                  <Text style={countStyle}>({count})</Text>
                </Text>
              </Pressable>
            );
          })}
        </View>

        {/* 4. Secondary Horizontal Harness Filter Row */}
        <ScrollView
          horizontal
          showsHorizontalScrollIndicator={false}
          style={styles.filterScroll}
          contentContainerStyle={styles.filterRow}
        >
          {INBOX_FILTERS.map((f) => {
            const isActive = filter === f.id;
            const count = filterCounts[f.id];
            return (
              <Pressable
                key={f.id}
                style={[styles.filterChip, isActive && styles.filterChipActive]}
                onPress={() => setFilter(f.id)}
                accessibilityRole="button"
                accessibilityState={{ selected: isActive }}
              >
                <Text style={[styles.filterText, isActive && styles.filterTextActive]}>
                  {f.label} ({count})
                </Text>
              </Pressable>
            );
          })}
        </ScrollView>
      </View>

      {/* 5. Homogeneous Virtualized List for the Active Segment */}
      <View style={styles.listWrap}>
        {segment === "sessions" && (
          <FlashList
            data={filteredSessions}
            keyExtractor={(item: SessionSnapshot) => item.session_key}
            renderItem={renderSessionItem}
            ListHeaderComponent={sessionsHeader}
            ListEmptyComponent={renderEmpty}
            refreshControl={refreshControl}
            contentContainerStyle={styles.listContent}
          />
        )}

        {segment === "approvals" && (
          <FlashList
            data={filteredTickets}
            keyExtractor={(item: ApprovalTicket) => item.ticket_id}
            renderItem={renderTicketItem}
            ListEmptyComponent={renderEmpty}
            refreshControl={refreshControl}
            contentContainerStyle={styles.listContent}
          />
        )}

        {segment === "gaps" && (
          <FlashList
            data={filteredGaps}
            keyExtractor={(item: ProbeGap) => item.id}
            renderItem={renderGapItem}
            ListHeaderComponent={gapsHeader}
            ListEmptyComponent={renderEmpty}
            refreshControl={refreshControl}
            contentContainerStyle={styles.listContent}
          />
        )}
      </View>
    </View>
  );
}

const styles = StyleSheet.create({
  screen: { flex: 1, backgroundColor: colors.bg },
  headerContainer: {
    paddingHorizontal: spacing.lg,
    paddingTop: spacing.md,
    paddingBottom: spacing.xs,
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
    paddingVertical: spacing.sm,
    marginBottom: spacing.sm,
    gap: spacing.sm,
  },
  connWrap: { flex: 1, minWidth: 0 },
  connRow: { flexDirection: "row", alignItems: "center", gap: 6 },
  connDot: { width: 8, height: 8, borderRadius: radii.pill },
  connStatus: { fontSize: 12, fontWeight: "700", color: colors.text },
  epochMeta: { fontSize: 11, fontFamily: "Courier", color: colors.textMuted, marginTop: 2 },
  topActions: { flexDirection: "row", gap: spacing.xs + 2 },
  smallBtn: {
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.sm + 2,
    paddingVertical: spacing.xs + 2,
  },
  accentBtn: { borderColor: colors.accent },
  smallBtnText: { color: colors.text, fontSize: 12, fontWeight: "700" },
  accentBtnText: { color: colors.accent },
  segmentedControl: {
    flexDirection: "row",
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: 4,
    gap: 4,
  },
  segmentTab: {
    flex: 1,
    paddingVertical: spacing.sm,
    paddingHorizontal: spacing.xs,
    borderRadius: radii.sm,
    alignItems: "center",
    justifyContent: "center",
  },
  segmentTabActive: {
    backgroundColor: colors.accent,
  },
  segmentLabel: {
    color: colors.textMuted,
    fontSize: 12,
    fontWeight: "600",
  },
  segmentLabelActive: {
    color: colors.bg,
    fontWeight: "800",
  },
  segmentCountWarning: {
    color: colors.warning,
    fontWeight: "700",
  },
  segmentCountDanger: {
    color: colors.danger,
    fontWeight: "700",
  },
  filterScroll: {
    marginTop: spacing.sm,
    marginHorizontal: -spacing.lg,
  },
  filterRow: {
    paddingHorizontal: spacing.lg,
    paddingVertical: 2,
    gap: spacing.xs + 2,
  },
  filterChip: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.pill,
    paddingHorizontal: spacing.md,
    paddingVertical: 5,
  },
  filterChipActive: {
    backgroundColor: colors.infoBg,
    borderColor: colors.accent,
  },
  filterText: { color: colors.textMuted, fontSize: 12, fontWeight: "600" },
  filterTextActive: { color: colors.accent, fontWeight: "700" },
  listWrap: { flex: 1 },
  listContent: {
    paddingHorizontal: spacing.lg,
    paddingTop: spacing.sm,
    paddingBottom: 48,
  },
  urgencyStrip: {
    flexDirection: "row",
    alignItems: "center",
    justifyContent: "space-between",
    gap: spacing.sm,
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderLeftWidth: 3,
    borderRadius: radii.md,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm + 1,
    marginBottom: spacing.md,
  },
  urgencyStripWarning: {
    borderLeftColor: colors.warning,
  },
  urgencyStripDanger: {
    borderLeftColor: colors.danger,
  },
  urgencyText: {
    flex: 1,
    color: colors.text,
    fontSize: 12,
    fontWeight: "600",
  },
  urgencyCta: {
    color: colors.warning,
    fontSize: 12,
    fontWeight: "700",
  },
  urgencyCtaDanger: {
    color: colors.danger,
  },
  gapsFootnoteBox: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm,
    marginBottom: spacing.md,
  },
  gapsFootnoteText: {
    color: colors.textMuted,
    fontSize: 12,
    lineHeight: 17,
  },
  ticketCard: {
    backgroundColor: colors.warningBg,
    borderColor: colors.warning,
    borderWidth: 1,
    borderRadius: radii.md,
    padding: spacing.md,
    marginBottom: spacing.sm,
  },
  ticketTool: { color: colors.warning, fontWeight: "800", fontSize: 15 },
  ticketHarness: { color: colors.textMuted, fontWeight: "700", fontSize: 11 },
  ticketSummary: { color: colors.text, fontSize: 13, marginTop: 4 },
  ticketHash: { color: colors.textMuted, fontFamily: "Courier", fontSize: 11, marginTop: 6 },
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
  harnessTag: { fontSize: 11, fontWeight: "700", fontFamily: "Courier" },
  sessionTitle: { color: colors.text, fontSize: 13, fontWeight: "500", marginTop: 4 },
  branchBox: {
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.sm,
    paddingVertical: 4,
    marginTop: spacing.xs + 2,
  },
  branchText: { color: colors.textMuted, fontFamily: "Courier", fontSize: 11 },
  badgesWrap: {
    flexDirection: "row",
    flexWrap: "wrap",
    gap: spacing.xs,
    marginTop: spacing.sm,
  },
  attentionRow: {
    flexDirection: "row",
    alignItems: "center",
    gap: 6,
    marginTop: spacing.sm,
  },
  attentionDot: {
    width: 6,
    height: 6,
    borderRadius: radii.pill,
    backgroundColor: colors.warning,
  },
  attentionLine: { color: colors.warning, fontSize: 12, fontWeight: "600", flex: 1 },
  emptyCard: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.lg,
  },
  emptyTitle: { color: colors.text, fontSize: 15, fontWeight: "700" },
  emptySub: { color: colors.textMuted, fontSize: 13, marginTop: 4, lineHeight: 19 },
  emptyActionBtn: {
    marginTop: spacing.md,
    alignSelf: "flex-start",
    backgroundColor: colors.infoBg,
    borderWidth: 1,
    borderColor: colors.accent,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.xs + 2,
  },
  emptyActionText: {
    color: colors.accent,
    fontSize: 12,
    fontWeight: "700",
  },
});
