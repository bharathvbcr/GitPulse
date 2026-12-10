import { useEffect, useMemo, useState } from "react";
import {
  Platform,
  Pressable,
  ScrollView,
  StyleSheet,
  Text,
  View,
} from "react-native";
import { useLocalSearchParams } from "expo-router";
import { WaylodeCrypto } from "@waylode/crypto";
import { isPtyInputUnlocked } from "@/client/ControlPlaneClient";
import { utf8ToBase64 } from "@/client/noiseRelayTransport";
import { PtyAccessoryBar } from "@/components/PtyAccessoryBar";
import type { PtyScreenLine, PtyStyledSpan } from "@/protocol/types";
import { resolveAnsiColor, sha256HexUtf8 } from "@/pty/ptyHelpers";
import { useControlPlane } from "@/state/ControlPlaneContext";
import { colors, radii, spacing } from "@/theme/tokens";

const DEFAULT_PTY_ROWS = 24;
const DEFAULT_PTY_COLS = 80;
const TERMINAL_BG = "#040E1F";
const TERMINAL_FG = "#D8E3FB";

const MONO_FONT = Platform.select({
  ios: "Menlo",
  android: "monospace",
  default: "Courier",
});

function renderStyledLine(
  line: PtyScreenLine,
  rowIdx: number,
  keyPrefix: string,
  showCursor?: boolean,
) {
  const spans: readonly PtyStyledSpan[] =
    line.spans.length > 0 ? line.spans : [{ text: " " }];

  return (
    <Text key={`${keyPrefix}-${rowIdx}`} style={styles.termLine} selectable>
      {spans.map((span, idx) => {
        const fg = resolveAnsiColor(span.fg);
        const bg = resolveAnsiColor(span.bg);
        const effectiveFg = span.inverse ? bg ?? TERMINAL_BG : fg ?? TERMINAL_FG;
        const effectiveBg = span.inverse ? fg ?? TERMINAL_FG : bg;

        return (
          <Text
            key={`${keyPrefix}-${rowIdx}-${idx}`}
            style={[
              styles.termSpan,
              { color: effectiveFg },
              effectiveBg ? { backgroundColor: effectiveBg } : null,
              span.bold ? styles.spanBold : null,
              span.italic ? styles.spanItalic : null,
              span.underline ? styles.spanUnderline : null,
            ]}
          >
            {span.text}
          </Text>
        );
      })}
      {showCursor ? <Text style={styles.cursorBlock}> </Text> : null}
    </Text>
  );
}

/**
 * Native Host-Rendered VT100 Snapshot Drawer + Per-Command Signed Composer.
 *
 * Security invariants:
 * - Strictly READ-ONLY by default.
 * - Unlocking the command composer requires BOTH:
 *   1. An active, unexpired Desktop-granted time-boxed `PtyConsentGrant` for this session + device.
 *   2. Local hardware biometric step-up (`WaylodeCrypto.authenticateBiometricStepUp`).
 * - Every submitted command or control sequence is signed per payload with the device's
 *   hardware P-256 key (`WaylodeCrypto.signPtyInputPayload`), binding `host_id`,
 *   `ticket_id = grant.audit_id`, single-use `nonce`, and `input_sha256` to the exact bytes
 *   verified by `PtyInputGate::authorize_input` on the host.
 * - Auto-relocks immediately when grant expires or drawer unmounts.
 */
export default function PtyDrawerScreen() {
  const { sessionKey } = useLocalSearchParams<{ sessionKey: string }>();
  const decodedKey = sessionKey ? decodeURIComponent(sessionKey) : "";
  const {
    state,
    deviceKeys,
    attachPty,
    detachPty,
    requestPtyHistory,
    sendPtyInput,
  } = useControlPlane();

  const [biometricAttestedAtMs, setBiometricAttestedAtMs] = useState<number | null>(null);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [stepUpError, setStepUpError] = useState<string | null>(null);
  const [signing, setSigning] = useState(false);

  const session = useMemo(
    () => state.sessions.find((s) => s.session_key === decodedKey),
    [state.sessions, decodedKey],
  );
  const screen = state.ptyScreens[decodedKey];
  const grant = state.ptyGrants[decodedKey];
  const deviceId = deviceKeys?.device_id ?? "mobile-pending";

  const inputUnlocked = isPtyInputUnlocked({
    grant,
    sessionKey: decodedKey,
    deviceId,
    biometricAttestedAtMs,
    nowMs,
  });

  // Periodic tick to auto-relock immediately when time-boxed Desktop consent expires
  useEffect(() => {
    const id = setInterval(() => setNowMs(Date.now()), 1000);
    return () => {
      clearInterval(id);
      setBiometricAttestedAtMs(null);
    };
  }, []);

  // Attach host headless VT100 emulator on mount; detach and release host state on unmount
  useEffect(() => {
    if (!decodedKey) return;
    attachPty(decodedKey, DEFAULT_PTY_ROWS, DEFAULT_PTY_COLS);
    return () => {
      detachPty(decodedKey);
    };
  }, [attachPty, detachPty, decodedKey]);

  const handleBiometricUnlock = async () => {
    setStepUpError(null);
    const result = await WaylodeCrypto.authenticateBiometricStepUp(
      `Unlock signed PTY composer for ${decodedKey}`,
    );
    if (result.ok && result.attested_at_ms) {
      setBiometricAttestedAtMs(result.attested_at_ms);
    } else {
      setStepUpError(result.error_message ?? "Biometric step-up failed.");
    }
  };

  const handleSignAndSend = async (
    payload: string,
    previewLabel: string,
  ): Promise<boolean> => {
    setStepUpError(null);
    if (!grant || !inputUnlocked) {
      setStepUpError("PTY input is locked. Complete Desktop consent and biometric unlock first.");
      return false;
    }

    setSigning(true);
    try {
      const dataB64 = utf8ToBase64(payload);
      const inputSha256 = await sha256HexUtf8(payload);
      const expiresAtSec = Math.max(
        Math.floor(Date.now() / 1000) + 15,
        Math.floor(grant.expires_at_ms / 1000),
      );
      const outcome = await WaylodeCrypto.signPtyInputPayload({
        host_id: session?.host_id ?? "local-host",
        session_key: decodedKey,
        consent_grant_id: grant.audit_id,
        payload_b64: dataB64,
        expected_payload_sha256: inputSha256,
        preview_text: previewLabel,
        repo_label: session?.repo_label ?? decodedKey,
        expires_at: expiresAtSec,
      });

      if (outcome.status !== "signed" || !outcome.signed_decision) {
        if (outcome.status !== "cancelled") {
          setStepUpError(
            outcome.error_message ?? `Hardware P-256 signing failed (${outcome.status}).`,
          );
        }
        return false;
      }

      sendPtyInput(decodedKey, dataB64, biometricAttestedAtMs, outcome.signed_decision);
      return true;
    } catch (err) {
      setStepUpError(err instanceof Error ? err.message : "Failed to sign PTY payload.");
      return false;
    } finally {
      setSigning(false);
    }
  };

  const remainingSec =
    grant && grant.expires_at_ms > nowMs
      ? Math.ceil((grant.expires_at_ms - nowMs) / 1000)
      : 0;
  const hasActiveGrant = Boolean(grant && remainingSec > 0);

  const shortKeyTag = useMemo(() => {
    const raw = deviceKeys?.device_id ?? "PENDING";
    return raw.slice(-4).toUpperCase();
  }, [deviceKeys?.device_id]);

  const title = session?.title ?? session?.repo_label ?? decodedKey ?? "PTY Session";
  const rows = screen?.rows ?? DEFAULT_PTY_ROWS;
  const cols = screen?.cols ?? DEFAULT_PTY_COLS;
  const isSynced = Boolean(screen && screen.snapshotSeq > 0 && !screen.resyncing);
  const snapshotStatus = screen && screen.snapshotSeq > 0
    ? screen.resyncing
      ? `Resyncing · ${cols}x${rows}`
      : `Snapshot synced · ${cols}x${rows}`
    : `Connecting · ${cols}x${rows}`;

  return (
    <View style={styles.screen}>
      {/* Compact Dark Slate Header */}
      <View style={styles.header}>
        <View style={styles.headerLeft}>
          <View style={styles.termBadge}>
            <Text style={styles.termBadgeText}>{">_"}</Text>
          </View>
          <Text style={styles.headerTitle} numberOfLines={1}>
            {title}
          </Text>
        </View>

        <View style={styles.syncPill}>
          <View
            style={[
              styles.syncDot,
              isSynced ? styles.syncDotOk : styles.syncDotPending,
            ]}
          />
          <Text style={styles.syncText} numberOfLines={1}>
            {snapshotStatus}
          </Text>
        </View>
      </View>

      {/* Slim Full-Width Load Earlier History Strip */}
      <Pressable
        accessibilityRole="button"
        accessibilityLabel="Load earlier terminal history"
        style={[
          styles.historyStrip,
          screen?.loadingHistory && styles.historyStripBusy,
        ]}
        disabled={!decodedKey || Boolean(screen?.loadingHistory)}
        onPress={() => requestPtyHistory(decodedKey)}
      >
        <Text style={styles.historyStripText}>
          {screen?.loadingHistory
            ? "Loading earlier history…"
            : screen && screen.historyLines.length > 0 && !screen.hasMoreHistory
              ? `Earlier history loaded (${screen.historyLines.length} lines)`
              : "↑ Load earlier history"}
        </Text>
      </Pressable>

      {/* Native Host-Rendered VT100 Viewport */}
      <ScrollView
        style={styles.viewport}
        contentContainerStyle={styles.viewportContent}
        showsVerticalScrollIndicator
      >
        <Text style={styles.sessionMetaLine}>
          {`— session: ${decodedKey || "unknown"} · host: ${session?.host_id ?? "local-host"} —`}
        </Text>

        {screen && screen.historyLines.length > 0 ? (
          <View style={styles.historyBlock}>
            {screen.historyLines.map((line, idx) => renderStyledLine(line, idx, "hist"))}
            <Text style={styles.historyDivider}>
              {"─── live viewport ───"}
            </Text>
          </View>
        ) : null}

        {screen && screen.lines.length > 0 ? (
          screen.lines.map((line, rowIdx) =>
            renderStyledLine(
              line,
              rowIdx,
              "live",
              screen.cursorVisible && rowIdx === screen.cursorRow,
            ),
          )
        ) : (
          <Text style={styles.placeholderLine}>
            Waiting for authoritative host VT100 snapshot…
          </Text>
        )}
      </ScrollView>

      {/* Subtle Crypto Verification Strip */}
      <View style={styles.cryptoStrip}>
        <Text style={styles.cryptoText}>{`P-256 · KEY #${shortKeyTag}`}</Text>
        <Text style={styles.cryptoText}>
          {inputUnlocked ? "HOST VERIFIED" : "READ-ONLY"}
        </Text>
      </View>

      {/* Bottom Anchored Signed Command Composer Card */}
      <PtyAccessoryBar
        enabled={inputUnlocked}
        hasActiveGrant={hasActiveGrant}
        remainingSec={remainingSec}
        auditId={grant?.audit_id}
        signing={signing}
        errorMessage={stepUpError}
        onUnlock={handleBiometricUnlock}
        onLock={() => setBiometricAttestedAtMs(null)}
        onSignAndSend={handleSignAndSend}
      />
    </View>
  );
}

const styles = StyleSheet.create({
  screen: {
    flex: 1,
    backgroundColor: TERMINAL_BG,
  },
  header: {
    flexDirection: "row",
    alignItems: "center",
    justifyContent: "space-between",
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm + 2,
    backgroundColor: colors.surface,
    borderBottomWidth: 1,
    borderBottomColor: colors.border,
    gap: spacing.sm,
  },
  headerLeft: {
    flexDirection: "row",
    alignItems: "center",
    gap: spacing.sm,
    flexShrink: 1,
  },
  termBadge: {
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.accent,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.xs + 2,
    paddingVertical: 2,
  },
  termBadgeText: {
    color: colors.accent,
    fontFamily: MONO_FONT,
    fontSize: 11,
    fontWeight: "800",
  },
  headerTitle: {
    color: colors.text,
    fontSize: 15,
    fontWeight: "700",
    flexShrink: 1,
  },
  syncPill: {
    flexDirection: "row",
    alignItems: "center",
    gap: spacing.xs + 1,
  },
  syncDot: {
    width: 7,
    height: 7,
    borderRadius: radii.pill,
  },
  syncDotOk: {
    backgroundColor: colors.accent,
  },
  syncDotPending: {
    backgroundColor: colors.warning,
  },
  syncText: {
    color: colors.textMuted,
    fontSize: 11,
    fontWeight: "600",
  },
  historyStrip: {
    backgroundColor: colors.bg,
    borderBottomWidth: 1,
    borderBottomColor: colors.border,
    paddingVertical: spacing.xs + 3,
    alignItems: "center",
    justifyContent: "center",
  },
  historyStripBusy: {
    opacity: 0.65,
  },
  historyStripText: {
    color: colors.textMuted,
    fontSize: 12,
    fontWeight: "600",
  },
  viewport: {
    flex: 1,
    backgroundColor: TERMINAL_BG,
  },
  viewportContent: {
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm + 2,
    gap: 2,
  },
  sessionMetaLine: {
    color: colors.textDim,
    fontFamily: MONO_FONT,
    fontSize: 11,
    marginBottom: spacing.xs,
  },
  historyBlock: {
    marginBottom: spacing.xs,
  },
  historyDivider: {
    color: colors.textDim,
    fontFamily: MONO_FONT,
    fontSize: 10,
    marginVertical: spacing.xs,
  },
  termLine: {
    fontFamily: MONO_FONT,
    fontSize: 12.5,
    lineHeight: 18,
    color: TERMINAL_FG,
  },
  termSpan: {
    fontFamily: MONO_FONT,
    fontSize: 12.5,
    lineHeight: 18,
  },
  spanBold: {
    fontWeight: "700",
  },
  spanItalic: {
    fontStyle: "italic",
  },
  spanUnderline: {
    textDecorationLine: "underline",
  },
  cursorBlock: {
    backgroundColor: colors.accent,
    color: TERMINAL_BG,
  },
  placeholderLine: {
    color: colors.textDim,
    fontFamily: MONO_FONT,
    fontSize: 12,
    marginTop: spacing.sm,
  },
  cryptoStrip: {
    flexDirection: "row",
    alignItems: "center",
    justifyContent: "space-between",
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.xs + 2,
    backgroundColor: TERMINAL_BG,
  },
  cryptoText: {
    color: colors.textDim,
    fontFamily: MONO_FONT,
    fontSize: 10,
    letterSpacing: 0.8,
    fontWeight: "600",
  },
});

