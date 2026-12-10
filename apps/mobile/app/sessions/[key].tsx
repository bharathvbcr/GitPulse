import { useState } from "react";
import { Pressable, ScrollView, StyleSheet, Text, View } from "react-native";
import { useLocalSearchParams, useRouter } from "expo-router";
import { BlastRadiusCard } from "@/components/BlastRadiusCard";
import { CapabilityBadge } from "@/components/CapabilityBadge";
import { DiffHunkList } from "@/components/DiffHunkList";
import { HostActionsPanel } from "@/components/HostActionsPanel";
import { SteeringBar } from "@/components/SteeringBar";
import { SubagentTree } from "@/components/SubagentTree";
import { formatDirtyFilesBadge } from "@/inbox/filterSessions";
import { deriveCapabilityBadges } from "@/protocol/types";
import { useControlPlane } from "@/state/ControlPlaneContext";
import { colors, radii, spacing } from "@/theme/tokens";

type DetailTab = "overview" | "diff" | "actions";

const TABS: ReadonlyArray<{ readonly id: DetailTab; readonly label: string }> = [
  { id: "overview", label: "Overview" },
  { id: "diff", label: "Diff & Impact" },
  { id: "actions", label: "Host Actions" },
];

export default function SessionDetailScreen() {
  const { key } = useLocalSearchParams<{ key: string }>();
  const router = useRouter();
  const { state, requestWorkspaceInspection } = useControlPlane();
  const [activeTab, setActiveTab] = useState<DetailTab>("overview");

  const decodedKey = key ? decodeURIComponent(key) : "";
  const session = state.sessions.find((s) => s.session_key === decodedKey);

  if (!session) {
    return (
      <View style={styles.emptyWrap}>
        <Text style={styles.emptyTitle}>Session Not Found</Text>
        <Text style={styles.emptyBody}>Session `{decodedKey}` is no longer active.</Text>
      </View>
    );
  }

  const badges = deriveCapabilityBadges(session);
  const dirtyBadge = formatDirtyFilesBadge(session.dirty_files);
  const sessionTickets = state.openTickets.filter((t) =>
    session.pending_approval_ids.includes(t.ticket_id),
  );
  const streamProgress = state.workspaceStreams[session.session_key];

  const handleRefreshWorkspaceDiff = () => {
    requestWorkspaceInspection({
      request_id: `ws-inspect-${Date.now()}`,
      session_key: session.session_key,
      kind: "workspace_bundle",
    });
  };

  return (
    <View style={styles.screen}>
      {/* Compact Persistent Session Header */}
      <View style={styles.topHeader}>
        <View style={styles.rowBetween}>
          <Text style={styles.repoLabel} numberOfLines={1}>
            {session.repo_label}
          </Text>
          <Text style={styles.harness}>
            {session.harness.toUpperCase()} • {session.presence}
          </Text>
        </View>
        <View style={styles.rowBetween}>
          <Text style={styles.meta} numberOfLines={1}>
            {session.branch ?? "detached"} • {session.worktree_path}
          </Text>
          <Text style={styles.dirtyMeta}>{dirtyBadge.label}</Text>
        </View>

        {/* Three-Tab Control Deck Switcher */}
        <View style={styles.tabBar}>
          {TABS.map((tab) => {
            const active = activeTab === tab.id;
            return (
              <Pressable
                key={tab.id}
                style={[styles.tabBtn, active && styles.tabBtnActive]}
                onPress={() => setActiveTab(tab.id)}
              >
                <Text style={[styles.tabText, active && styles.tabTextActive]}>
                  {tab.label}
                </Text>
              </Pressable>
            );
          })}
        </View>
      </View>

      {/* Tab 1: Overview */}
      {activeTab === "overview" && (
        <ScrollView style={styles.tabScroll} contentContainerStyle={styles.content}>
          <View style={styles.headerCard}>
            <Text style={styles.title}>{session.title}</Text>
            <View style={styles.badgesWrap}>
              {badges.map((b) => (
                <CapabilityBadge key={b.label} badge={b} />
              ))}
            </View>

            <SubagentTree subagents={session.active_subagents} />

            <Pressable
              style={styles.ptyBtn}
              onPress={() =>
                router.push({
                  pathname: "/pty/[sessionKey]",
                  params: { sessionKey: encodeURIComponent(session.session_key) },
                })
              }
            >
              <Text style={styles.ptyBtnText}>
                Open Opt-In PTY Drawer (Read-Only Default)
              </Text>
            </Pressable>
          </View>

          {sessionTickets.length > 0 && (
            <View style={styles.section}>
              <Text style={styles.sectionTitle}>Pending Approvals</Text>
              {sessionTickets.map((ticket) => (
                <Pressable
                  key={ticket.ticket_id}
                  style={styles.approvalPill}
                  onPress={() =>
                    router.push({
                      pathname: "/approvals/[ticketId]",
                      params: { ticketId: ticket.ticket_id },
                    })
                  }
                >
                  <Text style={styles.approvalTitle}>
                    {ticket.tool_name} • {ticket.input_sha256.slice(0, 12)}…
                  </Text>
                  <Text style={styles.approvalSub}>Tap to open native approval sheet</Text>
                </Pressable>
              ))}
            </View>
          )}

          <SteeringBar session={session} />
        </ScrollView>
      )}

      {/* Tab 2: Diff & Impact — FlashList owns the full vertical scroll area (no nested ScrollView) */}
      {activeTab === "diff" && (
        <View style={styles.diffTabContainer}>
          <DiffHunkList
            files={session.diff_files ?? []}
            emptyMessage="No uncommitted diff hunks loaded yet. Tap Stream Workspace Diff to fetch via FrameClass::Workspace."
            ListHeaderComponent={
              <View style={styles.diffHeader}>
                <View style={styles.streamBar}>
                  <View style={styles.streamMetaWrap}>
                    <Text style={styles.streamTitle}>Workspace Diff Stream</Text>
                    <Text style={styles.streamSub}>
                      {streamProgress
                        ? streamProgress.complete
                          ? `Complete • ${streamProgress.received_chunks}/${streamProgress.total_chunks} chunks (${Math.round(streamProgress.received_bytes / 1024)} KiB)`
                          : `Streaming ${streamProgress.received_chunks}/${streamProgress.total_chunks} chunks…`
                        : `${(session.diff_files ?? []).length} files loaded`}
                    </Text>
                  </View>
                  <Pressable style={styles.streamBtn} onPress={handleRefreshWorkspaceDiff}>
                    <Text style={styles.streamBtnText}>Stream Diff</Text>
                  </Pressable>
                </View>

                {session.blast_radius && <BlastRadiusCard summary={session.blast_radius} />}
              </View>
            }
          />
        </View>
      )}

      {/* Tab 3: Host Actions */}
      {activeTab === "actions" && (
        <ScrollView style={styles.tabScroll} contentContainerStyle={styles.content}>
          <HostActionsPanel session={session} />
        </ScrollView>
      )}
    </View>
  );
}

const styles = StyleSheet.create({
  screen: { flex: 1, backgroundColor: colors.bg },
  topHeader: {
    backgroundColor: colors.surface,
    borderBottomWidth: 1,
    borderBottomColor: colors.border,
    paddingHorizontal: spacing.lg,
    paddingTop: spacing.md,
    paddingBottom: spacing.sm,
    gap: 4,
  },
  tabBar: {
    flexDirection: "row",
    gap: spacing.xs,
    marginTop: spacing.sm,
  },
  tabBtn: {
    flex: 1,
    paddingVertical: spacing.xs + 3,
    borderRadius: radii.sm,
    borderWidth: 1,
    borderColor: colors.border,
    backgroundColor: colors.bg,
    alignItems: "center",
  },
  tabBtnActive: {
    backgroundColor: colors.infoBg,
    borderColor: colors.accent,
  },
  tabText: { color: colors.textMuted, fontSize: 12, fontWeight: "700" },
  tabTextActive: { color: colors.text },
  tabScroll: { flex: 1 },
  content: { padding: spacing.lg, paddingBottom: 48 },
  diffTabContainer: { flex: 1, paddingHorizontal: spacing.md, paddingTop: spacing.sm },
  diffHeader: { gap: spacing.sm, marginBottom: spacing.sm },
  streamBar: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.md,
    gap: spacing.sm,
  },
  streamMetaWrap: { flex: 1 },
  streamTitle: { color: colors.text, fontSize: 13, fontWeight: "800" },
  streamSub: { color: colors.textMuted, fontFamily: "Courier", fontSize: 11, marginTop: 2 },
  streamBtn: {
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.accent,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.xs + 2,
  },
  streamBtnText: { color: colors.accent, fontSize: 12, fontWeight: "700" },
  emptyWrap: { flex: 1, backgroundColor: colors.bg, justifyContent: "center", padding: spacing.xl },
  emptyTitle: { color: colors.text, fontSize: 18, fontWeight: "800" },
  emptyBody: { color: colors.textMuted, fontSize: 13, marginTop: 6 },
  headerCard: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.md,
    marginBottom: spacing.md,
  },
  rowBetween: { flexDirection: "row", justifyContent: "space-between", alignItems: "center", gap: spacing.sm },
  repoLabel: { flex: 1, color: colors.text, fontSize: 16, fontWeight: "800" },
  harness: { color: colors.accent, fontSize: 11, fontWeight: "800" },
  title: { color: colors.text, fontSize: 14, fontWeight: "600" },
  meta: { flex: 1, color: colors.textDim, fontFamily: "Courier", fontSize: 11 },
  dirtyMeta: { color: colors.warning, fontSize: 11, fontWeight: "700" },
  badgesWrap: { flexDirection: "row", flexWrap: "wrap", gap: spacing.xs, marginTop: spacing.sm },
  ptyBtn: {
    marginTop: spacing.md,
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    paddingVertical: spacing.sm + 2,
    alignItems: "center",
  },
  ptyBtnText: { color: colors.accent, fontSize: 13, fontWeight: "700" },
  section: { marginBottom: spacing.md },
  sectionTitle: {
    fontSize: 12,
    fontWeight: "800",
    color: colors.textMuted,
    textTransform: "uppercase",
    marginBottom: spacing.sm,
  },
  approvalPill: {
    backgroundColor: colors.warningBg,
    borderWidth: 1,
    borderColor: colors.warning,
    borderRadius: radii.md,
    padding: spacing.md,
    marginBottom: spacing.sm,
  },
  approvalTitle: { color: colors.warning, fontWeight: "800", fontSize: 14 },
  approvalSub: { color: colors.text, fontSize: 12, marginTop: 2 },
});
