// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { useCallback, useEffect, useMemo, useState } from "react";
import {
  ActivityIndicator,
  KeyboardAvoidingView,
  Platform,
  Pressable,
  ScrollView,
  StyleSheet,
  Text,
  TextInput,
  View,
} from "react-native";
import { useLocalSearchParams } from "expo-router";
import { WaylodeCrypto } from "@waylode/crypto";
import { type MaviFileDiffResult } from "@/client/ControlPlaneClient";
import { type MaviWireEntry } from "@/protocol/types";
import { useControlPlane } from "@/state/ControlPlaneContext";
import { colors, radii, spacing } from "@/theme/tokens";

interface ParsedMaviLine {
  readonly kind: "user" | "assistant" | "tool" | "permission" | "system";
  readonly title: string;
  readonly body: string;
  readonly permissionRequestId?: string;
  readonly toolName?: string;
  readonly inputSha256?: string;
  readonly toolInputJson?: string;
}

function parseMaviLine(entry: MaviWireEntry): ParsedMaviLine {
  try {
    const obj = JSON.parse(entry.line) as Record<string, unknown>;
    const type = typeof obj.type === "string" ? obj.type : "system";
    if (type === "user") {
      return {
        kind: "user",
        title: "You",
        body: typeof obj.text === "string" ? obj.text : entry.line,
      };
    }
    if (type === "assistant" || type === "delta" || type === "text") {
      const text =
        typeof obj.text === "string"
          ? obj.text
          : typeof obj.content === "string"
            ? obj.content
            : JSON.stringify(obj);
      return { kind: "assistant", title: "Mavi", body: text };
    }
    if (type === "permission" || type === "permission_request") {
      const requestId =
        typeof obj.request_id === "string"
          ? obj.request_id
          : typeof obj.id === "string"
            ? obj.id
            : `perm-${entry.seq}`;
      const toolName =
        typeof obj.tool === "string"
          ? obj.tool
          : typeof obj.tool_name === "string"
            ? obj.tool_name
            : "Tool";
      const input = obj.input ?? obj.tool_input ?? {};
      const toolInputJson = typeof input === "string" ? input : JSON.stringify(input, null, 2);
      return {
        kind: "permission",
        title: `Permission Required: ${toolName}`,
        body: toolInputJson,
        permissionRequestId: requestId,
        toolName,
        inputSha256: typeof obj.input_sha256 === "string" ? obj.input_sha256 : "",
        toolInputJson,
      };
    }
    if (type === "tool_use" || type === "tool_result") {
      const name = typeof obj.name === "string" ? obj.name : type;
      return {
        kind: "tool",
        title: name,
        body: typeof obj.summary === "string" ? obj.summary : JSON.stringify(obj),
      };
    }
    return { kind: "system", title: type, body: entry.line };
  } catch {
    return { kind: "system", title: "event", body: entry.line };
  }
}

export default function MaviChatScreen() {
  const { threadId } = useLocalSearchParams<{ threadId: string }>();
  const decodedThreadId = threadId ? decodeURIComponent(threadId) : "";
  const {
    state,
    replayMaviEvents,
    sendMaviTurn,
    interruptMaviTurn,
    answerMaviPermission,
    fetchMaviFileDiff,
  } = useControlPlane();

  const [draft, setDraft] = useState("");
  const [sending, setSending] = useState(false);
  const [statusError, setStatusError] = useState<string | null>(null);
  const [selectedDiff, setSelectedDiff] = useState<MaviFileDiffResult | null>(null);
  const [loadingDiffPath, setLoadingDiffPath] = useState<string | null>(null);

  const thread = state.maviThreads.find((t) => t.id === decodedThreadId);
  const entries = useMemo(
    () => state.maviTranscripts[decodedThreadId] ?? [],
    [state.maviTranscripts, decodedThreadId],
  );

  const syncTranscript = useCallback(async () => {
    if (!decodedThreadId) return;
    try {
      setStatusError(null);
      await replayMaviEvents(decodedThreadId);
    } catch (error) {
      setStatusError(error instanceof Error ? error.message : String(error));
    }
  }, [decodedThreadId, replayMaviEvents]);

  useEffect(() => {
    if (state.connectionState === "connected" && decodedThreadId) {
      void syncTranscript();
    }
  }, [state.connectionState, decodedThreadId, syncTranscript]);

  const handleSend = async () => {
    const trimmed = draft.trim();
    if (!trimmed || !decodedThreadId || sending) return;
    setSending(true);
    setStatusError(null);
    try {
      await sendMaviTurn(decodedThreadId, trimmed);
      setDraft("");
    } catch (error) {
      setStatusError(error instanceof Error ? error.message : String(error));
    } finally {
      setSending(false);
    }
  };

  const handleInterrupt = async () => {
    if (!decodedThreadId) return;
    setStatusError(null);
    try {
      await interruptMaviTurn(decodedThreadId);
    } catch (error) {
      setStatusError(error instanceof Error ? error.message : String(error));
    }
  };

  const handleAnswerPermission = async (parsed: ParsedMaviLine) => {
    if (!decodedThreadId || !parsed.permissionRequestId) return;
    const hostId = state.hostId;
    if (!hostId) {
      setStatusError("Host identity not established yet.");
      return;
    }
    setStatusError(null);
    try {
      const outcome = await WaylodeCrypto.presentApprovalSheet({
        host_id: hostId,
        ticket_id: parsed.permissionRequestId,
        tool_name: parsed.toolName ?? "Tool",
        tool_input_json: parsed.toolInputJson ?? "{}",
        cwd: thread?.target.kind === "local" ? thread.target.root : "",
        expected_input_sha256: parsed.inputSha256 ?? "",
        repo_label: thread?.target.kind === "local" ? thread.target.root : decodedThreadId,
        harness_label: thread?.backend ?? "mavi",
        expires_at: Math.floor(Date.now() / 1000) + 120,
      });
      if (outcome.status === "signed" && outcome.signed_decision) {
        await answerMaviPermission(
          decodedThreadId,
          parsed.permissionRequestId,
          outcome.signed_decision,
        );
      }
    } catch (error) {
      setStatusError(error instanceof Error ? error.message : String(error));
    }
  };

  const handleSelectFileDiff = async (path: string) => {
    if (!decodedThreadId) return;
    setLoadingDiffPath(path);
    setStatusError(null);
    try {
      const diff = await fetchMaviFileDiff(decodedThreadId, path);
      setSelectedDiff(diff);
    } catch (error) {
      setStatusError(error instanceof Error ? error.message : String(error));
    } finally {
      setLoadingDiffPath(null);
    }
  };

  const isWorking = thread?.phase === "working" || thread?.phase === "approval";

  return (
    <KeyboardAvoidingView
      style={styles.screen}
      behavior={Platform.OS === "ios" ? "padding" : undefined}
    >
      <ScrollView style={styles.scroll} contentContainerStyle={styles.content}>
        <View style={styles.headerCard}>
          <View style={styles.rowBetween}>
            <Text style={styles.threadTitle}>
              {thread ? `${thread.backend.toUpperCase()} • ${thread.mode}` : decodedThreadId}
            </Text>
            <Text style={styles.phasePill}>{thread?.phase ?? "syncing"}</Text>
          </View>
          {thread && (
            <Text style={styles.meta}>
              {thread.target.kind === "local"
                ? thread.target.root
                : `${thread.target.host}:${thread.target.dir}`}{" "}
              • {thread.turns} turns • ${thread.cost_usd.toFixed(4)}
            </Text>
          )}
          <Pressable style={styles.syncBtn} onPress={() => void syncTranscript()}>
            <Text style={styles.syncBtnText}>Sync Transcript</Text>
          </Pressable>
        </View>

        {statusError && (
          <View style={styles.errorBanner}>
            <Text style={styles.errorText}>{statusError}</Text>
          </View>
        )}

        {thread && thread.touched.length > 0 && (
          <View style={styles.section}>
            <Text style={styles.sectionTitle}>Touched Files ({thread.touched.length})</Text>
            <View style={styles.touchedWrap}>
              {thread.touched.map((filePath) => (
                <Pressable
                  key={filePath}
                  style={styles.fileChip}
                  onPress={() => void handleSelectFileDiff(filePath)}
                >
                  <Text style={styles.fileChipText}>
                    {loadingDiffPath === filePath ? "Loading…" : filePath}
                  </Text>
                </Pressable>
              ))}
            </View>
            {selectedDiff && (
              <View style={styles.diffCard}>
                <View style={styles.rowBetween}>
                  <Text style={styles.diffPath}>{selectedDiff.path}</Text>
                  {selectedDiff.truncated && (
                    <Text style={styles.truncatedTag}>TRUNCATED</Text>
                  )}
                </View>
                <Text style={styles.diffBody}>
                  {selectedDiff.patch || "(no uncommitted changes)"}
                </Text>
              </View>
            )}
          </View>
        )}

        <View style={styles.section}>
          <Text style={styles.sectionTitle}>Transcript ({entries.length})</Text>
          {entries.length === 0 ? (
            <Text style={styles.emptyText}>No transcript entries yet.</Text>
          ) : (
            entries.map((entry) => {
              const parsed = parseMaviLine(entry);
              return (
                <View
                  key={entry.seq}
                  style={[
                    styles.entryCard,
                    parsed.kind === "user" && styles.userCard,
                    parsed.kind === "permission" && styles.permissionCard,
                  ]}
                >
                  <View style={styles.rowBetween}>
                    <Text style={styles.entryTitle}>{parsed.title}</Text>
                    <Text style={styles.seqTag}>#{entry.seq}</Text>
                  </View>
                  <Text style={styles.entryBody}>{parsed.body}</Text>
                  {parsed.kind === "permission" && parsed.permissionRequestId && (
                    <Pressable
                      style={styles.approveBtn}
                      onPress={() => void handleAnswerPermission(parsed)}
                    >
                      <Text style={styles.approveBtnText}>
                        Sign Permission Decision (Hardware P-256)
                      </Text>
                    </Pressable>
                  )}
                </View>
              );
            })
          )}
        </View>
      </ScrollView>

      <View style={styles.composerBar}>
        <TextInput
          style={styles.input}
          value={draft}
          onChangeText={setDraft}
          placeholder="Message Mavi…"
          placeholderTextColor={colors.textDim}
          multiline
        />
        {isWorking && (
          <Pressable style={styles.stopBtn} onPress={() => void handleInterrupt()}>
            <Text style={styles.stopBtnText}>Stop</Text>
          </Pressable>
        )}
        <Pressable
          style={[styles.sendBtn, (!draft.trim() || sending) && styles.sendBtnDisabled]}
          disabled={!draft.trim() || sending}
          onPress={() => void handleSend()}
        >
          {sending ? (
            <ActivityIndicator size="small" color={colors.bg} />
          ) : (
            <Text style={styles.sendBtnText}>Send</Text>
          )}
        </Pressable>
      </View>
    </KeyboardAvoidingView>
  );
}

const styles = StyleSheet.create({
  screen: { flex: 1, backgroundColor: colors.bg },
  scroll: { flex: 1 },
  content: { padding: spacing.lg, paddingBottom: 32 },
  headerCard: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.md,
    marginBottom: spacing.md,
  },
  rowBetween: { flexDirection: "row", justifyContent: "space-between", alignItems: "center" },
  threadTitle: { color: colors.text, fontSize: 15, fontWeight: "800" },
  phasePill: {
    color: colors.accent,
    fontSize: 11,
    fontWeight: "800",
    textTransform: "uppercase",
  },
  meta: { color: colors.textDim, fontFamily: "Courier", fontSize: 11, marginTop: 4 },
  syncBtn: {
    marginTop: spacing.sm,
    alignSelf: "flex-start",
    paddingHorizontal: spacing.sm + 2,
    paddingVertical: spacing.xs + 2,
    backgroundColor: colors.surfaceElevated,
    borderRadius: radii.sm,
    borderWidth: 1,
    borderColor: colors.border,
  },
  syncBtnText: { color: colors.text, fontSize: 12, fontWeight: "700" },
  errorBanner: {
    backgroundColor: colors.warningBg,
    borderWidth: 1,
    borderColor: colors.warning,
    borderRadius: radii.sm,
    padding: spacing.sm,
    marginBottom: spacing.md,
  },
  errorText: { color: colors.warning, fontSize: 12, fontWeight: "700" },
  section: { marginBottom: spacing.md },
  sectionTitle: {
    fontSize: 12,
    fontWeight: "800",
    color: colors.textMuted,
    textTransform: "uppercase",
    marginBottom: spacing.sm,
  },
  touchedWrap: { flexDirection: "row", flexWrap: "wrap", gap: spacing.xs },
  fileChip: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.sm,
    paddingVertical: spacing.xs,
  },
  fileChipText: { color: colors.accent, fontFamily: "Courier", fontSize: 11 },
  diffCard: {
    marginTop: spacing.sm,
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.sm,
  },
  diffPath: { color: colors.text, fontFamily: "Courier", fontSize: 12, fontWeight: "700" },
  truncatedTag: { color: colors.warning, fontSize: 10, fontWeight: "800" },
  diffBody: {
    marginTop: spacing.xs,
    color: colors.textMuted,
    fontFamily: "Courier",
    fontSize: 11,
  },
  emptyText: { color: colors.textDim, fontSize: 13 },
  entryCard: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.sm + 2,
    marginBottom: spacing.sm,
  },
  userCard: {
    borderColor: colors.accent,
  },
  permissionCard: {
    backgroundColor: colors.warningBg,
    borderColor: colors.warning,
  },
  entryTitle: { color: colors.text, fontSize: 12, fontWeight: "800" },
  seqTag: { color: colors.textDim, fontFamily: "Courier", fontSize: 10 },
  entryBody: { color: colors.text, fontSize: 13, marginTop: 4 },
  approveBtn: {
    marginTop: spacing.sm,
    backgroundColor: colors.warning,
    borderRadius: radii.sm,
    paddingVertical: spacing.xs + 2,
    alignItems: "center",
  },
  approveBtnText: { color: colors.bg, fontSize: 12, fontWeight: "800" },
  composerBar: {
    flexDirection: "row",
    alignItems: "flex-end",
    gap: spacing.xs,
    padding: spacing.md,
    backgroundColor: colors.surface,
    borderTopWidth: 1,
    borderTopColor: colors.border,
  },
  input: {
    flex: 1,
    minHeight: 40,
    maxHeight: 110,
    backgroundColor: colors.bg,
    color: colors.text,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.sm,
    paddingVertical: spacing.xs + 2,
    fontSize: 14,
  },
  stopBtn: {
    backgroundColor: colors.warning,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.sm + 2,
    paddingVertical: spacing.sm,
  },
  stopBtnText: { color: colors.bg, fontSize: 13, fontWeight: "800" },
  sendBtn: {
    backgroundColor: colors.accent,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm,
  },
  sendBtnDisabled: { opacity: 0.45 },
  sendBtnText: { color: colors.bg, fontSize: 13, fontWeight: "800" },
});
