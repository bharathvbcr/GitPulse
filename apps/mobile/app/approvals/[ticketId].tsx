import { useEffect, useState } from "react";
import { Pressable, ScrollView, StyleSheet, Text, View } from "react-native";
import { useLocalSearchParams, useRouter } from "expo-router";
import type { NativeApprovalSheetOutcome } from "@waylode/crypto";
import { describeApprovalResolution } from "@/client/ApprovalResolutionLedger";
import type { ApprovalOutboxItem } from "@/client/MutationOutbox";
import { formatExpiryCountdown } from "@/components/SteeringBar";
import { useControlPlane } from "@/state/ControlPlaneContext";
import { colors, radii, spacing } from "@/theme/tokens";

/**
 * Approval Queue Detail & Native Hardware-Signed Sheet Trigger (Opus M1, M2, M3, P0-4).
 *
 * Security & honesty invariants:
 * - Launches the native/Rust `WaylodeApprovalSheet` which signs strictly
 *   `allow_once | deny | deny_and_interrupt` with Secure Enclave / StrongBox P-256.
 * - NEVER claims host confirmation on local dispatch: displays `awaiting_reconnect` or
 *   `pending_host` from `MutationOutbox` until the host returns `approval_resolved`.
 * - Reads persisted `ApprovalResolutionLedger` when a ticket is closed so the operator sees
 *   whether this device confirmed it or desktop superseded/resolved/cancelled/expired it.
 */
export default function ApprovalTicketScreen() {
  const { ticketId } = useLocalSearchParams<{ ticketId: string }>();
  const router = useRouter();
  const { state, launchNativeApprovalSheet, cancelOutboxItem, retryOutboxItem } =
    useControlPlane();
  const [outcome, setOutcome] = useState<NativeApprovalSheetOutcome | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [retrying, setRetrying] = useState(false);
  const [nowMs, setNowMs] = useState(() => Date.now());

  const ticket = state.openTickets.find((t) => t.ticket_id === ticketId);
  const outboxItem = state.outbox.find(
    (item): item is ApprovalOutboxItem =>
      item.kind === "approval" && item.ticket_id === ticketId,
  );
  const resolution = ticketId ? state.approvalResolutions[ticketId] : undefined;

  useEffect(() => {
    if (!ticket && !outboxItem) return;
    const id = setInterval(() => setNowMs(Date.now()), 1000);
    return () => clearInterval(id);
  }, [ticket, outboxItem]);

  if (!ticket) {
    const presentation = describeApprovalResolution(resolution);
    return (
      <View style={styles.emptyWrap}>
        <View
          style={[
            styles.resolutionCard,
            presentation.tone === "success" && styles.resolutionSuccess,
            presentation.tone === "warning" && styles.resolutionWarning,
            presentation.tone === "danger" && styles.resolutionDanger,
          ]}
        >
          <Text style={styles.emptyTitle}>{presentation.title}</Text>
          <Text style={styles.emptyBody}>{presentation.body}</Text>
          {resolution && (
            <View style={styles.metaBlock}>
              <Text style={styles.metaRow}>Ticket: {resolution.ticket_id}</Text>
              <Text style={styles.metaRow}>Host: {resolution.host_id}</Text>
              <Text style={styles.metaRow}>Outcome: {resolution.outcome}</Text>
              {resolution.applied_decision && (
                <Text style={styles.metaRow}>
                  Applied decision: {resolution.applied_decision}
                </Text>
              )}
              {resolution.resolved_by && (
                <Text style={styles.metaRow}>Resolved by: {resolution.resolved_by}</Text>
              )}
            </View>
          )}
          <Pressable style={styles.backBtn} onPress={() => router.back()}>
            <Text style={styles.btnText}>Return to Inbox</Text>
          </Pressable>
        </View>
      </View>
    );
  }

  const handleOpenNativeSheet = async () => {
    setBusy(true);
    setError(null);
    try {
      const { sheet } = await launchNativeApprovalSheet(ticket);
      setOutcome(sheet);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const handleRetry = async () => {
    if (!outboxItem) return;
    setRetrying(true);
    setError(null);
    try {
      await retryOutboxItem("approval", outboxItem.ticket_id);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setRetrying(false);
    }
  };

  const expiresInSec = Math.max(0, ticket.expires_at - Math.floor(nowMs / 1000));
  const isAwaiting = outboxItem?.status === "awaiting_reconnect";
  const isPending = outboxItem?.status === "pending_host";
  const hasActiveOutbox = isAwaiting || isPending;

  return (
    <ScrollView style={styles.screen} contentContainerStyle={styles.content}>
      <View style={styles.card}>
        <Text style={styles.kicker}>
          {ticket.harness.toUpperCase()} • {ticket.channel}
        </Text>
        <Text style={styles.toolName}>{ticket.tool_name}</Text>

        {ticket.summary && <Text style={styles.summary}>{ticket.summary}</Text>}

        <View style={styles.metaBlock}>
          <Text style={styles.metaRow}>Repo: {ticket.repo_label ?? ticket.cwd}</Text>
          <Text style={styles.metaRow}>CWD: {ticket.cwd}</Text>
          <Text style={styles.metaRow}>Dedup Key: {ticket.dedup_key}</Text>
          <Text style={styles.metaRow}>
            input_sha256: {ticket.input_sha256.slice(0, 20)}…
          </Text>
          <Text style={styles.metaRow}>Expires in: {expiresInSec}s</Text>
        </View>

        {outboxItem && (
          <View
            style={[
              styles.outboxCard,
              isAwaiting && styles.outboxAwaiting,
              isPending && styles.outboxPending,
              outboxItem.status === "expired" && styles.outboxError,
              outboxItem.status === "rejected" && styles.outboxError,
            ]}
          >
            <View style={styles.outboxHeader}>
              <Text
                style={[
                  styles.outboxStatus,
                  isAwaiting && styles.textAmber,
                  isPending && styles.textInfo,
                ]}
              >
                {isAwaiting
                  ? "Awaiting Reconnect"
                  : isPending
                    ? "Pending Host Confirmation"
                    : outboxItem.status.toUpperCase()}
              </Text>
              {hasActiveOutbox && (
                <Text style={styles.expiryTimer}>
                  {formatExpiryCountdown(outboxItem.expires_at, nowMs)}
                </Text>
              )}
            </View>
            <Text style={styles.outcomeText}>
              {isAwaiting
                ? `Signed "${outboxItem.decision}" with hardware P-256 key. Not yet confirmed by host — will send automatically when tunnel reconnects.`
                : isPending
                  ? `Signed "${outboxItem.decision}" sent to host ${outboxItem.host_id}. Waiting for authoritative host approval_resolved confirmation.`
                  : outboxItem.reason ?? `Decision status: ${outboxItem.status}.`}
            </Text>
            {isAwaiting && (
              <View style={styles.outboxActions}>
                <Pressable
                  style={styles.outboxCancelBtn}
                  onPress={() => cancelOutboxItem("approval", outboxItem.ticket_id)}
                >
                  <Text style={styles.outboxCancelText}>Cancel</Text>
                </Pressable>
                <Pressable
                  style={styles.outboxRetryBtn}
                  disabled={retrying}
                  onPress={() => void handleRetry()}
                >
                  <Text style={styles.outboxRetryText}>
                    {retrying ? "Retrying..." : "Retry Now"}
                  </Text>
                </Pressable>
              </View>
            )}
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

        <Pressable
          style={[styles.launchBtn, (busy || hasActiveOutbox) && styles.disabled]}
          disabled={busy || hasActiveOutbox}
          onPress={handleOpenNativeSheet}
        >
          <Text style={styles.btnText}>
            {busy
              ? "Waiting for Biometric Signature..."
              : hasActiveOutbox
                ? "Signed Decision Pending Host Confirmation"
                : "Inspect Full Payload & Decide (Native Sheet)"}
          </Text>
        </Pressable>

        {outcome && outcome.status !== "signed" && (
          <View style={styles.outcomeBox}>
            <Text style={styles.outcomeTitle}>Outcome: {outcome.status.toUpperCase()}</Text>
            {outcome.status === "hash_mismatch" && (
              <Text style={styles.errorText}>
                Canonical payload verification failed (hash mismatch or non-canonical numeric
                value). Signing refused — approve at desktop only.
              </Text>
            )}
            {outcome.error_message && (
              <Text style={styles.errorText}>{outcome.error_message}</Text>
            )}
          </View>
        )}
        {error && <Text style={styles.errorText}>{error}</Text>}
      </View>
    </ScrollView>
  );
}

const styles = StyleSheet.create({
  screen: { flex: 1, backgroundColor: colors.bg },
  content: { padding: spacing.lg },
  emptyWrap: {
    flex: 1,
    backgroundColor: colors.bg,
    justifyContent: "center",
    padding: spacing.xl,
  },
  resolutionCard: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.lg,
    padding: spacing.lg,
  },
  resolutionSuccess: { borderColor: colors.success },
  resolutionWarning: { borderColor: colors.warning },
  resolutionDanger: { borderColor: colors.danger },
  emptyTitle: { color: colors.text, fontSize: 18, fontWeight: "800", marginBottom: spacing.sm },
  emptyBody: { color: colors.textMuted, fontSize: 14, lineHeight: 20, marginBottom: spacing.md },
  backBtn: {
    marginTop: spacing.md,
    backgroundColor: colors.surfaceElevated,
    paddingVertical: spacing.md,
    borderRadius: radii.md,
    alignItems: "center",
  },
  card: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.lg,
    padding: spacing.lg,
  },
  kicker: { color: colors.accent, fontSize: 11, fontWeight: "800", letterSpacing: 0.4 },
  toolName: { color: colors.text, fontSize: 22, fontWeight: "800", marginTop: 4 },
  summary: { color: colors.text, fontSize: 14, marginTop: spacing.sm, lineHeight: 20 },
  metaBlock: {
    marginTop: spacing.md,
    backgroundColor: colors.bg,
    borderRadius: radii.sm,
    padding: spacing.md,
    gap: 4,
  },
  metaRow: { color: colors.textMuted, fontFamily: "Courier", fontSize: 12 },
  outboxCard: {
    marginTop: spacing.md,
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.md,
    gap: spacing.sm,
  },
  outboxAwaiting: { borderColor: colors.warning },
  outboxPending: { borderColor: colors.accent },
  outboxError: { borderColor: colors.danger },
  outboxHeader: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
  },
  outboxStatus: {
    fontFamily: "Courier",
    fontSize: 12,
    fontWeight: "700",
    color: colors.text,
  },
  textAmber: { color: colors.warning },
  textInfo: { color: colors.accent },
  expiryTimer: {
    fontFamily: "Courier",
    fontSize: 11,
    color: colors.textMuted,
  },
  outboxActions: {
    flexDirection: "row",
    gap: spacing.sm,
    marginTop: spacing.xs,
  },
  outboxCancelBtn: {
    flex: 1,
    minHeight: 44,
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    alignItems: "center",
    justifyContent: "center",
  },
  outboxCancelText: { color: colors.text, fontWeight: "600", fontSize: 14 },
  outboxRetryBtn: {
    flex: 1,
    minHeight: 44,
    backgroundColor: colors.accent,
    borderRadius: radii.sm,
    alignItems: "center",
    justifyContent: "center",
  },
  outboxRetryText: { color: colors.bg, fontWeight: "700", fontSize: 14 },
  securityNotice: {
    marginTop: spacing.md,
    backgroundColor: colors.infoBg,
    borderWidth: 1,
    borderColor: colors.info,
    borderRadius: radii.md,
    padding: spacing.md,
  },
  securityTitle: { color: colors.info, fontWeight: "800", fontSize: 12, marginBottom: 4 },
  securityText: { color: colors.text, fontSize: 12, lineHeight: 18 },
  launchBtn: {
    marginTop: spacing.lg,
    backgroundColor: colors.success,
    paddingVertical: spacing.md + 2,
    borderRadius: radii.md,
    alignItems: "center",
  },
  disabled: { opacity: 0.5 },
  btnText: { color: colors.text, fontWeight: "800", fontSize: 15 },
  outcomeBox: {
    marginTop: spacing.md,
    backgroundColor: colors.surfaceElevated,
    borderRadius: radii.md,
    padding: spacing.md,
  },
  outcomeTitle: { color: colors.text, fontWeight: "800", fontSize: 13 },
  outcomeText: { color: colors.textMuted, fontSize: 12, lineHeight: 18 },
  errorText: { color: colors.danger, fontSize: 12, marginTop: 6 },
});
