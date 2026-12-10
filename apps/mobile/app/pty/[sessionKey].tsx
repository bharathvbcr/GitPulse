import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Pressable, StyleSheet, Text, TextInput, View } from "react-native";
import { useLocalSearchParams } from "expo-router";
import { WebView, type WebViewMessageEvent } from "react-native-webview";
import { WaylodeCrypto } from "@waylode/crypto";
import { isPtyInputUnlocked } from "@/client/ControlPlaneClient";
import { applyCtrlModifier, PtyAccessoryBar } from "@/components/PtyAccessoryBar";
import {
  buildQuarantinedPtyHtml,
  parsePtyWebViewMessage,
} from "@/pty/xtermWebViewHtml";
import { useControlPlane } from "@/state/ControlPlaneContext";
import { colors, radii, spacing } from "@/theme/tokens";

const MAX_PENDING_WEBVIEW_CHUNKS = 512;

function encodeUtf8ToBase64(input: string): string {
  const g = globalThis as unknown as {
    btoa?: (s: string) => string;
    Buffer?: { from(s: string, enc: string): { toString(enc: string): string } };
  };
  if (g.Buffer) {
    return g.Buffer.from(input, "utf8").toString("base64");
  }
  if (g.btoa) {
    const bytes = new TextEncoder().encode(input);
    let binary = "";
    for (let i = 0; i < bytes.length; i += 1) {
      binary += String.fromCharCode(bytes[i]!);
    }
    return g.btoa(binary);
  }
  return input;
}

function formatRemainingDuration(remainingSec: number): string {
  if (remainingSec <= 0) return "0s";
  const mins = Math.floor(remainingSec / 60);
  const secs = remainingSec % 60;
  if (mins > 0) {
    return `${mins}m ${secs}s`;
  }
  return `${secs}s`;
}

/**
 * Quarantined Opt-In PTY Drawer (Opus P0-7).
 *
 * Security invariants:
 * - Strictly READ-ONLY by default.
 * - Bundled offline `@xterm/xterm` runs inside a strict CSP-locked WebView
 *   (`default-src 'none'`, `originWhitelist={["about:blank"]}`, `allowFileAccess={false}`).
 * - Unlocking `pty_input` requires BOTH:
 *   1. An active, unexpired Desktop-granted time-boxed `PtyConsentGrant` for this session + device.
 *   2. One hardware P-256 biometric step-up handshake (`pty_input_unlock`) bound to `(session_key, grant.audit_id)`.
 * - Auto-relocks and clears the native command composer immediately when the grant expires, revokes, or drawer unmounts.
 */
export default function PtyDrawerScreen() {
  const { sessionKey } = useLocalSearchParams<{ sessionKey: string }>();
  const decodedKey = sessionKey ? decodeURIComponent(sessionKey) : "";
  const {
    state,
    deviceKeys,
    client,
    attachPty,
    detachPty,
    resizePty,
    unlockPtyInput,
    sendPtyInput,
  } = useControlPlane();

  // react-native-webview 14.0.1 declares `class WebView<P = undefined>` and types its props as
  // `WebViewProps & P`, which collapses to `never` for the default; `unknown` is the identity.
  const webViewRef = useRef<WebView<unknown>>(null);
  const webViewReadyRef = useRef(false);
  const pendingChunksRef = useRef<string[]>([]);

  const [biometricAttestedAtMs, setBiometricAttestedAtMs] = useState<number | null>(null);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [stepUpError, setStepUpError] = useState<string | null>(null);
  const [commandText, setCommandText] = useState("");
  const [ctrlArmed, setCtrlArmed] = useState(false);

  const quarantinedHtml = useMemo(() => buildQuarantinedPtyHtml(), []);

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

  // Auto-clear composer draft and disarm Ctrl immediately when locked or expired
  useEffect(() => {
    if (!inputUnlocked) {
      setCommandText("");
      setCtrlArmed(false);
    }
  }, [inputUnlocked]);

  const writeChunkToWebView = useCallback((chunkB64: string) => {
    const safeJson = JSON.stringify(chunkB64);
    webViewRef.current?.injectJavaScript?.(
      `window.__waylodeWriteBase64 && window.__waylodeWriteBase64(${safeJson}); true;`,
    );
  }, []);

  const enqueueOrWriteChunk = useCallback(
    (chunkB64: string) => {
      if (!webViewReadyRef.current) {
        const queue = pendingChunksRef.current;
        if (queue.length >= MAX_PENDING_WEBVIEW_CHUNKS) {
          queue.shift();
        }
        queue.push(chunkB64);
        return;
      }
      writeChunkToWebView(chunkB64);
    },
    [writeChunkToWebView],
  );

  // Stream read-only PTY output into quarantined xterm.js WebView (buffering until ready)
  useEffect(() => {
    webViewReadyRef.current = false;
    pendingChunksRef.current = [...client.getBufferedPtyOutput(decodedKey)];

    const unsubOutput = client.subscribePtyOutput((key, chunkB64) => {
      if (key !== decodedKey) return;
      enqueueOrWriteChunk(chunkB64);
    });

    const unsubReset = client.subscribePtyReset((key) => {
      if (key !== decodedKey) return;
      pendingChunksRef.current = [];
      if (webViewReadyRef.current) {
        webViewRef.current?.injectJavaScript?.(
          "window.__waylodeReset && window.__waylodeReset(); true;",
        );
      }
    });

    return () => {
      unsubOutput();
      unsubReset();
      webViewReadyRef.current = false;
      pendingChunksRef.current = [];
      if (decodedKey) {
        detachPty(decodedKey);
      }
    };
  }, [client, decodedKey, detachPty, enqueueOrWriteChunk]);

  const handleWebViewMessage = useCallback(
    (event: WebViewMessageEvent) => {
      const msg = parsePtyWebViewMessage(event.nativeEvent.data);
      if (!msg || !decodedKey) return;

      if (msg.type === "ready") {
        webViewReadyRef.current = true;
        const buffered = pendingChunksRef.current;
        pendingChunksRef.current = [];
        for (const chunkB64 of buffered) {
          writeChunkToWebView(chunkB64);
        }
        attachPty(decodedKey, msg.rows, msg.cols);
      } else if (msg.type === "resize") {
        resizePty(decodedKey, msg.rows, msg.cols);
      }
    },
    [attachPty, decodedKey, resizePty, writeChunkToWebView],
  );

  const handleBiometricUnlock = async () => {
    setStepUpError(null);
    if (!grant) {
      setStepUpError("No active Desktop consent grant for this session.");
      return;
    }

    try {
      const toolInputJson = JSON.stringify({
        consent_grant_id: grant.audit_id,
        session_key: decodedKey,
      });
      const expectedHash = await WaylodeCrypto.hashCanonical(
        "pty_input_unlock",
        toolInputJson,
        "",
      );
      const outcome = await WaylodeCrypto.presentApprovalSheet({
        host_id: grant.host_id,
        ticket_id: grant.audit_id,
        tool_name: "pty_input_unlock",
        tool_input_json: toolInputJson,
        cwd: "",
        expected_input_sha256: expectedHash,
        repo_label: decodedKey,
        harness_label: "pty",
        expires_at: Math.floor(grant.expires_at_ms / 1000),
      });
      if (outcome.status === "signed" && outcome.signed_decision) {
        unlockPtyInput(decodedKey, grant.audit_id, outcome.signed_decision);
        setBiometricAttestedAtMs(Date.now());
      } else {
        setStepUpError(outcome.error_message ?? `Biometric step-up ${outcome.status}.`);
      }
    } catch (err) {
      setStepUpError(err instanceof Error ? err.message : "Biometric step-up failed.");
    }
  };

  const transmitBytes = useCallback(
    (raw: string) => {
      if (!inputUnlocked || raw.length === 0) return;
      sendPtyInput(decodedKey, encodeUtf8ToBase64(raw), biometricAttestedAtMs);
    },
    [biometricAttestedAtMs, decodedKey, inputUnlocked, sendPtyInput],
  );

  const handleCommandChangeText = (next: string) => {
    if (ctrlArmed && next.length > commandText.length) {
      const added = next.slice(commandText.length);
      if (added.length === 1) {
        const ctrlByte = applyCtrlModifier(added);
        if (ctrlByte !== null) {
          setCtrlArmed(false);
          transmitBytes(ctrlByte);
          return;
        }
      }
      setCtrlArmed(false);
    }
    setCommandText(next);
  };

  const handleSubmitCommand = () => {
    if (!inputUnlocked) return;
    const payload = commandText.length > 0 ? `${commandText}\r` : "\r";
    setCommandText("");
    setCtrlArmed(false);
    transmitBytes(payload);
  };

  const remainingSec =
    grant && grant.expires_at_ms > nowMs
      ? Math.ceil((grant.expires_at_ms - nowMs) / 1000)
      : 0;

  return (
    <View style={styles.screen}>
      {/* Opus P0-7 Read-Only / Unlocked Consent Status Banner */}
      <View style={[styles.banner, inputUnlocked ? styles.bannerUnlocked : styles.bannerLocked]}>
        <View style={styles.bannerHeaderRow}>
          <View style={styles.bannerCopy}>
            <Text style={styles.bannerTitle} numberOfLines={1}>
              {inputUnlocked
                ? `PTY INPUT UNLOCKED (${formatRemainingDuration(remainingSec)} left)`
                : "READ-ONLY PTY STREAM (Opus P0-7)"}
            </Text>
            <Text style={styles.bannerBody} numberOfLines={2}>
              {!grant || remainingSec <= 0
                ? "Desktop has not granted active time-boxed `pty.input` consent for this session. Grant consent from Waylode Desktop first."
                : inputUnlocked
                  ? `Audit ID: ${grant.audit_id} • Auto-relocks on expiry`
                  : `Desktop consent granted (${formatRemainingDuration(remainingSec)} left). Complete biometric step-up to unlock input.`}
            </Text>
          </View>

          {inputUnlocked && (
            <Pressable
              accessibilityRole="button"
              style={styles.relockBtn}
              onPress={() => setBiometricAttestedAtMs(null)}
            >
              <Text style={styles.relockBtnText}>Lock</Text>
            </Pressable>
          )}
        </View>

        {grant && remainingSec > 0 && !inputUnlocked && (
          <Pressable
            accessibilityRole="button"
            style={styles.unlockBtn}
            onPress={handleBiometricUnlock}
          >
            <Text style={styles.unlockBtnText}>Biometric Step-Up to Unlock Input</Text>
          </Pressable>
        )}
        {stepUpError && <Text style={styles.error}>{stepUpError}</Text>}
      </View>

      {/* Quarantined Offline xterm.js WebView (CSP-locked, zero external requests) */}
      <WebView<unknown>
        ref={webViewRef}
        style={styles.webview}
        originWhitelist={["about:blank"]}
        source={{ html: quarantinedHtml }}
        onMessage={handleWebViewMessage}
        javaScriptEnabled
        allowFileAccess={false}
        allowUniversalAccessFromFileURLs={false}
      />

      {/* Bottom Docked Controls */}
      <View style={styles.bottomDock}>
        {/* Native TextInput Composer — rendered ONLY when inputUnlocked is true */}
        {inputUnlocked && (
          <View style={styles.composerRow}>
            <TextInput
              style={styles.composerInput}
              value={commandText}
              onChangeText={handleCommandChangeText}
              onSubmitEditing={handleSubmitCommand}
              placeholder={ctrlArmed ? "Ctrl armed — press key..." : "Type command..."}
              placeholderTextColor="#87929a"
              autoCapitalize="none"
              autoCorrect={false}
              spellCheck={false}
              returnKeyType="send"
              blurOnSubmit={false}
            />
            <Pressable
              accessibilityRole="button"
              style={styles.enterBtn}
              onPress={handleSubmitCommand}
            >
              <Text style={styles.enterBtnText}>Enter</Text>
            </Pressable>
          </View>
        )}

        {/* Native Accessory Bar — strictly disabled when read-only */}
        <PtyAccessoryBar
          enabled={inputUnlocked}
          ctrlArmed={ctrlArmed}
          onCtrlArmedChange={setCtrlArmed}
          onSendSequence={(seq) => {
            transmitBytes(seq);
          }}
        />
      </View>
    </View>
  );
}

const styles = StyleSheet.create({
  screen: { flex: 1, backgroundColor: "#081425" },
  banner: {
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm,
    borderBottomWidth: 1,
  },
  bannerLocked: { backgroundColor: "#111c2d", borderBottomColor: "#3e484f" },
  bannerUnlocked: {
    backgroundColor: "rgba(245, 158, 11, 0.12)",
    borderBottomColor: "rgba(245, 158, 11, 0.4)",
  },
  bannerHeaderRow: {
    flexDirection: "row",
    alignItems: "center",
    justifyContent: "space-between",
    gap: spacing.sm,
  },
  bannerCopy: {
    flex: 1,
    minWidth: 0,
  },
  bannerTitle: { color: "#d8e3fb", fontWeight: "700", fontSize: 12 },
  bannerBody: { color: "#bdc8d1", fontSize: 12, marginTop: 2, lineHeight: 16 },
  unlockBtn: {
    marginTop: spacing.sm,
    backgroundColor: colors.warning,
    paddingVertical: spacing.sm,
    borderRadius: radii.sm,
    alignItems: "center",
  },
  unlockBtnText: { color: "#081425", fontWeight: "800", fontSize: 13 },
  relockBtn: {
    backgroundColor: "#1f2a3c",
    borderWidth: 1,
    borderColor: "#3e484f",
    paddingHorizontal: spacing.md,
    paddingVertical: 6,
    borderRadius: radii.sm,
    alignItems: "center",
  },
  relockBtnText: { color: "#d8e3fb", fontWeight: "600", fontSize: 12 },
  error: { color: colors.danger, fontSize: 12, marginTop: spacing.xs },
  webview: { flex: 1, backgroundColor: "#040e1f" },
  bottomDock: {
    backgroundColor: "#111c2d",
    borderTopWidth: 1,
    borderTopColor: "#3e484f",
  },
  composerRow: {
    flexDirection: "row",
    alignItems: "center",
    gap: spacing.sm,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm,
    borderBottomWidth: 1,
    borderBottomColor: "#3e484f",
  },
  composerInput: {
    flex: 1,
    backgroundColor: "#040e1f",
    borderWidth: 1,
    borderColor: "#3e484f",
    borderRadius: radii.sm,
    paddingHorizontal: spacing.sm,
    paddingVertical: 8,
    color: "#d8e3fb",
    fontFamily: "Courier",
    fontSize: 13,
  },
  enterBtn: {
    backgroundColor: colors.accent,
    paddingHorizontal: spacing.md,
    paddingVertical: 8,
    borderRadius: radii.sm,
    alignItems: "center",
    justifyContent: "center",
  },
  enterBtnText: {
    color: "#00354a",
    fontWeight: "700",
    fontSize: 12,
  },
});
