import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  KeyboardAvoidingView,
  Platform,
  Pressable,
  StyleSheet,
  Text,
  TextInput,
  View,
} from "react-native";
import { useLocalSearchParams } from "expo-router";
import { WaylodeCrypto } from "@waylode/crypto";
import { isPtyInputUnlocked } from "@/client/ControlPlaneClient";
import { NativeTerminalView } from "@/components/NativeTerminalView";
import { applyCtrlModifier, PtyAccessoryBar } from "@/components/PtyAccessoryBar";
import { useControlPlane } from "@/state/ControlPlaneContext";
import {
  DEFAULT_TERMINAL_COLS,
  DEFAULT_TERMINAL_ROWS,
  Vt100SessionController,
  type Vt100CombinedSnapshot,
} from "@/terminal/vt100Bridge";
import { radii, spacing } from "@/theme/tokens";

const MONO_FONT = Platform.select({
  ios: "Menlo",
  android: "monospace",
  default: "monospace",
});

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

function formatRemainingDuration(remainingSec: number): string {
  if (remainingSec <= 0) return "0s";
  if (remainingSec >= 60) {
    const mins = Math.ceil(remainingSec / 60);
    return `${mins}m`;
  }
  return `${remainingSec}s`;
}

/**
 * Native VT100 PTY Terminal Screen (Opus P0-7).
 *
 * Security invariants:
 * - Strictly READ-ONLY by default.
 * - Unlocking `pty_input` requires BOTH:
 *   1. An active, unexpired Desktop-granted time-boxed `PtyConsentGrant` for this session + device.
 *   2. One hardware P-256 signed `PtyInputUnlock` / biometric step-up per consent grant window.
 * - Auto-relocks immediately when grant expires or drawer unmounts.
 * - Subsequent keystrokes within the active window are authenticated by Noise IK and audited
 *   under `grant.audit_id` on the host.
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

  const controllerRef = useRef<Vt100SessionController | null>(null);
  const [snapshot, setSnapshot] = useState<Vt100CombinedSnapshot>({
    rows: DEFAULT_TERMINAL_ROWS,
    cols: DEFAULT_TERMINAL_COLS,
    scrollbackLen: 0,
    alternateScreen: false,
    cursor: { row: 0, col: 0, visible: true },
    scrollbackRows: [],
    visibleRows: [],
  });

  const [biometricAttestedAtMs, setBiometricAttestedAtMs] = useState<number | null>(null);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [stepUpError, setStepUpError] = useState<string | null>(null);
  const [ctrlArmed, setCtrlArmed] = useState(false);
  const [inputText, setInputText] = useState("");

  const session = useMemo(
    () => state.sessions.find((s) => s.session_key === decodedKey),
    [state.sessions, decodedKey],
  );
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
      setCtrlArmed(false);
    };
  }, []);

  // Reset Ctrl armed state whenever input returns to read-only
  useEffect(() => {
    if (!inputUnlocked) {
      setCtrlArmed(false);
    }
  }, [inputUnlocked]);

  // Mount native Rust VT100 session, attach to host PTY stream, and wire output subscription
  useEffect(() => {
    if (!decodedKey) return;
    const controller = new Vt100SessionController({
      rows: DEFAULT_TERMINAL_ROWS,
      cols: DEFAULT_TERMINAL_COLS,
    });
    controllerRef.current = controller;

    const unsubSnapshot = controller.subscribe((next) => {
      setSnapshot(next);
    });
    const unsubOutput = client.subscribePtyOutput((key, chunkB64) => {
      if (key !== decodedKey) return;
      controller.feedBase64(chunkB64);
    });

    void controller.start();
    attachPty(decodedKey, DEFAULT_TERMINAL_ROWS, DEFAULT_TERMINAL_COLS);

    return () => {
      unsubOutput();
      unsubSnapshot();
      detachPty(decodedKey);
      controllerRef.current = null;
      void controller.dispose();
    };
  }, [client, decodedKey, attachPty, detachPty]);

  const handleTerminalResize = useCallback(
    (rows: number, cols: number) => {
      if (!decodedKey) return;
      void controllerRef.current?.resize(rows, cols);
      resizePty(decodedKey, rows, cols);
    },
    [decodedKey, resizePty],
  );

  const sendBytes = useCallback(
    (bytes: string) => {
      if (!inputUnlocked || !decodedKey || !bytes) return;
      sendPtyInput(decodedKey, encodeUtf8ToBase64(bytes), biometricAttestedAtMs);
    },
    [inputUnlocked, decodedKey, sendPtyInput, biometricAttestedAtMs],
  );

  const handleBiometricUnlock = useCallback(async () => {
    if (!grant) return;
    setStepUpError(null);

    try {
      if (typeof WaylodeCrypto.signPtyUnlock === "function") {
        const signedUnlock = await WaylodeCrypto.signPtyUnlock({
          host_id: grant.host_id,
          session_key: decodedKey,
          consent_grant_id: grant.audit_id,
          expires_at: Math.floor(grant.expires_at_ms / 1000),
        });
        unlockPtyInput(decodedKey, grant.audit_id, signedUnlock);
        setBiometricAttestedAtMs(Date.now());
        return;
      }

      const result = await WaylodeCrypto.authenticateBiometricStepUp(
        `Unlock time-boxed PTY input for ${decodedKey}`,
      );
      if (result.ok && result.attested_at_ms) {
        setBiometricAttestedAtMs(result.attested_at_ms);
      } else {
        setStepUpError(result.error_message ?? "Biometric step-up failed.");
      }
    } catch (err) {
      setStepUpError(err instanceof Error ? err.message : "PTY unlock step-up failed.");
    }
  }, [grant, decodedKey, unlockPtyInput]);

  const handleInputChange = useCallback(
    (nextValue: string) => {
      if (!inputUnlocked) return;
      if (ctrlArmed && nextValue.length > inputText.length) {
        const added = nextValue.slice(inputText.length);
        const firstChar = added[0] ?? "";
        const ctrlSeq = applyCtrlModifier(firstChar);
        if (ctrlSeq !== null) {
          setCtrlArmed(false);
          sendBytes(ctrlSeq);
          setInputText(inputText);
          return;
        }
      }
      setInputText(nextValue);
    },
    [inputUnlocked, ctrlArmed, inputText, sendBytes],
  );

  const handleSubmitLine = useCallback(() => {
    if (!inputUnlocked) return;
    const payload = inputText.length > 0 ? `${inputText}\r` : "\r";
    sendBytes(payload);
    setInputText("");
    if (ctrlArmed) {
      setCtrlArmed(false);
    }
  }, [inputUnlocked, inputText, ctrlArmed, sendBytes]);

  const remainingSec =
    grant && grant.expires_at_ms > nowMs
      ? Math.ceil((grant.expires_at_ms - nowMs) / 1000)
      : 0;
  const hasActiveConsent = Boolean(grant && remainingSec > 0);
  const headerTitle = session?.title || decodedKey || "Terminal Session";

  return (
    <KeyboardAvoidingView
      style={styles.screen}
      behavior={Platform.OS === "ios" ? "padding" : undefined}
    >
      {/* Compact Stitch-aligned Header */}
      <View style={styles.header}>
        <View style={styles.headerLeft}>
          <Text style={styles.terminalGlyph}>&gt;_</Text>
          <View style={styles.headerTitleWrap}>
            <Text style={styles.headerTitle} numberOfLines={1}>
              {headerTitle}
            </Text>
            {session?.branch ? (
              <Text style={styles.headerSubtitle} numberOfLines={1}>
                {session.repo_label} · {session.branch}
              </Text>
            ) : null}
          </View>
        </View>

        <View style={styles.headerRight}>
          {inputUnlocked ? (
            <>
              <View style={styles.statusPillUnlocked}>
                <View style={styles.statusDotUnlocked} />
                <Text style={styles.statusPillUnlockedText}>
                  Unlocked · {formatRemainingDuration(remainingSec)}
                </Text>
              </View>
              <Pressable
                style={styles.lockBtn}
                onPress={() => setBiometricAttestedAtMs(null)}
                accessibilityRole="button"
                accessibilityLabel="Lock terminal back to read-only"
              >
                <Text style={styles.lockBtnText}>Lock</Text>
              </Pressable>
            </>
          ) : (
            <>
              <View style={styles.statusPillLocked}>
                <View style={styles.statusDotLocked} />
                <Text style={styles.statusPillLockedText}>
                  {hasActiveConsent
                    ? `Consent · ${formatRemainingDuration(remainingSec)}`
                    : "Read-Only"}
                </Text>
              </View>
              {hasActiveConsent ? (
                <Pressable
                  style={styles.unlockBtn}
                  onPress={handleBiometricUnlock}
                  accessibilityRole="button"
                  accessibilityLabel="Biometric step-up to unlock PTY input"
                >
                  <Text style={styles.unlockBtnText}>Unlock</Text>
                </Pressable>
              ) : null}
            </>
          )}
        </View>
      </View>

      {stepUpError ? (
        <View style={styles.errorBanner}>
          <Text style={styles.errorText}>{stepUpError}</Text>
        </View>
      ) : null}

      {/* Native Virtualized VT100 Terminal Surface (replaces WebView) */}
      <NativeTerminalView snapshot={snapshot} onResize={handleTerminalResize} />

      {/* Footer: Native TextInput bar + 9-key tactile PtyAccessoryBar */}
      <View style={styles.footer}>
        <View style={[styles.inputRow, !inputUnlocked && styles.inputRowDisabled]}>
          <TextInput
            style={styles.textInput}
            value={inputText}
            onChangeText={handleInputChange}
            onSubmitEditing={handleSubmitLine}
            editable={inputUnlocked}
            placeholder={
              inputUnlocked
                ? ctrlArmed
                  ? "Ctrl armed — tap a key..."
                  : "Send to terminal..."
                : hasActiveConsent
                  ? "Tap Unlock for biometric step-up..."
                  : "Read-only — grant pty.input consent on Desktop"
            }
            placeholderTextColor="#64748b"
            autoCapitalize="none"
            autoCorrect={false}
            spellCheck={false}
            returnKeyType="send"
            blurOnSubmit={false}
          />
          <Pressable
            style={[styles.sendBtn, !inputUnlocked && styles.sendBtnDisabled]}
            disabled={!inputUnlocked}
            onPress={handleSubmitLine}
            accessibilityRole="button"
            accessibilityLabel="Send input line to terminal"
          >
            <Text style={styles.sendBtnText}>↵</Text>
          </Pressable>
        </View>

        <PtyAccessoryBar
          enabled={inputUnlocked}
          ctrlArmed={ctrlArmed}
          onCtrlArmedChange={setCtrlArmed}
          onSendSequence={sendBytes}
        />
      </View>
    </KeyboardAvoidingView>
  );
}

const styles = StyleSheet.create({
  screen: {
    flex: 1,
    backgroundColor: "#081425",
  },
  header: {
    flexDirection: "row",
    alignItems: "center",
    justifyContent: "space-between",
    paddingHorizontal: spacing.md,
    paddingVertical: 10,
    backgroundColor: "#111c2d",
    borderBottomWidth: 1,
    borderBottomColor: "rgba(62, 72, 79, 0.45)",
    gap: spacing.sm,
  },
  headerLeft: {
    flex: 1,
    flexDirection: "row",
    alignItems: "center",
    gap: 8,
    minWidth: 0,
  },
  terminalGlyph: {
    color: "#8ed5ff",
    fontFamily: MONO_FONT,
    fontSize: 14,
    fontWeight: "800",
  },
  headerTitleWrap: {
    flex: 1,
    minWidth: 0,
  },
  headerTitle: {
    color: "#d9e3fd",
    fontSize: 13,
    fontWeight: "700",
  },
  headerSubtitle: {
    color: "#94a3b8",
    fontSize: 11,
    marginTop: 1,
  },
  headerRight: {
    flexDirection: "row",
    alignItems: "center",
    gap: 6,
  },
  statusPillUnlocked: {
    flexDirection: "row",
    alignItems: "center",
    gap: 5,
    paddingHorizontal: 10,
    paddingVertical: 4,
    borderRadius: radii.pill,
    backgroundColor: "rgba(255, 185, 95, 0.14)",
    borderWidth: 1,
    borderColor: "rgba(255, 185, 95, 0.45)",
  },
  statusDotUnlocked: {
    width: 6,
    height: 6,
    borderRadius: 3,
    backgroundColor: "#ffb95f",
  },
  statusPillUnlockedText: {
    color: "#ffb95f",
    fontSize: 11,
    fontWeight: "700",
  },
  statusPillLocked: {
    flexDirection: "row",
    alignItems: "center",
    gap: 5,
    paddingHorizontal: 10,
    paddingVertical: 4,
    borderRadius: radii.pill,
    backgroundColor: "rgba(148, 163, 184, 0.12)",
    borderWidth: 1,
    borderColor: "rgba(148, 163, 184, 0.25)",
  },
  statusDotLocked: {
    width: 6,
    height: 6,
    borderRadius: 3,
    backgroundColor: "#94a3b8",
  },
  statusPillLockedText: {
    color: "#cbd5e1",
    fontSize: 11,
    fontWeight: "600",
  },
  lockBtn: {
    paddingHorizontal: 10,
    paddingVertical: 5,
    borderRadius: radii.sm,
    backgroundColor: "#152031",
    borderWidth: 1,
    borderColor: "rgba(62, 72, 79, 0.65)",
  },
  lockBtnText: {
    color: "#d9e3fd",
    fontSize: 11,
    fontWeight: "700",
  },
  unlockBtn: {
    paddingHorizontal: 10,
    paddingVertical: 5,
    borderRadius: radii.sm,
    backgroundColor: "#ffb95f",
  },
  unlockBtnText: {
    color: "#040e1f",
    fontSize: 11,
    fontWeight: "800",
  },
  errorBanner: {
    backgroundColor: "rgba(239, 68, 68, 0.15)",
    borderBottomWidth: 1,
    borderBottomColor: "rgba(239, 68, 68, 0.4)",
    paddingHorizontal: spacing.md,
    paddingVertical: 6,
  },
  errorText: {
    color: "#fca5a5",
    fontSize: 11,
    fontWeight: "600",
  },
  footer: {
    backgroundColor: "#111c2d",
    borderTopWidth: 1,
    borderTopColor: "rgba(62, 72, 79, 0.5)",
  },
  inputRow: {
    flexDirection: "row",
    alignItems: "center",
    paddingHorizontal: spacing.sm,
    paddingTop: spacing.sm,
    paddingBottom: 4,
    gap: 8,
  },
  inputRowDisabled: {
    opacity: 0.55,
  },
  textInput: {
    flex: 1,
    backgroundColor: "#040e1f",
    color: "#d9e3fd",
    fontFamily: MONO_FONT,
    fontSize: 13,
    paddingHorizontal: 12,
    paddingVertical: 8,
    borderRadius: radii.sm,
    borderWidth: 1,
    borderColor: "rgba(62, 72, 79, 0.55)",
  },
  sendBtn: {
    backgroundColor: "#8ed5ff",
    borderRadius: radii.sm,
    paddingHorizontal: 14,
    paddingVertical: 8,
    alignItems: "center",
    justifyContent: "center",
  },
  sendBtnDisabled: {
    backgroundColor: "#152031",
  },
  sendBtnText: {
    color: "#003549",
    fontFamily: MONO_FONT,
    fontSize: 14,
    fontWeight: "800",
  },
});
