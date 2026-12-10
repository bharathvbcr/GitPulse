import { useCallback, useEffect, useRef, useState } from "react";
import { Pressable, StyleSheet, Text, type TextStyle, View } from "react-native";
import { useLocalSearchParams } from "expo-router";
import { FlashList } from "@shopify/flash-list";
import { WaylodeCrypto } from "@waylode/crypto";
import { isPtyInputUnlocked } from "@/client/ControlPlaneClient";
import { PtyAccessoryBar } from "@/components/PtyAccessoryBar";
import { PtyAnsiRingBuffer, type AnsiLine, type AnsiStyle } from "@/pty/ansiParser";
import { signPtyInputPayload } from "@/pty/ptyComposer";
import { useControlPlane } from "@/state/ControlPlaneContext";
import { colors, radii, spacing } from "@/theme/tokens";

const TERMINAL_BG = "#020617";
const TERMINAL_FG = "#E2E8F0";

function copyTextToClipboard(text: string): boolean {
  try {
    // eslint-disable-next-line @typescript-eslint/no-require-imports
    const rn = require("react-native") as {
      Clipboard?: { setString?: (value: string) => void };
    };
    if (rn.Clipboard?.setString) {
      rn.Clipboard.setString(text);
      return true;
    }
  } catch {
    // Fall through to web clipboard if available
  }
  const nav = (globalThis as unknown as {
    navigator?: { clipboard?: { writeText?: (value: string) => Promise<void> } };
  }).navigator;
  if (nav?.clipboard?.writeText) {
    void nav.clipboard.writeText(text);
    return true;
  }
  return false;
}

function ansiStyleToTextStyle(style: AnsiStyle): TextStyle {
  const fg = style.inverse ? (style.bg ?? TERMINAL_BG) : style.fg;
  const bg = style.inverse ? (style.fg ?? TERMINAL_FG) : style.bg;
  return {
    ...(fg ? { color: fg } : {}),
    ...(bg ? { backgroundColor: bg } : {}),
    ...(style.bold ? { fontWeight: "700" as const } : {}),
    ...(style.dim ? { opacity: 0.65 } : {}),
    ...(style.italic ? { fontStyle: "italic" as const } : {}),
    ...(style.underline ? { textDecorationLine: "underline" as const } : {}),
  };
}

function PtyOutputLineRow({
  line,
  onCopyLine,
}: {
  line: AnsiLine;
  onCopyLine: (plainText: string) => void;
}) {
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityHint="Tap to copy terminal line"
      style={({ pressed }) => [styles.lineRow, pressed && styles.lineRowPressed]}
      onPress={() => {
        if (line.plainText.length > 0) {
          onCopyLine(line.plainText);
        }
      }}
    >
      <Text style={styles.lineText} selectable>
        {line.spans.length === 0
          ? " "
          : line.spans.map((span, idx) => (
              <Text key={idx} style={ansiStyleToTextStyle(span.style)}>
                {span.text}
              </Text>
            ))}
      </Text>
    </Pressable>
  );
}

/**
 * Native FlashList ANSI Terminal Viewer & Audited Staged Command Composer (Opus P0-7).
 *
 * Security invariants:
 * - Strictly READ-ONLY by default; never mounts a WebView and never resizes Desktop PTYs.
 * - Hydrates bounded scrollback via `pty_transcript_req` (`waylode-ptyd` `Request::Transcript`)
 *   and renders ANSI SGR + streaming UTF-8 natively in `@shopify/flash-list` (2,000-line ring).
 * - Unlocking `pty_input` requires BOTH:
 *   1. An active, unexpired Desktop-granted time-boxed `PtyConsentGrant` for this session + device.
 *   2. Local hardware biometric step-up (`WaylodeCrypto.authenticateBiometricStepUp`).
 * - Every submitted command or control signal is signed with hardware P-256
 *   (`SignedApprovalDecision`) bound to `consent_grant_id` and `sha256(payload)` before sending.
 */
export default function PtyDrawerScreen() {
  const { sessionKey } = useLocalSearchParams<{ sessionKey: string }>();
  const decodedKey = sessionKey ? decodeURIComponent(sessionKey) : "";
  const { state, deviceKeys, client, sendPtyInput, requestPtyTranscript } = useControlPlane();

  const ringRef = useRef<PtyAnsiRingBuffer>(new PtyAnsiRingBuffer());
  const listRef = useRef<{ scrollToEnd?: (params?: { animated?: boolean }) => void } | null>(null);
  const [lines, setLines] = useState<readonly AnsiLine[]>(() => ringRef.current.getLines());
  const [biometricAttestedAtMs, setBiometricAttestedAtMs] = useState<number | null>(null);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [stepUpError, setStepUpError] = useState<string | null>(null);
  const [signing, setSigning] = useState(false);
  const [copyToast, setCopyToast] = useState<string | null>(null);
  const [transcriptNotice, setTranscriptNotice] = useState<string | null>(null);

  const grant = state.ptyGrants[decodedKey];
  const session = state.sessions.find((s) => s.session_key === decodedKey);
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

  // Hydrate bounded scrollback from `waylode-ptyd` and subscribe to live `pty_output` chunks
  useEffect(() => {
    ringRef.current.reset();
    setLines(ringRef.current.getLines());
    setTranscriptNotice(null);

    const activeReqId = decodedKey ? requestPtyTranscript(decodedKey) : null;

    const unsubTranscript = client.subscribePtyTranscript((resp) => {
      if (resp.session_key !== decodedKey) return;
      if (activeReqId && resp.request_id !== activeReqId) return;
      if (resp.error) {
        setTranscriptNotice(resp.error);
        return;
      }
      if (resp.data_b64) {
        ringRef.current.reset();
        const nextLines = ringRef.current.appendBase64(resp.data_b64);
        setLines(nextLines);
        setTranscriptNotice(resp.truncated ? "Showing bounded scrollback tail" : null);
        requestAnimationFrame(() => listRef.current?.scrollToEnd?.({ animated: false }));
      }
    });

    const unsubOutput = client.subscribePtyOutput((key, dataB64) => {
      if (key !== decodedKey) return;
      const nextLines = ringRef.current.appendBase64(dataB64);
      setLines(nextLines);
      requestAnimationFrame(() => listRef.current?.scrollToEnd?.({ animated: false }));
    });

    return () => {
      unsubTranscript();
      unsubOutput();
    };
  }, [client, decodedKey, requestPtyTranscript]);

  // Clear copy toast after brief display
  useEffect(() => {
    if (!copyToast) return;
    const id = setTimeout(() => setCopyToast(null), 1800);
    return () => clearTimeout(id);
  }, [copyToast]);

  const handleBiometricUnlock = async () => {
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

  const handleCopyLine = useCallback((plainText: string) => {
    copyTextToClipboard(plainText);
    setCopyToast("Copied line");
  }, []);

  const handleSubmitPayload = useCallback(
    async (payload: string, description: string) => {
      if (!grant || !inputUnlocked) {
        setStepUpError("PTY input is locked. Grant Desktop consent and unlock first.");
        return;
      }
      setStepUpError(null);
      setSigning(true);
      try {
        const signed = await signPtyInputPayload({
          grant,
          sessionKey: decodedKey,
          payload,
          description,
          repoLabel: session?.repo_label,
        });
        if (signed.status === "signed" && signed.dataB64 && signed.stepUp) {
          sendPtyInput(decodedKey, signed.dataB64, biometricAttestedAtMs, signed.stepUp);
        } else if (signed.status !== "cancelled" && signed.errorMessage) {
          setStepUpError(signed.errorMessage);
        }
      } catch (err) {
        setStepUpError(err instanceof Error ? err.message : String(err));
      } finally {
        setSigning(false);
      }
    },
    [biometricAttestedAtMs, decodedKey, grant, inputUnlocked, sendPtyInput, session?.repo_label],
  );

  const remainingSec =
    grant && grant.expires_at_ms > nowMs
      ? Math.ceil((grant.expires_at_ms - nowMs) / 1000)
      : 0;

  return (
    <View style={styles.screen}>
      {/* Compact single-row Opus P0-7 status header with inline countdown & Unlock/Lock */}
      <View style={[styles.header, inputUnlocked ? styles.headerUnlocked : styles.headerLocked]}>
        <View style={styles.headerStatus}>
          <View
            style={[
              styles.statusDot,
              inputUnlocked ? styles.statusDotUnlocked : styles.statusDotLocked,
            ]}
          />
          <Text style={styles.headerTitle} numberOfLines={1}>
            {inputUnlocked
              ? `UNLOCKED • ${remainingSec}s`
              : grant && remainingSec > 0
                ? `READ-ONLY • ${remainingSec}s`
                : "READ-ONLY"}
          </Text>
          {transcriptNotice && (
            <Text style={styles.headerMeta} numberOfLines={1}>
              {transcriptNotice}
            </Text>
          )}
        </View>

        {grant && remainingSec > 0 && !inputUnlocked ? (
          <Pressable style={styles.unlockBtn} onPress={handleBiometricUnlock}>
            <Text style={styles.unlockBtnText}>Unlock</Text>
          </Pressable>
        ) : inputUnlocked ? (
          <Pressable
            style={styles.relockBtn}
            onPress={() => setBiometricAttestedAtMs(null)}
          >
            <Text style={styles.relockBtnText}>Lock</Text>
          </Pressable>
        ) : (
          <Text style={styles.headerHint}>Grant on Desktop</Text>
        )}
      </View>

      {stepUpError && (
        <View style={styles.errorStrip}>
          <Text style={styles.errorText} numberOfLines={2}>
            {stepUpError}
          </Text>
        </View>
      )}

      {/* Native virtualized FlashList ANSI terminal viewer (zero WebView) */}
      <View style={styles.terminalViewport}>
        <FlashList
          ref={listRef as never}
          data={lines as AnsiLine[]}
          keyExtractor={(item: AnsiLine) => String(item.id)}
          renderItem={({ item }: { item: AnsiLine }) => (
            <PtyOutputLineRow line={item} onCopyLine={handleCopyLine} />
          )}
          contentContainerStyle={styles.terminalContent}
        />
        {copyToast && (
          <View style={styles.copyToast} pointerEvents="none">
            <Text style={styles.copyToastText}>{copyToast}</Text>
          </View>
        )}
      </View>

      {/* Staged P-256 Command Composer & Quick Signal Chips — disabled when read-only */}
      <PtyAccessoryBar
        enabled={inputUnlocked}
        signing={signing}
        onSubmitPayload={handleSubmitPayload}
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
    paddingVertical: spacing.sm,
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
    borderRadius: radii.pill,
  },
  statusDotLocked: { backgroundColor: colors.textDim },
  statusDotUnlocked: { backgroundColor: colors.warning },
  headerTitle: { color: colors.text, fontWeight: "800", fontSize: 12 },
  headerMeta: { color: colors.textMuted, fontSize: 11, flexShrink: 1 },
  headerHint: { color: colors.textDim, fontSize: 11, fontWeight: "600" },
  unlockBtn: {
    backgroundColor: colors.warning,
    paddingHorizontal: spacing.md,
    paddingVertical: 6,
    borderRadius: radii.sm,
  },
  unlockBtnText: { color: colors.bg, fontWeight: "800", fontSize: 12 },
  relockBtn: {
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
    paddingHorizontal: spacing.md,
    paddingVertical: 6,
    borderRadius: radii.sm,
  },
  relockBtnText: { color: colors.text, fontWeight: "700", fontSize: 12 },
  errorStrip: {
    backgroundColor: colors.dangerBg,
    borderBottomWidth: 1,
    borderBottomColor: colors.danger,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.xs,
  },
  errorText: { color: colors.danger, fontSize: 12 },
  terminalViewport: {
    flex: 1,
    backgroundColor: TERMINAL_BG,
  },
  terminalContent: {
    paddingHorizontal: spacing.sm,
    paddingVertical: spacing.sm,
  },
  lineRow: {
    paddingVertical: 1,
    borderRadius: 3,
  },
  lineRowPressed: {
    backgroundColor: "rgba(56, 189, 248, 0.14)",
  },
  lineText: {
    color: TERMINAL_FG,
    fontFamily: "Courier",
    fontSize: 12,
    lineHeight: 17,
  },
  copyToast: {
    position: "absolute",
    right: spacing.md,
    bottom: spacing.md,
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.accent,
    borderRadius: radii.pill,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.xs,
  },
  copyToastText: {
    color: colors.accent,
    fontSize: 12,
    fontWeight: "700",
  },
});
