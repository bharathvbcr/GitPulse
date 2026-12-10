import { useEffect, useRef, useState } from "react";
import { StyleSheet, Text, View } from "react-native";
import { useLocalSearchParams } from "expo-router";
import { WebView } from "react-native-webview";
import { WaylodeCrypto } from "@waylode/crypto";
import { FreshnessBanner } from "@/components/FreshnessBanner";
import { PtyAccessoryBar } from "@/components/PtyAccessoryBar";
import { useControlPlane } from "@/state/ControlPlaneContext";
import { getPtyActionGate } from "@/state/freshness";
import { useNowTick } from "@/state/useNowTick";
import { colors, radii, spacing } from "@/theme/tokens";
import { Button, ScreenLayout } from "@/ui";

/**
 * Quarantined xterm-compatible terminal viewport HTML.
 * Strict CSP blocks all network/remote scripts; read-only unless parent unlocks input.
 */
const QUARANTINED_PTY_HTML = `<!doctype html>
<html>
  <head>
    <meta charset="utf-8" />
    <meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline';" />
    <style>
      html, body { margin: 0; padding: 8px; background: #020617; color: #e2e8f0; font-family: ui-monospace, Menlo, monospace; font-size: 12px; line-height: 1.4; }
      #term { white-space: pre-wrap; word-break: break-all; }
    </style>
  </head>
  <body>
    <pre id="term"></pre>
    <script>
      const term = document.getElementById('term');
      window.__waylodeAppendChunk = function(text) {
        term.textContent += text;
        window.scrollTo(0, document.body.scrollHeight);
      };
    </script>
  </body>
</html>`;

function encodeUtf8ToBase64(input: string): string {
  const g = globalThis as unknown as {
    btoa?: (s: string) => string;
    Buffer?: { from(s: string, enc: string): { toString(enc: string): string } };
  };
  if (g.Buffer) {
    return g.Buffer.from(input, "utf8").toString("base64");
  }
  if (g.btoa) {
    return g.btoa(input);
  }
  return input;
}

/**
 * Quarantined Opt-In PTY Drawer (Opus P0-7).
 *
 * Security invariants:
 * - Strictly READ-ONLY by default.
 * - Unlocking `pty_input` requires BOTH:
 *   1. An active, unexpired Desktop-granted time-boxed `PtyConsentGrant` for this session + device.
 *   2. Local hardware biometric step-up (`WaylodeCrypto.authenticateBiometricStepUp`).
 * - Auto-relocks immediately when grant expires or drawer unmounts.
 * - Accepted residual risk (Opus #23): Individual `pty.input` keystrokes sent within an
 *   active Desktop-granted time-boxed consent window + biometric step-up are authenticated
 *   by the Noise IK session and audited under `grant.audit_id`, not signed per keystroke.
 */
export default function PtyDrawerScreen() {
  const { sessionKey } = useLocalSearchParams<{ sessionKey: string }>();
  const decodedKey = sessionKey ? decodeURIComponent(sessionKey) : "";
  const { state, deviceKeys, client, sendPtyInput } = useControlPlane();

  // react-native-webview 14.0.1 declares `class WebView<P = undefined>` and types its props as
  // `WebViewProps & P`, which collapses to `never` for the default; `unknown` is the identity.
  const webViewRef = useRef<WebView<unknown>>(null);
  const [biometricAttestedAtMs, setBiometricAttestedAtMs] = useState<number | null>(null);
  const nowMs = useNowTick(true, 1000);
  const [stepUpError, setStepUpError] = useState<string | null>(null);
  const [inputError, setInputError] = useState<string | null>(null);

  const grant = state.ptyGrants[decodedKey];
  const deviceId = deviceKeys?.device_id ?? "mobile-pending";
  const isConnected = state.connectionState === "connected";
  const sessionActive = state.sessions.some((s) => s.session_key === decodedKey);

  const ptyGate = getPtyActionGate({
    connectionState: state.connectionState,
    sessionActive,
    grant,
    sessionKey: decodedKey,
    deviceId,
    biometricAttestedAtMs,
    nowMs,
  });
  const inputUnlocked = ptyGate.inputUnlocked;
  const canSendInput = inputUnlocked && isConnected;

  // Auto-relock immediately on unmount
  useEffect(() => {
    return () => {
      setBiometricAttestedAtMs(null);
    };
  }, []);

  // Auto-relock immediately on disconnect or when the session disappears from host state
  useEffect(() => {
    if (!isConnected || !sessionActive) {
      setBiometricAttestedAtMs(null);
    }
  }, [isConnected, sessionActive]);

  // Stream read-only PTY output into quarantined WebView
  useEffect(() => {
    return client.subscribePtyOutput((key, chunkB64) => {
      if (key !== decodedKey) return;
      const safeJson = JSON.stringify(chunkB64);
      webViewRef.current?.injectJavaScript?.(
        `window.__waylodeAppendChunk && window.__waylodeAppendChunk(atob(${safeJson})); true;`,
      );
    });
  }, [client, decodedKey]);

  const handleBiometricUnlock = async () => {
    if (!ptyGate.canStepUp) {
      return;
    }
    setStepUpError(null);
    const result = await WaylodeCrypto.authenticateBiometricStepUp(
      `Unlock time-boxed PTY input for ${decodedKey}`,
    );
    if (result.ok && result.attested_at_ms) {
      setBiometricAttestedAtMs(result.attested_at_ms);
    } else {
      setStepUpError(result.error_message ?? "Biometric step-up failed.");
    }
  };

  const remainingSec =
    grant && grant.expires_at_ms > nowMs
      ? Math.ceil((grant.expires_at_ms - nowMs) / 1000)
      : 0;

  return (
    <ScreenLayout scroll={false} keyboardAvoiding={false} edges={["left", "right"]}>
      <FreshnessBanner padded />

      {/* Opus P0-7 Read-Only / Consent Status Banner */}
      <View style={[styles.banner, inputUnlocked ? styles.bannerUnlocked : styles.bannerLocked]}>
        <Text style={styles.bannerTitle}>
          {!isConnected
            ? `TUNNEL ${state.connectionState.toUpperCase()} • PTY INPUT DISABLED`
            : inputUnlocked
              ? `PTY INPUT UNLOCKED (${remainingSec}s left) • AUDITED`
              : "READ-ONLY PTY STREAM (Opus P0-7)"}
        </Text>
        <Text style={styles.bannerBody}>
          {ptyGate.reason
            ? ptyGate.reason
            : inputUnlocked && grant
              ? `Audit ID: ${grant.audit_id}. Input auto-relocks on expiry, disconnect, or drawer close.`
              : `Desktop consent granted (${remainingSec}s remaining). Complete biometric step-up to unlock input.`}
        </Text>

        {ptyGate.canStepUp && (
          <Button
            variant="warning"
            fullWidth
            style={styles.actionBtn}
            label="Biometric Step-Up to Unlock Input"
            onPress={handleBiometricUnlock}
          />
        )}
        {inputUnlocked && (
          <Button
            variant="secondary"
            fullWidth
            style={styles.actionBtn}
            label="Lock Back to Read-Only"
            onPress={() => setBiometricAttestedAtMs(null)}
          />
        )}
        {stepUpError && <Text style={styles.error}>{stepUpError}</Text>}
        {inputError && (
          <View style={styles.inputErrorBanner}>
            <Text style={styles.error}>{inputError}</Text>
          </View>
        )}
      </View>

      {/* Quarantined WebView (CSP-locked, zero external scripts) */}
      <WebView<unknown>
        ref={webViewRef}
        style={styles.webview}
        originWhitelist={["about:blank"]}
        source={{ html: QUARANTINED_PTY_HTML }}
        javaScriptEnabled
        allowFileAccess={false}
        allowUniversalAccessFromFileURLs={false}
      />

      {/* Native Accessory Bar — strictly disabled when read-only, disconnected, or session inactive */}
      <PtyAccessoryBar
        enabled={canSendInput}
        onSendSequence={(seq) => {
          if (!canSendInput) return;
          try {
            sendPtyInput(decodedKey, encodeUtf8ToBase64(seq), biometricAttestedAtMs);
            setInputError(null);
          } catch (err) {
            setInputError(err instanceof Error ? err.message : String(err));
          }
        }}
      />
    </ScreenLayout>
  );
}

const styles = StyleSheet.create({
  banner: {
    padding: spacing.md,
    borderBottomWidth: 1,
  },
  bannerLocked: { backgroundColor: colors.surface, borderBottomColor: colors.border },
  bannerUnlocked: { backgroundColor: colors.warningBg, borderBottomColor: colors.warning },
  bannerTitle: { color: colors.text, fontWeight: "800", fontSize: 12 },
  bannerBody: { color: colors.textMuted, fontSize: 12, marginTop: 4, lineHeight: 17 },
  actionBtn: { marginTop: spacing.sm },
  error: { color: colors.dangerText, fontSize: 12, marginTop: spacing.xs },
  inputErrorBanner: {
    marginTop: spacing.sm,
    backgroundColor: colors.dangerBg,
    borderWidth: 1,
    borderColor: colors.danger,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.sm,
    paddingBottom: spacing.xs,
  },
  webview: { flex: 1, backgroundColor: "#020617" },
});
