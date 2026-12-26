// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { useCallback, useEffect, useRef, useState } from "react";
import { AppState, Pressable, StyleSheet, Text, View } from "react-native";
import { useLocalSearchParams } from "expo-router";
import { WebView } from "react-native-webview";
import { WaylodeCrypto } from "@waylode/crypto";
import { isPtyInputUnlocked } from "@/client/ControlPlaneClient";
import { PtyAccessoryBar } from "@/components/PtyAccessoryBar";
import { PtyTextBuffer } from "@/state/ptyTextBuffer";
import { useControlPlane } from "@/state/ControlPlaneContext";
import { colors, radii, spacing } from "@/theme/tokens";

/** Redraw at most this often: a build log can arrive thousands of chunks a second. */
const REDRAW_MS = 100;

/**
 * Quarantined text viewport HTML. `PtyTextBuffer` turns the stream into text;
 * the page only shows it. Strict CSP blocks all network/remote scripts.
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
      window.__waylodeSetText = function(text) {
        const atEnd = window.innerHeight + window.scrollY >= document.body.scrollHeight - 24;
        term.textContent = text;
        if (atEnd) window.scrollTo(0, document.body.scrollHeight);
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
 * - Auto-relocks when the grant expires, the drawer unmounts or the app leaves the front.
 * - Accepted residual risk (Opus #23): Individual `pty.input` keystrokes sent within an
 *   active Desktop-granted time-boxed consent window + biometric step-up are authenticated
 *   by the Noise IK session and audited under `grant.consent_grant_id`, not signed per keystroke.
 */
export default function PtyDrawerScreen() {
  const { sessionKey } = useLocalSearchParams<{ sessionKey: string }>();
  const decodedKey = sessionKey ? decodeURIComponent(sessionKey) : "";
  const { state, deviceKeys, client, sendPtyInput } = useControlPlane();

  // react-native-webview 14.0.1 declares `class WebView<P = undefined>` and types its props as
  // `WebViewProps & P`, which collapses to `never` for the default; `unknown` is the identity.
  const webViewRef = useRef<WebView<unknown>>(null);
  const [biometricAttestedAtMs, setBiometricAttestedAtMs] = useState<number | null>(null);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [stepUpError, setStepUpError] = useState<string | null>(null);
  const [sendError, setSendError] = useState<string | null>(null);

  const grant = state.ptyGrants[decodedKey];
  const deviceId = deviceKeys?.device_id ?? "mobile-pending";

  const inputUnlocked = isPtyInputUnlocked({
    grant,
    sessionKey: decodedKey,
    deviceId,
    biometricAttestedAtMs,
    grantSeenAtMs: grant && state.ptyGrantSeenAtMs[grant.consent_grant_id],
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

  // A phone handed over or picked up again must prove itself again.
  useEffect(() => {
    const subscription = AppState.addEventListener("change", (next) => {
      if (next === "background") setBiometricAttestedAtMs(null);
    });
    return () => subscription.remove();
  }, []);

  const bufferRef = useRef(new PtyTextBuffer());
  const redraw = useCallback(() => {
    const text = JSON.stringify(bufferRef.current.text());
    webViewRef.current?.injectJavaScript?.(
      `window.__waylodeSetText && window.__waylodeSetText(${text}); true;`,
    );
  }, []);

  // Stream read-only PTY output into quarantined WebView
  useEffect(() => {
    if (!client) return;
    bufferRef.current = new PtyTextBuffer();
    let timer: ReturnType<typeof setTimeout> | null = null;
    const unsubscribe = client.subscribePtyOutput((chunk) => {
      if (chunk.sessionKey !== decodedKey) return;
      if (chunk.gap) bufferRef.current.markGap();
      bufferRef.current.push(chunk.dataB64);
      timer ??= setTimeout(() => {
        timer = null;
        redraw();
      }, REDRAW_MS);
    });
    return () => {
      unsubscribe();
      if (timer !== null) clearTimeout(timer);
    };
  }, [client, decodedKey, redraw]);

  const send = (bytes: string) => {
    try {
      sendPtyInput(decodedKey, encodeUtf8ToBase64(bytes), biometricAttestedAtMs);
      setSendError(null);
    } catch (e) {
      setSendError(e instanceof Error ? e.message : String(e));
    }
  };

  const handleBiometricUnlock = async () => {
    setStepUpError(null);
    try {
      const result = await WaylodeCrypto.authenticateBiometricStepUp(
        `Unlock time-boxed PTY input for ${decodedKey}`,
      );
      if (result.ok && result.attested_at_ms) {
        setBiometricAttestedAtMs(result.attested_at_ms);
      } else {
        setStepUpError(result.error_message ?? "Biometric step-up failed.");
      }
    } catch (e) {
      setStepUpError(e instanceof Error ? e.message : String(e));
    }
  };

  const remainingSec =
    grant && grant.expires_at_ms > nowMs
      ? Math.ceil((grant.expires_at_ms - nowMs) / 1000)
      : 0;

  return (
    <View style={styles.screen}>
      {/* Opus P0-7 Read-Only / Consent Status Banner */}
      <View style={[styles.banner, inputUnlocked ? styles.bannerUnlocked : styles.bannerLocked]}>
        <Text style={styles.bannerTitle}>
          {inputUnlocked
            ? `PTY INPUT UNLOCKED (${remainingSec}s left) • AUDITED`
            : "READ-ONLY PTY STREAM (Opus P0-7)"}
        </Text>
        <Text style={styles.bannerBody}>
          {!grant || remainingSec <= 0
            ? "Desktop has not granted active time-boxed `pty.input` consent for this session. Grant consent from Waylode Desktop first."
            : inputUnlocked
              ? `Audit ID: ${grant.consent_grant_id}. Input auto-relocks on expiry or drawer close.`
              : `Desktop consent granted (${remainingSec}s remaining). Complete biometric step-up to unlock input.`}
        </Text>

        {grant && remainingSec > 0 && !inputUnlocked && (
          <Pressable style={styles.unlockBtn} onPress={handleBiometricUnlock}>
            <Text style={styles.unlockBtnText}>Biometric Step-Up to Unlock Input</Text>
          </Pressable>
        )}
        {inputUnlocked && (
          <Pressable
            style={styles.relockBtn}
            onPress={() => setBiometricAttestedAtMs(null)}
          >
            <Text style={styles.unlockBtnText}>Lock Back to Read-Only</Text>
          </Pressable>
        )}
        {stepUpError && <Text style={styles.error}>{stepUpError}</Text>}
        {sendError && <Text style={styles.error}>{sendError}</Text>}
      </View>

      {/* Quarantined WebView (CSP-locked, zero external scripts) */}
      <WebView<unknown>
        ref={webViewRef}
        style={styles.webview}
        originWhitelist={["about:blank"]}
        source={{ html: QUARANTINED_PTY_HTML }}
        javaScriptEnabled
        onLoadEnd={redraw}
        allowFileAccess={false}
        allowUniversalAccessFromFileURLs={false}
      />

      {/* Native Accessory Bar — strictly disabled when read-only */}
      <PtyAccessoryBar
        enabled={inputUnlocked}
        onSendSequence={send}
      />
    </View>
  );
}

const styles = StyleSheet.create({
  screen: { flex: 1, backgroundColor: colors.bg },
  banner: {
    padding: spacing.md,
    borderBottomWidth: 1,
  },
  bannerLocked: { backgroundColor: colors.surface, borderBottomColor: colors.border },
  bannerUnlocked: { backgroundColor: colors.warningBg, borderBottomColor: colors.warning },
  bannerTitle: { color: colors.text, fontWeight: "800", fontSize: 12 },
  bannerBody: { color: colors.textMuted, fontSize: 12, marginTop: 4, lineHeight: 17 },
  unlockBtn: {
    marginTop: spacing.sm,
    backgroundColor: colors.warning,
    paddingVertical: spacing.sm,
    borderRadius: radii.sm,
    alignItems: "center",
  },
  relockBtn: {
    marginTop: spacing.sm,
    backgroundColor: colors.surfaceElevated,
    paddingVertical: spacing.sm,
    borderRadius: radii.sm,
    alignItems: "center",
  },
  unlockBtnText: { color: colors.bg, fontWeight: "800", fontSize: 13 },
  error: { color: colors.danger, fontSize: 12, marginTop: spacing.xs },
  webview: { flex: 1, backgroundColor: "#020617" },
});
