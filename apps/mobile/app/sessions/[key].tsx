import { StyleSheet, Text, View } from "react-native";
import { useLocalSearchParams, useRouter } from "expo-router";
import { BlastRadiusCard } from "@/components/BlastRadiusCard";
import { CapabilityBadge } from "@/components/CapabilityBadge";
import { DiffSummaryCard } from "@/components/DiffSummaryCard";
import {
  FreshnessBanner,
  RelativeUpdateStamp,
  TicketExpiryBadge,
} from "@/components/FreshnessBanner";
import { SteeringBar } from "@/components/SteeringBar";
import { SubagentTree } from "@/components/SubagentTree";
import { deriveCapabilityBadges } from "@/protocol/types";
import { useControlPlane } from "@/state/ControlPlaneContext";
import { colors, radii, spacing } from "@/theme/tokens";
import { Button, MonoText, ScreenLayout } from "@/ui";

export default function SessionDetailScreen() {
  const { key } = useLocalSearchParams<{ key: string }>();
  const router = useRouter();
  const { state } = useControlPlane();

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

  return (
    <ScreenLayout>
      <FreshnessBanner />

      <View style={[styles.headerCard, isReadOnly && styles.cachedCard]}>
        <View style={styles.rowBetween}>
          <Text style={styles.repoLabel} numberOfLines={1}>
            {session.repo_label}
          </Text>
          <View style={styles.harnessPill}>
            <MonoText style={styles.harness}>{session.harness.toUpperCase()}</MonoText>
          </View>
        </View>
        <Text style={styles.title}>{session.title}</Text>
        <View style={styles.metaBox}>
          <MonoText style={styles.meta}>
            {session.branch ?? "detached"} • {session.worktree_path}
          </MonoText>
        </View>

        <View style={styles.badgesWrap}>
          {badges.map((b) => (
            <CapabilityBadge key={b.label} badge={b} />
          ))}
        </View>

        <SubagentTree subagents={session.active_subagents} />

        <RelativeUpdateStamp timestampMs={session.updated_at_ms} cached={isReadOnly} />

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

      {session.blast_radius && (
        <View style={isReadOnly ? styles.cachedCard : undefined}>
          <BlastRadiusCard summary={session.blast_radius} />
        </View>
      )}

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
});
