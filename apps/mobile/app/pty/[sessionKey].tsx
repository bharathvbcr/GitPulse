import { useEffect, useMemo, useRef, useState } from "react";
import { Pressable, StyleSheet, Text, View } from "react-native";
import { useLocalSearchParams } from "expo-router";
import { WebView, type WebViewMessageEvent } from "react-native-webview";
import { WaylodeCrypto } from "@waylode/crypto";
import { isPtyInputUnlocked } from "@/client/ControlPlaneClient";
import { PtyAccessoryBar } from "@/components/PtyAccessoryBar";
import { encodeUtf8ToBase64 } from "@/pty/base64";
import { buildQuarantinedXtermHtml } from "@/pty/xtermHtml";
import { useControlPlane } from "@/state/ControlPlaneContext";
import { colors, radii, spacing } from "@/theme/tokens";

type PendingTerminalWrite =
  | { readonly kind: "snapshot"; readonly dataB64: string }
  | { readonly kind: "chunk"; readonly dataB64: string };

/**
 * Quarantined Opt-In PTY Drawer (Opus P0-7).
 *
 * Security invariants:
 * - Strictly READ-ONLY by default.
 * - Unlocking `pty_input` requires BOTH:
 *   1. An active, unexpired Desktop-granted time-boxed `PtyConsentGrant` for this session + device.
 *   2. Local hardware biometric step-up (`WaylodeCrypto.authenticateBiometricStepUp`), sending
 *      a session-scoped hardware P-256 `pty_unlock_session` frame when signed.
 * - Auto-relocks immediately when grant expires, is revoked, or drawer unmounts.
 * - Read-only viewers NEVER emit `pty_resize` frames that shrink Desktop terminal dimensions.
 * - WebView stays strictly quarantined (`originWhitelist={["about:blank"]}`, `allowFileAccess={false}`,
 *   `allowUniversalAccessFromFileURLs={false}`, `default-src 'none'`).
 */
const MAX_PENDING_WRITES = 256;
const MAX_PENDING_B64_CHARS = 512 * 1024;

export default function PtyDrawerScreen() {
  const { sessionKey } = useLocalSearchParams<{ sessionKey: string }>();
  const decodedKey = sessionKey ? decodeURIComponent(sessionKey) : "";
  const {
    state,
    deviceKeys,
    client,
    unlockPtySession,
    sendPtyInput,
    sendPtyResize,
  } = useControlPlane();

  // react-native-webview 14.0.1 declares `class WebView<P = undefined>` and types its props as
  // `WebViewProps & P`, which collapses to `never` for the default; `unknown` is the identity.
  const webViewRef = useRef<WebView<unknown>>(null);
  const webViewReadyRef = useRef(false);
  const hasHydratedSnapshotRef = useRef(false);
  const pendingWritesRef = useRef<PendingTerminalWrite[]>([]);
  const pendingCharsRef = useRef(0);

  const [biometricAttestedAtMs, setBiometricAttestedAtMs] = useState<number | null>(null);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [stepUpError, setStepUpError] = useState<string | null>(null);
  const [scrollbackTruncated, setScrollbackTruncated] = useState(false);

  const quarantinedHtml = useMemo(() => buildQuarantinedXtermHtml(), []);
  const grant = state.ptyGrants[decodedKey];
  const deviceId = deviceKeys?.device_id ?? "mobile-pending";

  const inputUnlocked = isPtyInputUnlocked({
    grant,
    sessionKey: decodedKey,
    deviceId,
    biometricAttestedAtMs,
    nowMs,
  });

  const dispatchWriteToWebView = (item: PendingTerminalWrite) => {
    const safeJson = JSON.stringify(item.dataB64);
    const fnName =
      item.kind === "snapshot" ? "__waylodeWriteSnapshot" : "__waylodeWriteChunk";
    webViewRef.current?.injectJavaScript?.(
      `window.${fnName} && window.${fnName}(${safeJson}); true;`,
    );
  };

  const enqueueOrWrite = (item: PendingTerminalWrite) => {
    if (!webViewReadyRef.current) {
      if (item.kind === "snapshot") {
        // Snapshot supersedes earlier queued chunks.
        pendingWritesRef.current = [item];
        pendingCharsRef.current = item.dataB64.length;
      } else {
        pendingWritesRef.current.push(item);
        pendingCharsRef.current += item.dataB64.length;
        while (
          pendingWritesRef.current.length > MAX_PENDING_WRITES ||
          pendingCharsRef.current > MAX_PENDING_B64_CHARS
        ) {
          const dropped = pendingWritesRef.current.shift();
          if (!dropped) break;
          pendingCharsRef.current = Math.max(0, pendingCharsRef.current - dropped.dataB64.length);
        }
      }
      return;
    }
    dispatchWriteToWebView(item);
  };

  // Periodic tick to auto-relock immediately when time-boxed Desktop consent expires
  useEffect(() => {
    const id = setInterval(() => setNowMs(Date.now()), 1000);
    return () => {
      clearInterval(id);
      setBiometricAttestedAtMs(null);
    };
  }, []);

  // Hydrate bounded initial scrollback (`pty_snapshot`) and stream live `pty_output`.
  // Depend only on stable `client` and `decodedKey` so control-plane state updates
  // never re-subscribe or reset terminal scrollback.
  useEffect(() => {
    if (!decodedKey) return;
    hasHydratedSnapshotRef.current = false;
    setScrollbackTruncated(false);
    const unsubSnapshot = client.subscribePtySnapshot((key, snapshot) => {
      if (key !== decodedKey) return;
      if (hasHydratedSnapshotRef.current) return;
      hasHydratedSnapshotRef.current = true;
      setScrollbackTruncated(Boolean(snapshot.truncated));
      enqueueOrWrite({ kind: "snapshot", dataB64: snapshot.data_b64 });
    });
    const unsubOutput = client.subscribePtyOutput((key, dataB64) => {
      if (key !== decodedKey) return;
      enqueueOrWrite({ kind: "chunk", dataB64 });
    });
    client.subscribePtySession(decodedKey);
    return () => {
      unsubSnapshot();
      unsubOutput();
    };
  }, [client, decodedKey]);

  const handleWebViewMessage = (event: WebViewMessageEvent) => {
    let msg: { type?: string; cols?: number; rows?: number };
    try {
      msg = JSON.parse(event.nativeEvent.data) as {
        type?: string;
        cols?: number;
        rows?: number;
      };
    } catch {
      return;
    }

    if (msg.type === "ready") {
      webViewReadyRef.current = true;
      const queued = pendingWritesRef.current;
      pendingWritesRef.current = [];
      pendingCharsRef.current = 0;
      for (const item of queued) {
        dispatchWriteToWebView(item);
      }
      return;
    }

    // Read-only viewers MUST NOT send PtyResize frames that shrink Desktop terminal dimensions.
    if (
      msg.type === "resize" &&
      inputUnlocked &&
      typeof msg.cols === "number" &&
      typeof msg.rows === "number"
    ) {
      sendPtyResize(decodedKey, msg.cols, msg.rows, biometricAttestedAtMs);
    }
  };

  const handleBiometricUnlock = async () => {
    setStepUpError(null);
    const result = await WaylodeCrypto.authenticateBiometricStepUp(
      `Unlock time-boxed PTY input for ${decodedKey}`,
    );
    if (result.ok && result.attested_at_ms) {
      if (!result.signed_decision) {
        setStepUpError(
          "Hardware-signed step-up decision unavailable; session remains read-only.",
        );
        return;
      }
      try {
        unlockPtySession(decodedKey, result.signed_decision);
      } catch (err) {
        setStepUpError(
          err instanceof Error ? err.message : "Failed to send PTY unlock frame.",
        );
        return;
      }
      setBiometricAttestedAtMs(result.attested_at_ms);
    } else {
      setStepUpError(result.error_message ?? "Biometric step-up failed.");
    }
  };

  const remainingSec =
    grant && grant.expires_at_ms > nowMs
      ? Math.ceil((grant.expires_at_ms - nowMs) / 1000)
      : 0;
  const hasActiveGrant = Boolean(grant && remainingSec > 0);

  return (
    <View style={styles.screen}>
      {/* Compact single-row Opus P0-7 Status Header */}
      <View style={[styles.header, inputUnlocked ? styles.headerUnlocked : styles.headerLocked]}>
        <View style={styles.headerStatus}>
          <View
            style={[
              styles.statusDot,
              inputUnlocked
                ? styles.dotUnlocked
                : hasActiveGrant
                  ? styles.dotConsentReady
                  : styles.dotLocked,
            ]}
          />
          <Text style={styles.headerText} numberOfLines={1}>
            {inputUnlocked
              ? `UNLOCKED • ${remainingSec}s • AUDITED`
              : hasActiveGrant
                ? `READ-ONLY • Consent ${remainingSec}s`
                : "READ-ONLY • Grant consent on Desktop"}
          </Text>
        </View>

        {hasActiveGrant && !inputUnlocked && (
          <Pressable style={styles.unlockBtn} onPress={handleBiometricUnlock}>
            <Text style={styles.unlockBtnText}>Unlock</Text>
          </Pressable>
        )}
        {inputUnlocked && (
          <Pressable
            style={styles.relockBtn}
            onPress={() => setBiometricAttestedAtMs(null)}
          >
            <Text style={styles.relockBtnText}>Lock</Text>
          </Pressable>
        )}
      </View>

      {stepUpError && (
        <View style={styles.errorBar}>
          <Text style={styles.error} numberOfLines={2}>
            {stepUpError}
          </Text>
        </View>
      )}

      {scrollbackTruncated && (
        <View style={styles.truncatedBar}>
          <Text style={styles.truncatedText} numberOfLines={1}>
            Showing most recent output — earlier scrollback truncated
          </Text>
        </View>
      )}

      {/* Quarantined Offline xterm.js WebView (CSP-locked, zero external scripts) */}
      <WebView<unknown>
        ref={webViewRef}
        style={styles.webview}
        originWhitelist={["about:blank"]}
        source={{ html: quarantinedHtml }}
        javaScriptEnabled
        allowFileAccess={false}
        allowUniversalAccessFromFileURLs={false}
        onMessage={handleWebViewMessage}
      />

      {/* Native Accessory Bar — strictly disabled when read-only */}
      <PtyAccessoryBar
        enabled={inputUnlocked}
        onSendSequence={(seq) => {
          sendPtyInput(decodedKey, encodeUtf8ToBase64(seq), biometricAttestedAtMs);
        }}
      />
    </View>
  );
}

const styles = StyleSheet.create({
  screen: { flex: 1, backgroundColor: colors.bg },
  header: {
    flexDirection: "row",
    alignItems: "center",
    justifyContent: "space-between",
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.xs,
    minHeight: 40,
    borderBottomWidth: 1,
    gap: spacing.sm,
  },
  headerLocked: { backgroundColor: colors.surface, borderBottomColor: colors.border },
  headerUnlocked: { backgroundColor: colors.warningBg, borderBottomColor: colors.warning },
  headerStatus: {
    flex: 1,
    flexDirection: "row",
    alignItems: "center",
    gap: spacing.xs,
  },
  statusDot: {
    width: 8,
    height: 8,
    borderRadius: 4,
  },
  dotLocked: { backgroundColor: colors.textMuted },
  dotConsentReady: { backgroundColor: colors.accent },
  dotUnlocked: { backgroundColor: colors.warning },
  headerText: {
    flex: 1,
    color: colors.text,
    fontWeight: "700",
    fontSize: 12,
  },
  unlockBtn: {
    backgroundColor: colors.warning,
    paddingHorizontal: spacing.md,
    paddingVertical: 5,
    borderRadius: radii.sm,
  },
  unlockBtnText: { color: colors.bg, fontWeight: "800", fontSize: 12 },
  relockBtn: {
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
    paddingHorizontal: spacing.md,
    paddingVertical: 5,
    borderRadius: radii.sm,
  },
  relockBtnText: { color: colors.text, fontWeight: "800", fontSize: 12 },
  errorBar: {
    backgroundColor: colors.surface,
    borderBottomWidth: 1,
    borderBottomColor: colors.danger,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.xs,
  },
  error: { color: colors.danger, fontSize: 12 },
  truncatedBar: {
    backgroundColor: colors.surfaceElevated,
    borderBottomWidth: 1,
    borderBottomColor: colors.border,
    paddingHorizontal: spacing.md,
    paddingVertical: 3,
  },
  truncatedText: { color: colors.textMuted, fontSize: 11 },
  webview: { flex: 1, backgroundColor: "#020617" },
});
