import { useCallback, useEffect, useState } from "react";
import { Pressable, StyleSheet, Text, View } from "react-native";
import { useLocalSearchParams, useRouter } from "expo-router";
import { AgentLifecycleControls } from "@/components/AgentLifecycleControls";
import { BlastRadiusCard } from "@/components/BlastRadiusCard";
import { CapabilityBadge } from "@/components/CapabilityBadge";
import { DiffHunkList } from "@/components/DiffHunkList";
import { HostGitActionsPanel } from "@/components/HostGitActionsPanel";
import { SteeringBar } from "@/components/SteeringBar";
import { SubagentTree } from "@/components/SubagentTree";
import {
  deriveCapabilityBadges,
  type BlastRadiusSummary,
  type DiffHunkFile,
  type SubagentSummary,
} from "@/protocol/types";
import { useControlPlane } from "@/state/ControlPlaneContext";
import { formatDirtyFilesLabel } from "@/state/inboxFilters";
import { colors, radii, spacing } from "@/theme/tokens";

export default function SessionDetailScreen() {
  const { key } = useLocalSearchParams<{ key: string }>();
  const router = useRouter();
  const {
    state,
    requestWorkspaceDiff,
    requestBlastRadius,
    launchNativeLifecycleConfirmSheet,
  } = useControlPlane();

  const decodedKey = key ? decodeURIComponent(key) : "";
  const session = state.sessions.find((s) => s.session_key === decodedKey);

  const [diffFiles, setDiffFiles] = useState<readonly DiffHunkFile[]>([]);
  const [totalDiffFiles, setTotalDiffFiles] = useState(0);
  const [nextCursor, setNextCursor] = useState<string | undefined>(undefined);
  const [diffTruncated, setDiffTruncated] = useState(false);
  const [diffTruncationReason, setDiffTruncationReason] = useState<string | undefined>(
    undefined,
  );
  const [diffLoading, setDiffLoading] = useState(false);

  const [blastSummary, setBlastSummary] = useState<BlastRadiusSummary | undefined>(undefined);
  const [blastReason, setBlastReason] = useState<string | undefined>(undefined);
  const [blastLoading, setBlastLoading] = useState(false);

  const [busySubagentId, setBusySubagentId] = useState<string | null>(null);
  const [subagentStatus, setSubagentStatus] = useState<string | null>(null);

  const loadDiffPage = useCallback(
    async (cursor?: string) => {
      if (!decodedKey) return;
      setDiffLoading(true);
      try {
        const resp = await requestWorkspaceDiff({
          request_id: `diff-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
          session_key: decodedKey,
          cursor,
          max_files: 12,
          max_bytes: 32_768,
        });
        setDiffFiles((prev) => (cursor ? [...prev, ...resp.files] : resp.files));
        setTotalDiffFiles(resp.total_files);
        setNextCursor(resp.next_cursor);
        setDiffTruncated(resp.truncated);
        setDiffTruncationReason(resp.truncation_reason);
      } catch (err) {
        setDiffTruncationReason(
          err instanceof Error ? err.message : "Failed to load diff from host.",
        );
      } finally {
        setDiffLoading(false);
      }
    },
    [decodedKey, requestWorkspaceDiff],
  );

  const loadBlastRadius = useCallback(async () => {
    if (!decodedKey) return;
    setBlastLoading(true);
    try {
      const resp = await requestBlastRadius({
        request_id: `br-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
        session_key: decodedKey,
      });
      if (resp.available && resp.summary) {
        setBlastSummary(resp.summary);
        setBlastReason(undefined);
      } else {
        setBlastSummary(undefined);
        setBlastReason(resp.reason ?? "DevMap blast-radius unavailable.");
      }
    } catch (err) {
      setBlastReason(
        err instanceof Error ? err.message : "Failed to compute blast radius on host.",
      );
    } finally {
      setBlastLoading(false);
    }
  }, [decodedKey, requestBlastRadius]);

  useEffect(() => {
    if (!session || state.connectionState !== "connected") return;
    void loadDiffPage(undefined);
    void loadBlastRadius();
  }, [session?.session_key, state.connectionState, loadDiffPage, loadBlastRadius]);

  if (!session) {
    return (
      <View style={styles.emptyWrap}>
        <Text style={styles.emptyTitle}>Session Not Found</Text>
        <Text style={styles.emptyBody}>Session `{decodedKey}` is no longer active.</Text>
      </View>
    );
  }

  const badges = deriveCapabilityBadges(session);
  const dirtyLabel = formatDirtyFilesLabel(session.dirty_files);
  const sessionTickets = state.openTickets.filter((t) =>
    session.pending_approval_ids.includes(t.ticket_id),
  );
  const canStopSubagents = session.capabilities.supports_stop === true;

  const handleStopSubagent = async (sub: SubagentSummary) => {
    setBusySubagentId(sub.agent_id);
    setSubagentStatus(null);
    try {
      const { sheet, receipt } = await launchNativeLifecycleConfirmSheet(session, "stop", {
        subagent_id: sub.agent_id,
        target_label: sub.label ?? sub.agent_id,
      });
      if (sheet.status === "signed" && receipt) {
        setSubagentStatus(
          `Sub-agent ${sub.label ?? sub.agent_id}: ${receipt.status}${receipt.reason ? ` — ${receipt.reason}` : ""}`,
        );
      } else if (sheet.status === "cancelled") {
        setSubagentStatus("Sub-agent stop cancelled before biometric signing.");
      } else {
        setSubagentStatus(sheet.error_message ?? `Sub-agent stop failed (${sheet.status}).`);
      }
    } catch (err) {
      setSubagentStatus(err instanceof Error ? err.message : String(err));
    } finally {
      setBusySubagentId(null);
    }
  };

  const listHeader = (
    <View>
      <View style={styles.headerCard}>
        <View style={styles.rowBetween}>
          <Text style={styles.repoLabel}>{session.repo_label}</Text>
          <Text style={styles.harness}>
            {session.harness.toUpperCase()} • {session.presence}
          </Text>
        </View>
        <Text style={styles.title}>{session.title}</Text>
        <Text style={styles.meta}>
          {session.branch ?? "detached"}
          {dirtyLabel ? ` • ${dirtyLabel}` : ""} • {session.worktree_path}
        </Text>

        <View style={styles.badgesWrap}>
          {badges.map((b) => (
            <CapabilityBadge key={b.label} badge={b} />
          ))}
        </View>

        <SubagentTree
          subagents={session.active_subagents}
          canStop={canStopSubagents}
          stopDisabledReason={
            canStopSubagents
              ? undefined
              : "Remote stop is unavailable for this session harness."
          }
          busySubagentId={busySubagentId}
          onStopSubagent={(sub) => void handleStopSubagent(sub)}
        />
        {subagentStatus && <Text style={styles.subagentStatus}>{subagentStatus}</Text>}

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

      <AgentLifecycleControls session={session} />

      <HostGitActionsPanel
        session={session}
        onGitActionApplied={() => {
          void loadDiffPage(undefined);
          void loadBlastRadius();
        }}
      />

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

      <BlastRadiusCard
        summary={blastSummary}
        loading={blastLoading}
        unavailableReason={blastReason}
        onRefresh={() => void loadBlastRadius()}
      />

      <View style={styles.diffHeaderRow}>
        <Text style={styles.sectionTitle}>
          Uncommitted Diff Hunks ({diffFiles.length}/{totalDiffFiles})
        </Text>
        <Pressable
          style={styles.refreshBtn}
          onPress={() => void loadDiffPage(undefined)}
          disabled={diffLoading}
        >
          <Text style={styles.refreshBtnText}>{diffLoading ? "Loading…" : "Refresh"}</Text>
        </Pressable>
      </View>
    </View>
  );

  const listFooter = (
    <View style={styles.footerWrap}>
      <SteeringBar session={session} />
    </View>
  );

  return (
    <View style={styles.screen}>
      <DiffHunkList
        files={diffFiles}
        totalFiles={totalDiffFiles}
        loading={diffLoading}
        truncated={diffTruncated}
        truncationReason={diffTruncationReason}
        hasMore={Boolean(nextCursor)}
        onLoadMore={() => {
          if (nextCursor) {
            void loadDiffPage(nextCursor);
          }
        }}
        ListHeaderComponent={listHeader}
        ListFooterComponent={listFooter}
        contentContainerStyle={styles.content}
      />
    </View>
  );
}

const styles = StyleSheet.create({
  screen: { flex: 1, backgroundColor: colors.bg },
  content: { padding: spacing.lg, paddingBottom: 48 },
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
  rowBetween: { flexDirection: "row", justifyContent: "space-between", alignItems: "center" },
  repoLabel: { color: colors.text, fontSize: 17, fontWeight: "800" },
  harness: { color: colors.accent, fontSize: 12, fontWeight: "800" },
  title: { color: colors.text, fontSize: 14, marginTop: 4 },
  meta: { color: colors.textDim, fontFamily: "Courier", fontSize: 11, marginTop: 2 },
  badgesWrap: { flexDirection: "row", flexWrap: "wrap", gap: spacing.xs, marginTop: spacing.sm },
  subagentStatus: {
    marginTop: spacing.xs,
    fontSize: 12,
    color: colors.info,
    fontWeight: "600",
  },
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
  diffHeaderRow: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    marginBottom: spacing.xs,
  },
  refreshBtn: {
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.sm,
    paddingVertical: 3,
    marginBottom: spacing.sm,
  },
  refreshBtnText: { color: colors.text, fontSize: 11, fontWeight: "700" },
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
  footerWrap: { marginTop: spacing.md },
});
