import { useEffect, useMemo, useRef, useState } from "react";
import { ActivityIndicator, StyleSheet, Text, View } from "react-native";
import { useLocalSearchParams, useRouter } from "expo-router";
import type { NativeApprovalSheetOutcome } from "@waylode/crypto";
import { DiffHunkList } from "@/components/DiffHunkList";
import { FreshnessBanner } from "@/components/FreshnessBanner";
import { extractApprovalDiffFiles } from "@/diff/mobileDiff";
import {
  describeApprovalResolution,
  type ApprovalResolutionCopy,
  type ApprovalTicket,
} from "@/protocol/types";
import {
  deriveWorktreeLabel,
  executeNativeApprovalSheet,
  resolveTicketSession,
} from "@/state/approvalSheetHelpers";
import { useControlPlane } from "@/state/ControlPlaneContext";
import { getApprovalActionGate, getTicketExpiryState } from "@/state/freshness";
import { useNowTick } from "@/state/useNowTick";
import { colors, radii, spacing } from "@/theme/tokens";
import { Button, MONO_FONT_FAMILY, MonoText, ScreenLayout } from "@/ui";

export { executeNativeApprovalSheet };

export { describeApprovalResolution, type ApprovalResolutionCopy };

/**
 * Approval Queue Detail & Native Hardware-Signed Sheet Trigger (Opus M1, M2, M3, P0-4).
 *
 * Security invariants:
 * - Displays tool summary, repo/worktree context, inline diff preview, and `input_sha256` prefix.
 * - Launches the native/Rust `WaylodeApprovalSheet` which renders the FULL canonical bytes
 *   directly in native UIKit/Android View, recomputes `input_sha256` in Rust, prompts biometrics,
 *   and signs strictly `allow_once | deny | deny_and_interrupt` with Secure Enclave / StrongBox P-256.
 * - NEVER claims dispatch succeeded without authoritative `approval_resolved` from the host.
 * - NEVER allows `updatedInput` or `updatedPermissions`.
 */
export default function ApprovalTicketScreen() {
  const { ticketId } = useLocalSearchParams<{ ticketId: string }>();
  const router = useRouter();
  const { state, deviceKeys, client, launchNativeApprovalSheet } = useControlPlane();
  const [outcome, setOutcome] = useState<NativeApprovalSheetOutcome | null>(null);
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    setOutcome(null);
    setSubmitError(null);
  }, [ticketId]);

  const openTicket = state.openTickets.find((t) => t.ticket_id === ticketId);
  const lastTicketRef = useRef<ApprovalTicket | undefined>(openTicket);
  useEffect(() => {
    if (openTicket) {
      lastTicketRef.current = openTicket;
    }
  }, [openTicket]);

  const displayTicket = openTicket ?? lastTicketRef.current;
  const matchingSession = useMemo(
    () => (displayTicket ? resolveTicketSession(state.sessions, displayTicket) : undefined),
    [state.sessions, displayTicket],
  );
  const worktreeLabel = deriveWorktreeLabel(matchingSession);
  const diffFiles = useMemo(
    () => (displayTicket ? extractApprovalDiffFiles(displayTicket, matchingSession) : []),
    [displayTicket, matchingSession],
  );
  const nowMs = useNowTick(Boolean(openTicket), 1000);

  const resolved = ticketId ? state.resolvedTickets[ticketId] : undefined;
  const pendingMutation = ticketId ? state.pendingMutations[`approval:${ticketId}`] : undefined;
  const deviceId = deviceKeys?.device_id ?? client.getDeviceId();
  const isConnected = state.connectionState === "connected";

  if (!openTicket && !resolved) {
    return (
      <ScreenLayout scroll={false} keyboardAvoiding={false}>
        <FreshnessBanner padded />
        <View style={styles.emptyWrap}>
          <Text style={styles.emptyTitle}>Ticket No Longer Pending</Text>
          <Text style={styles.emptyBody}>
            This approval request is no longer in the active host queue. It may have been resolved
            on desktop, cancelled, or expired before this device synced.
          </Text>
          <Button
            variant="secondary"
            fullWidth
            label="Return to Inbox"
            onPress={() => router.back()}
          />
        </View>
      </ScreenLayout>
    );
  }

  const expiry = displayTicket ? getTicketExpiryState(displayTicket.expires_at, nowMs) : null;
  const gate = openTicket
    ? getApprovalActionGate({
        connectionState: state.connectionState,
        resyncing: state.resyncing,
        expiresAtSec: openTicket.expires_at,
        nowMs,
        busy,
      })
    : { allowed: false, reason: null };

  const handleOpenNativeSheet = async () => {
    if (!openTicket) return;
    const liveGate = getApprovalActionGate({
      connectionState: state.connectionState,
      resyncing: state.resyncing,
      expiresAtSec: openTicket.expires_at,
      nowMs: Date.now(),
      busy,
    });
    if (!liveGate.allowed) {
      return;
    }
    setBusy(true);
    setSubmitError(null);
    try {
      const result = await launchNativeApprovalSheet(openTicket);
      setOutcome(result);
    } catch (err) {
      setSubmitError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const awaitingHost = !resolved && pendingMutation?.status === "pending_host";
  const failedMutation =
    !resolved &&
    (pendingMutation?.status === "failed_disconnected" ||
      pendingMutation?.status === "failed_timeout" ||
      pendingMutation?.status === "rejected");
  const resolutionCopy = resolved ? describeApprovalResolution(resolved, deviceId) : null;

  return (
    <ScreenLayout keyboardAvoiding={false} contentContainerStyle={styles.content}>
      <FreshnessBanner />

      {/* Main Request Card */}
      {displayTicket && (
        <View style={[styles.card, !isConnected && styles.cachedCard]}>
          <Text style={styles.kicker}>
            {displayTicket.harness.toUpperCase()} • {displayTicket.channel.toUpperCase()}
          </Text>
          <Text style={styles.toolName}>{displayTicket.tool_name}</Text>

          {displayTicket.summary && <Text style={styles.summary}>{displayTicket.summary}</Text>}

          {/* Inset Monospace Metadata Block */}
          <View style={styles.metaBlock}>
            <View style={styles.metaLine}>
              <MonoText style={styles.metaKey}>Repo:</MonoText>
              <MonoText style={styles.metaVal} numberOfLines={1}>
                {displayTicket.repo_label ?? displayTicket.cwd}
              </MonoText>
            </View>
            {worktreeLabel && (
              <View style={styles.metaLine}>
                <MonoText style={styles.metaKey}>Worktree:</MonoText>
                <MonoText style={styles.metaVal} numberOfLines={1}>
                  {worktreeLabel}
                </MonoText>
              </View>
            )}
            <View style={styles.metaLine}>
              <MonoText style={styles.metaKey}>CWD:</MonoText>
              <MonoText style={styles.metaVal} numberOfLines={1}>
                {displayTicket.cwd}
              </MonoText>
            </View>
            <View style={styles.metaLine}>
              <MonoText style={styles.metaKey}>Dedup Key:</MonoText>
              <MonoText style={styles.metaVal} numberOfLines={1}>
                {displayTicket.dedup_key}
              </MonoText>
            </View>
            <View style={styles.metaLine}>
              <MonoText style={styles.metaKey}>input_sha256:</MonoText>
              <MonoText style={styles.metaVal} numberOfLines={1}>
                {displayTicket.input_sha256.slice(0, 20)}…
              </MonoText>
            </View>
            {expiry && (
              <View style={styles.metaLine}>
                <MonoText style={styles.metaKey}>
                  {expiry.expired ? "Status:" : "Expires in:"}
                </MonoText>
                <MonoText style={[styles.metaAccent, expiry.expired && styles.expiredRow]}>
                  {expiry.expired ? "Expired (0s)" : `${expiry.remainingSec}s`}
                </MonoText>
              </View>
            )}
          </View>

          {diffFiles.length > 0 && (
            <View style={styles.diffSection}>
              <Text style={styles.sectionHeading}>Proposed File Changes</Text>
              <DiffHunkList files={diffFiles} />
            </View>
          )}
        </View>
      )}

      {/* Awaiting Host Confirmation Card (Approved Stitch Mockup) */}
      {awaitingHost && (
        <>
          <View style={[styles.statusCard, styles.statusCardAmber]}>
            <View style={styles.statusHeader}>
              <ActivityIndicator size="small" color={colors.warning} />
              <Text style={styles.statusTitle}>Awaiting Host Confirmation</Text>
            </View>
            <Text style={styles.statusBody}>
              Signed {pendingMutation?.decision ?? "decision"} with Secure Enclave P-256. Waiting
              for desktop host {pendingMutation?.hostId ?? displayTicket?.host_id ?? "host"} to
              apply and confirm.
            </Text>

            {/* Horizontal 3-Step Progression */}
            <View style={styles.stepRow}>
              <Text style={styles.stepDone} numberOfLines={1}>
                ✓ 1. Signed
              </Text>
              <View style={styles.stepLine} />
              <Text style={styles.stepActive} numberOfLines={1}>
                ● 2. Sent to Host
              </Text>
              <View style={styles.stepLine} />
              <Text style={styles.stepMuted} numberOfLines={1}>
                ● 3. Confirmed
              </Text>
            </View>
          </View>

          {/* Secondary Notice Card */}
          <View style={styles.noticeCard}>
            <Text style={styles.noticeText}>
              If approved or cancelled at your desktop first, this screen will update to show
              Desktop Resolved.
            </Text>
          </View>
        </>
      )}

      {/* Authoritative Host Resolution Card */}
      {resolutionCopy && (
        <View
          style={[
            styles.statusCard,
            resolutionCopy.tone === "success"
              ? styles.statusCardSuccess
              : resolutionCopy.tone === "info"
                ? styles.statusCardInfo
                : resolutionCopy.tone === "danger"
                  ? styles.statusCardDanger
                  : styles.statusCardAmber,
          ]}
        >
          <Text style={styles.statusTitle}>{resolutionCopy.title}</Text>
          <Text style={styles.statusBody}>{resolutionCopy.body}</Text>
          {resolutionCopy.mobileConfirmed && (
            <View style={styles.stepRow}>
              <Text style={styles.stepDone} numberOfLines={1}>
                ✓ 1. Signed
              </Text>
              <View style={styles.stepLine} />
              <Text style={styles.stepDone} numberOfLines={1}>
                ✓ 2. Sent to Host
              </Text>
              <View style={styles.stepLine} />
              <Text style={styles.stepDone} numberOfLines={1}>
                ✓ 3. Confirmed
              </Text>
            </View>
          )}
        </View>
      )}

      {/* Mutation Failure / Disconnect / Timeout Card */}
      {failedMutation && pendingMutation && (
        <View style={[styles.statusCard, styles.statusCardDanger]}>
          <Text style={styles.statusTitle}>
            {pendingMutation.status === "failed_timeout"
              ? "Host Confirmation Timed Out"
              : pendingMutation.status === "failed_disconnected"
                ? "Tunnel Disconnected Before Confirmation"
                : "Decision Not Confirmed"}
          </Text>
          <Text style={styles.statusBody}>
            {pendingMutation.reason ??
              "The host has not confirmed this decision. Reconnect or resync before retrying."}
          </Text>
        </View>
      )}

      {/* Pre-Signing Action Area */}
      {openTicket && !awaitingHost && !resolved && (
        <View style={styles.actionSection}>
          {!isConnected && (
            <View style={styles.offlineNotice}>
              <Text style={styles.offlineText}>
                Tunnel is {state.connectionState.toUpperCase()}. Approval decisions fail closed
                while disconnected.
              </Text>
            </View>
          )}

          <View style={styles.securityNotice}>
            <Text style={styles.securityTitle}>Hardware-Signed Full-Bytes Verification</Text>
            <Text style={styles.securityText}>
              Tapping below opens the native OS confirmation sheet. Rust recomputes{" "}
              `input_sha256` from the exact canonical bytes rendered on screen before your Secure
              Enclave / StrongBox P-256 key signs `allow_once`, `deny`, or `deny_and_interrupt`.
              Parameter overrides (`updatedInput` / `updatedPermissions`) are disabled by protocol.
            </Text>
          </View>

          <Button
            variant="success"
            fullWidth
            disabled={!gate.allowed}
            loading={busy}
            label={gate.reason ?? "Inspect Full Payload & Decide (Native Sheet)"}
            onPress={handleOpenNativeSheet}
          />
        </View>
      )}

      {outcome && (outcome.status !== "signed" || outcome.key_regenerated) && (
        <View style={styles.outcomeBox}>
          <Text style={styles.outcomeTitle}>Signing Outcome: {outcome.status.toUpperCase()}</Text>
          {outcome.key_regenerated && (
            <Text style={styles.warningText}>
              Hardware approval key was regenerated after a biometric enrollment change.
              Re-pair or rotate this device&apos;s certificate on Desktop so future signatures
              are accepted.
            </Text>
          )}
          {outcome.status === "hash_mismatch" && (
            <Text style={styles.errorText}>
              Canonical payload verification failed (hash mismatch or non-canonical numeric
              value). Signing refused — approve at desktop only.
            </Text>
          )}
          {outcome.error_message && <Text style={styles.errorText}>{outcome.error_message}</Text>}
        </View>
      )}

      {submitError && (
        <View style={[styles.statusCard, styles.statusCardDanger]}>
          <Text style={styles.statusTitle}>Could Not Send Decision</Text>
          <Text style={styles.errorText}>{submitError}</Text>
        </View>
      )}

      {/* Bottom Action */}
      <Button
        variant="secondary"
        fullWidth
        style={styles.returnBtn}
        label="Return to Inbox"
        onPress={() => router.back()}
      />
    </ScreenLayout>
  );
}

const styles = StyleSheet.create({
  content: { gap: spacing.md },
  cachedCard: { opacity: 0.78 },
  emptyWrap: {
    flex: 1,
    justifyContent: "center",
    padding: spacing.xl,
  },
  emptyTitle: { color: colors.text, fontSize: 18, fontWeight: "800", marginBottom: spacing.sm },
  emptyBody: { color: colors.textMuted, fontSize: 14, lineHeight: 20, marginBottom: spacing.lg },
  card: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.lg,
    padding: spacing.lg,
  },
  kicker: { color: colors.accent, fontSize: 11, fontWeight: "800", letterSpacing: 0.4 },
  toolName: { color: colors.text, fontSize: 22, fontWeight: "800", marginTop: 4 },
  summary: { color: colors.textMuted, fontSize: 14, marginTop: spacing.sm, lineHeight: 20 },
  metaBlock: {
    marginTop: spacing.md,
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    padding: spacing.md,
    gap: 6,
  },
  metaLine: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    gap: spacing.sm,
  },
  metaKey: { color: colors.textDim, fontSize: 12 },
  metaVal: {
    flex: 1,
    textAlign: "right",
    color: colors.text,
    fontSize: 12,
  },
  metaAccent: {
    color: colors.accent,
    fontSize: 12,
    fontWeight: "700",
  },
  diffSection: {
    marginTop: spacing.md,
    gap: spacing.sm,
  },
  sectionHeading: {
    color: colors.text,
    fontSize: 15,
    fontWeight: "700",
  },
  expiredRow: { color: colors.danger, fontWeight: "700" },
  statusCard: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderLeftWidth: 4,
    borderRadius: radii.lg,
    padding: spacing.lg,
    gap: spacing.sm,
  },
  statusCardAmber: { borderLeftColor: colors.warning },
  statusCardSuccess: { borderLeftColor: colors.success },
  statusCardInfo: { borderLeftColor: colors.info },
  statusCardDanger: { borderLeftColor: colors.danger },
  statusHeader: {
    flexDirection: "row",
    alignItems: "center",
    gap: spacing.sm,
  },
  statusTitle: { color: colors.text, fontSize: 16, fontWeight: "800" },
  statusBody: { color: colors.textMuted, fontSize: 13, lineHeight: 19 },
  stepRow: {
    flexDirection: "row",
    alignItems: "center",
    justifyContent: "space-between",
    gap: spacing.xs,
    paddingTop: spacing.sm,
    borderTopWidth: 1,
    borderTopColor: colors.border,
  },
  stepLine: {
    flex: 1,
    height: 1,
    backgroundColor: colors.border,
  },
  stepDone: {
    color: colors.success,
    fontFamily: MONO_FONT_FAMILY,
    fontSize: 11,
    fontWeight: "700",
  },
  stepActive: {
    color: colors.warning,
    fontFamily: MONO_FONT_FAMILY,
    fontSize: 11,
    fontWeight: "700",
  },
  stepMuted: { color: colors.textDim, fontFamily: MONO_FONT_FAMILY, fontSize: 11 },
  noticeCard: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.lg,
    padding: spacing.md,
  },
  noticeText: { color: colors.textMuted, fontSize: 12, lineHeight: 18 },
  actionSection: { gap: spacing.md },
  offlineNotice: {
    backgroundColor: colors.warningBg,
    borderWidth: 1,
    borderColor: colors.warning,
    borderRadius: radii.md,
    padding: spacing.md,
  },
  offlineText: { color: colors.warning, fontSize: 12, fontWeight: "600" },
  securityNotice: {
    backgroundColor: colors.infoBg,
    borderWidth: 1,
    borderColor: colors.info,
    borderRadius: radii.md,
    padding: spacing.md,
  },
  securityTitle: { color: colors.info, fontWeight: "800", fontSize: 12, marginBottom: 4 },
  securityText: { color: colors.text, fontSize: 12, lineHeight: 18 },
  outcomeBox: {
    backgroundColor: colors.surfaceElevated,
    borderRadius: radii.md,
    padding: spacing.md,
    borderWidth: 1,
    borderColor: colors.border,
  },
  outcomeTitle: { color: colors.text, fontWeight: "800", fontSize: 13 },
  warningText: { color: colors.warning, fontSize: 12, marginTop: 6, lineHeight: 18 },
  errorText: { color: colors.dangerText, fontSize: 12, marginTop: 4 },
  returnBtn: { marginTop: spacing.sm },
});
