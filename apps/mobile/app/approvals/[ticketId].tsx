import { useEffect, useMemo, useState } from "react";
import { StyleSheet, Text, View } from "react-native";
import { useLocalSearchParams, useRouter } from "expo-router";
import type { NativeApprovalSheetOutcome } from "@waylode/crypto";
import { DiffHunkList } from "@/components/DiffHunkList";
import { FreshnessBanner } from "@/components/FreshnessBanner";
import { extractApprovalDiffFiles } from "@/diff/mobileDiff";
import {
  deriveWorktreeLabel,
  executeNativeApprovalSheet,
  resolveTicketSession,
} from "@/state/approvalSheetHelpers";
import { useControlPlane } from "@/state/ControlPlaneContext";
import { getApprovalActionGate, getTicketExpiryState } from "@/state/freshness";
import { useNowTick } from "@/state/useNowTick";
import { colors, radii, spacing } from "@/theme/tokens";
import { Button, MonoText, ScreenLayout } from "@/ui";

export { executeNativeApprovalSheet };

/**
 * Approval Queue Detail & Native Hardware-Signed Sheet Trigger (Opus M1, M2, M3, P0-4).
 *
 * Security invariants:
 * - Displays tool summary, repo/worktree context, inline diff preview, and `input_sha256` prefix.
 * - Launches the native/Rust `WaylodeApprovalSheet` which renders the FULL canonical bytes
 *   directly in native UIKit/Android View, recomputes `input_sha256` in Rust, prompts biometrics,
 *   and signs strictly `allow_once | deny | deny_and_interrupt` with Secure Enclave / StrongBox P-256.
 * - NEVER allows `updatedInput` or `updatedPermissions`.
 */
export default function ApprovalTicketScreen() {
  const { ticketId } = useLocalSearchParams<{ ticketId: string }>();
  const router = useRouter();
  const { state, launchNativeApprovalSheet } = useControlPlane();
  const [outcome, setOutcome] = useState<NativeApprovalSheetOutcome | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    setOutcome(null);
  }, [ticketId]);

  const ticket = state.openTickets.find((t) => t.ticket_id === ticketId);
  const matchingSession = useMemo(
    () => (ticket ? resolveTicketSession(state.sessions, ticket) : undefined),
    [state.sessions, ticket],
  );
  const worktreeLabel = deriveWorktreeLabel(matchingSession);
  const diffFiles = useMemo(
    () => (ticket ? extractApprovalDiffFiles(ticket, matchingSession) : []),
    [ticket, matchingSession],
  );
  const nowMs = useNowTick(Boolean(ticket), 1000);

  if (!ticket) {
    return (
      <ScreenLayout scroll={false} keyboardAvoiding={false}>
        <FreshnessBanner padded />
        <View style={styles.emptyWrap}>
          <Text style={styles.emptyTitle}>Ticket No Longer Pending</Text>
          <Text style={styles.emptyBody}>
            This approval request was already resolved locally on desktop, cancelled (user returned
            or pressed Esc/Ctrl-C), or expired.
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

  const expiry = getTicketExpiryState(ticket.expires_at, nowMs);
  const gate = getApprovalActionGate({
    connectionState: state.connectionState,
    resyncing: state.resyncing,
    expiresAtSec: ticket.expires_at,
    nowMs,
    busy,
  });

  const handleOpenNativeSheet = async () => {
    const liveGate = getApprovalActionGate({
      connectionState: state.connectionState,
      resyncing: state.resyncing,
      expiresAtSec: ticket.expires_at,
      nowMs: Date.now(),
      busy,
    });
    if (!liveGate.allowed) {
      return;
    }
    setBusy(true);
    try {
      const result = await executeNativeApprovalSheet(launchNativeApprovalSheet, ticket);
      setOutcome(result);
    } finally {
      setBusy(false);
    }
  };

  return (
    <ScreenLayout keyboardAvoiding={false}>
      <FreshnessBanner />

      <View style={[styles.card, state.connectionState !== "connected" && styles.cachedCard]}>
        <Text style={styles.kicker}>
          {ticket.harness.toUpperCase()} • {ticket.channel}
        </Text>
        <Text style={styles.toolName}>{ticket.tool_name}</Text>

        {ticket.summary && <Text style={styles.summary}>{ticket.summary}</Text>}

        <View style={styles.metaBlock}>
          <View style={styles.metaLine}>
            <MonoText style={styles.metaKey}>Repo:</MonoText>
            <MonoText style={styles.metaVal} numberOfLines={1}>
              {ticket.repo_label ?? ticket.cwd}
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
              {ticket.cwd}
            </MonoText>
          </View>
          <View style={styles.metaLine}>
            <MonoText style={styles.metaKey}>Dedup Key:</MonoText>
            <MonoText style={styles.metaVal} numberOfLines={1}>
              {ticket.dedup_key}
            </MonoText>
          </View>
          <View style={styles.metaLine}>
            <MonoText style={styles.metaKey}>input_sha256:</MonoText>
            <MonoText style={styles.metaVal} numberOfLines={1}>
              {ticket.input_sha256.slice(0, 20)}…
            </MonoText>
          </View>
          <View style={styles.metaLine}>
            <MonoText style={styles.metaKey}>{expiry.expired ? "Status:" : "Expires in:"}</MonoText>
            <MonoText style={[styles.metaAccent, expiry.expired && styles.expiredRow]}>
              {expiry.expired ? "Expired (0s)" : `${expiry.remainingSec}s`}
            </MonoText>
          </View>
        </View>

        {diffFiles.length > 0 && (
          <View style={styles.diffSection}>
            <Text style={styles.sectionHeading}>Proposed File Changes</Text>
            <DiffHunkList files={diffFiles} />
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
          style={styles.launchBtn}
          disabled={!gate.allowed}
          loading={busy}
          label={gate.reason ?? "Inspect Full Payload & Decide (Native Sheet)"}
          onPress={handleOpenNativeSheet}
        />

        {outcome && (
          <View style={styles.outcomeBox}>
            <Text style={styles.outcomeTitle}>Outcome: {outcome.status.toUpperCase()}</Text>
            {outcome.signed_decision && (
              <Text style={styles.outcomeText}>
                Signed `{outcome.signed_decision.decision}` with hardware P-256 key and
                dispatched to host `{outcome.signed_decision.host_id}`.
              </Text>
            )}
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
            {outcome.error_message && (
              <Text style={styles.errorText}>{outcome.error_message}</Text>
            )}
          </View>
        )}
      </View>
    </ScreenLayout>
  );
}

const styles = StyleSheet.create({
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
  },
  outcomeBox: {
    marginTop: spacing.md,
    backgroundColor: colors.surfaceElevated,
    borderRadius: radii.md,
    padding: spacing.md,
  },
  outcomeTitle: { color: colors.text, fontWeight: "800", fontSize: 13 },
  outcomeText: { color: colors.textMuted, fontSize: 12, marginTop: 4 },
  warningText: { color: colors.warning, fontSize: 12, marginTop: 6, lineHeight: 18 },
  errorText: { color: colors.dangerText, fontSize: 12, marginTop: 4 },
});
