import { Pressable, StyleSheet, Text, View } from "react-native";
import { useLocalSearchParams, useRouter } from "expo-router";
import { AgentLifecycleBar } from "@/components/AgentLifecycleBar";
import { BlastRadiusCard } from "@/components/BlastRadiusCard";
import { CapabilityBadge } from "@/components/CapabilityBadge";
import { DiffSummaryCard } from "@/components/DiffSummaryCard";
import {
  FreshnessBanner,
  RelativeUpdateStamp,
  TicketExpiryBadge,
} from "@/components/FreshnessBanner";
import { HostActionsPanel } from "@/components/HostActionsPanel";
import { SessionSpendAndStopCard } from "@/components/SessionSpendAndStopCard";
import { SteeringBar } from "@/components/SteeringBar";
import { SubagentTree } from "@/components/SubagentTree";
import { formatDirtyFilesBadge } from "@/inbox/filterSessions";
import { deriveCapabilityBadges, getSessionDirtyFileCount } from "@/protocol/types";
import { useControlPlane } from "@/state/ControlPlaneContext";
import { colors, radii, spacing } from "@/theme/tokens";
import { Button, MONO_FONT_FAMILY, MonoText, ScreenLayout } from "@/ui";

export default function SessionDetailScreen() {
  const { key } = useLocalSearchParams<{ key: string }>();
  const router = useRouter();
  const { state, requestWorkspaceInspection } = useControlPlane();

  const decodedKey = key ? decodeURIComponent(key) : "";
  const session = state.sessions.find((s) => s.session_key === decodedKey);
  const isReadOnly = state.connectionState !== "connected";

  if (!session) {
    return (
      <ScreenLayout scroll={false} keyboardAvoiding={false}>
        <FreshnessBanner padded />
        <View style={styles.emptyWrap}>
          <Text style={styles.emptyTitle}>Session Not Found</Text>
          <Text style={styles.emptyBody}>Session `{decodedKey}` is no longer active.</Text>
          <Button
            variant="secondary"
            fullWidth
            label="Return to Inbox"
            onPress={() => router.back()}
            style={styles.backBtn}
          />
        </View>
      </ScreenLayout>
    );
  }

  const badges = deriveCapabilityBadges(session);
  const sessionTickets = state.openTickets.filter((t) =>
    session.pending_approval_ids.includes(t.ticket_id),
  );
  const workspaceSummary = session.workspace_summary;
  const dirtyCount = getSessionDirtyFileCount(session);
  const dirtyBadge = formatDirtyFilesBadge(dirtyCount);
  const branchLabel = session.branch ?? "detached";
  const blastRadius = workspaceSummary?.blast_radius ?? session.blast_radius;
  const streamProgress = state.workspaceStreams[session.session_key];

  const handleRefreshWorkspaceDiff = () => {
    requestWorkspaceInspection({
      request_id: `ws-inspect-${Date.now()}`,
      session_key: session.session_key,
      kind: "workspace_bundle",
    });
  };

  const openDiffViewer = (filePath?: string) => {
    router.push({
      pathname: "/diff/[sessionKey]",
      params: filePath
        ? {
            sessionKey: encodeURIComponent(session.session_key),
            filePath: encodeURIComponent(filePath),
          }
        : {
            sessionKey: encodeURIComponent(session.session_key),
          },
    });
  };

  return (
    <ScreenLayout>
      <FreshnessBanner />

      <View style={[styles.headerCard, isReadOnly && styles.cachedCard]}>
        <View style={styles.rowBetween}>
          <Text style={styles.repoLabel} numberOfLines={1}>
            {session.repo_label}
          </Text>
          <View style={styles.harnessPill}>
            <MonoText style={styles.harness}>
              {session.harness.toUpperCase()} • {session.presence}
            </MonoText>
          </View>
        </View>
        <Text style={styles.title}>{session.title}</Text>
        <View style={[styles.metaBox, styles.rowBetween]}>
          <MonoText style={[styles.meta, styles.metaFlex]} numberOfLines={1}>
            {branchLabel} • {session.worktree_path}
          </MonoText>
          <Text style={styles.dirtyMeta}>{dirtyBadge.label}</Text>
        </View>

        <View style={styles.badgesWrap}>
          {badges.map((b) => (
            <CapabilityBadge key={b.label} badge={b} />
          ))}
        </View>

        <SubagentTree subagents={session.active_subagents} />

        <RelativeUpdateStamp timestampMs={session.updated_at_ms} cached={isReadOnly} />

        <AgentLifecycleBar session={session} />

        <Button
          variant="secondary"
          fullWidth
          style={styles.ptyBtn}
          label="Open Opt-In PTY Drawer (Read-Only Default)"
          onPress={() =>
            router.push({
              pathname: "/pty/[sessionKey]",
              params: { sessionKey: encodeURIComponent(session.session_key) },
            })
          }
        />
      </View>

      <SessionSpendAndStopCard
        session={session}
        lastStopAck={state.lastStopAcks[session.session_key]}
      />

      {sessionTickets.length > 0 && (
        <View style={styles.section}>
          <Text style={styles.sectionTitle}>Pending Approvals</Text>
          {sessionTickets.map((ticket) => (
            <View
              key={ticket.ticket_id}
              style={[styles.approvalPill, isReadOnly && styles.cachedCard]}
            >
              <View style={styles.rowBetween}>
                <Text style={styles.approvalTitle} numberOfLines={1}>
                  {ticket.tool_name} • {ticket.input_sha256.slice(0, 12)}…
                </Text>
                <TicketExpiryBadge expiresAtSec={ticket.expires_at} />
              </View>
              <Text style={styles.approvalSub}>
                {isReadOnly
                  ? state.connectionState === "revoked"
                    ? "Revoked · Signing disabled"
                    : "Offline · Signing disabled"
                  : "Hardware-signed confirmation required on native sheet"}
              </Text>
              <Button
                size="sm"
                variant="warning"
                fullWidth
                style={styles.approvalAction}
                label="Open Native Approval Sheet"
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

      {/* Read-only Git Status Summary Card */}
      <View style={[styles.gitCard, isReadOnly && styles.cachedCard]}>
        <View style={styles.rowBetween}>
          <Text style={styles.gitCardTitle}>Git Status (Read-Only)</Text>
          <Text style={styles.gitBranch}>{branchLabel}</Text>
        </View>

        <View style={styles.gitStatsRow}>
          <Text style={styles.gitStat}>
            Dirty:{" "}
            <Text style={styles.gitStatVal}>
              {dirtyCount !== undefined ? dirtyCount : "—"}
            </Text>
          </Text>
          {workspaceSummary && (
            <>
              <Text style={styles.gitStat}>
                Staged: <Text style={styles.gitStatVal}>{workspaceSummary.staged_files}</Text>
              </Text>
              <Text style={styles.gitStat}>
                Unstaged: <Text style={styles.gitStatVal}>{workspaceSummary.unstaged_files}</Text>
              </Text>
              <Text style={styles.gitStat}>
                Untracked: <Text style={styles.gitStatVal}>{workspaceSummary.untracked_files}</Text>
              </Text>
            </>
          )}
        </View>

        {workspaceSummary && workspaceSummary.top_files.length > 0 && (
          <View style={styles.topFilesList}>
            {workspaceSummary.top_files.map((file) => (
              <Pressable
                key={file.path}
                style={styles.topFileRow}
                onPress={() => openDiffViewer(file.path)}
              >
                <Text style={styles.topFileStatus}>{file.status_code}</Text>
                <Text style={styles.topFilePath} numberOfLines={1}>
                  {file.path}
                </Text>
              </Pressable>
            ))}
            {workspaceSummary.truncated && (
              <Text style={styles.truncatedNote}>
                Showing top {workspaceSummary.top_files.length} modified files (bounded snapshot)
              </Text>
            )}
          </View>
        )}

        <Pressable style={styles.diffBtn} onPress={() => openDiffViewer()}>
          <Text style={styles.diffBtnText}>Inspect Diff Hunks (Full-Screen)</Text>
        </Pressable>
      </View>

      {/* Workspace diff stream over FrameClass::Workspace */}
      <View style={[styles.streamBar, isReadOnly && styles.cachedCard]}>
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

      <View style={isReadOnly ? styles.cachedCard : undefined}>
        <DiffSummaryCard
          files={session.diff_files ?? []}
          onOpenFullScreen={() =>
            router.push({
              pathname: "/sessions/[key]/diff",
              params: { key: encodeURIComponent(session.session_key) },
            })
          }
        />
      </View>

      {blastRadius && (
        <View style={isReadOnly ? styles.cachedCard : undefined}>
          <BlastRadiusCard summary={blastRadius} />
        </View>
      )}

      <View style={styles.section}>
        <Text style={styles.sectionTitle}>Host Actions</Text>
        <HostActionsPanel session={session} />
      </View>

      <SteeringBar session={session} />
    </ScreenLayout>
  );
}

const styles = StyleSheet.create({
  cachedCard: { opacity: 0.72 },
  emptyWrap: { flex: 1, justifyContent: "center", padding: spacing.xl },
  emptyTitle: { color: colors.text, fontSize: 18, fontWeight: "800" },
  emptyBody: { color: colors.textMuted, fontSize: 13, marginTop: 6 },
  backBtn: { marginTop: spacing.lg },
  headerCard: {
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
  repoLabel: { color: colors.text, fontSize: 18, fontWeight: "800", flexShrink: 1 },
  harnessPill: {
    backgroundColor: colors.infoBg,
    borderWidth: 1,
    borderColor: colors.accent,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.sm,
    paddingVertical: 3,
    flexShrink: 0,
  },
  harness: { color: colors.accent, fontSize: 11, fontWeight: "800" },
  title: { color: colors.textMuted, fontSize: 14, marginTop: spacing.xs },
  metaBox: {
    marginTop: spacing.sm,
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm,
  },
  meta: { color: colors.textMuted, fontSize: 12 },
  metaFlex: { flex: 1 },
  dirtyMeta: { color: colors.warning, fontSize: 11, fontWeight: "700" },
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
    marginBottom: spacing.md,
  },
  streamMetaWrap: { flex: 1 },
  streamTitle: { color: colors.text, fontSize: 13, fontWeight: "800" },
  streamSub: { color: colors.textMuted, fontFamily: MONO_FONT_FAMILY, fontSize: 11, marginTop: 2 },
  streamBtn: {
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.accent,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.xs + 2,
  },
  streamBtnText: { color: colors.accent, fontSize: 12, fontWeight: "700" },
  badgesWrap: { flexDirection: "row", flexWrap: "wrap", gap: spacing.xs, marginTop: spacing.sm },
  ptyBtn: { marginTop: spacing.md },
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
  approvalTitle: { color: colors.warning, fontWeight: "800", fontSize: 14, flexShrink: 1 },
  approvalSub: { color: colors.text, fontSize: 12, marginTop: 2 },
  approvalAction: { marginTop: spacing.sm },
  gitCard: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.md,
    marginBottom: spacing.md,
  },
  gitCardTitle: {
    fontSize: 12,
    fontWeight: "800",
    color: colors.textMuted,
    textTransform: "uppercase",
    letterSpacing: 0.4,
  },
  gitBranch: {
    fontFamily: MONO_FONT_FAMILY,
    fontSize: 12,
    fontWeight: "700",
    color: colors.accent,
  },
  gitStatsRow: {
    flexDirection: "row",
    flexWrap: "wrap",
    gap: spacing.md,
    marginTop: spacing.sm,
  },
  gitStat: {
    fontSize: 12,
    color: colors.textMuted,
  },
  gitStatVal: {
    color: colors.text,
    fontWeight: "700",
  },
  topFilesList: {
    marginTop: spacing.sm,
    borderTopWidth: 1,
    borderTopColor: colors.border,
    paddingTop: spacing.xs,
    gap: 4,
  },
  topFileRow: {
    flexDirection: "row",
    alignItems: "center",
    gap: spacing.xs,
    paddingVertical: 3,
  },
  topFileStatus: {
    fontFamily: MONO_FONT_FAMILY,
    fontSize: 11,
    fontWeight: "800",
    color: colors.warning,
    width: 18,
  },
  topFilePath: {
    flex: 1,
    fontFamily: MONO_FONT_FAMILY,
    fontSize: 12,
    color: colors.text,
  },
  truncatedNote: {
    marginTop: 4,
    fontSize: 11,
    color: colors.textDim,
  },
  diffBtn: {
    marginTop: spacing.md,
    backgroundColor: colors.infoBg,
    borderWidth: 1,
    borderColor: colors.accent,
    borderRadius: radii.sm,
    paddingVertical: spacing.sm + 2,
    alignItems: "center",
  },
  diffBtnText: {
    color: colors.accent,
    fontSize: 13,
    fontWeight: "700",
  },
});
