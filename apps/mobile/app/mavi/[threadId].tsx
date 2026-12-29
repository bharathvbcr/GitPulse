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
import { type ApprovalTicket } from "@/protocol/types";
import { useControlPlane } from "@/state/ControlPlaneContext";
import { answeredRequests, maviPermissionTicket, parseMaviLine } from "@/state/maviTranscript";
import { colors, radii, spacing } from "@/theme/tokens";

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
  const lines = useMemo(
    () =>
      entries.flatMap((entry) => {
        const line = parseMaviLine(entry);
        return line ? [{ seq: entry.seq, line }] : [];
      }),
    [entries],
  );
  const answered = useMemo(() => answeredRequests(entries), [entries]);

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
    if (state.connectionState === "connected" && state.maviChatEnabled && decodedThreadId) {
      void syncTranscript();
    }
  }, [state.connectionState, state.maviChatEnabled, decodedThreadId, syncTranscript]);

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

  // Signs what the host's own ticket says, never the transcript's copy: that
  // one is redacted and shortened, so it is not what the tool would run.
  const handleAnswerPermission = async (ticket: ApprovalTicket) => {
    setStatusError(null);
    try {
      const outcome = await WaylodeCrypto.presentApprovalSheet({
        host_id: ticket.host_id,
        ticket_id: ticket.ticket_id,
        tool_name: ticket.tool_name,
        tool_input_json:
          typeof ticket.tool_input === "string"
            ? ticket.tool_input
            : JSON.stringify(ticket.tool_input),
        cwd: ticket.cwd,
        expected_input_sha256: ticket.input_sha256,
        repo_label: ticket.repo_label ?? ticket.cwd,
        harness_label: ticket.harness,
        expires_at: ticket.expires_at,
      });
      if (outcome.status === "signed" && outcome.signed_decision) {
        await answerMaviPermission(decodedThreadId, ticket.ticket_id, outcome.signed_decision);
      } else if (outcome.error_message) {
        setStatusError(outcome.error_message);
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

  if (!state.maviChatEnabled) {
    return (
      <View style={[styles.screen, styles.content]}>
        <Text style={styles.emptyText}>
          Manvi chat from the phone is turned off on the desktop, or the desktop has not been heard
          from yet.
        </Text>
      </View>
    );
  }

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
          <Text style={styles.sectionTitle}>Transcript ({lines.length})</Text>
          {lines.length === 0 ? (
            <Text style={styles.emptyText}>No transcript entries yet.</Text>
          ) : (
            lines.map(({ seq, line }) => {
              const open =
                line.permissionRequestId !== undefined && !answered.has(line.permissionRequestId);
              const ticket = open
                ? maviPermissionTicket(line, state.openTickets, state.hostId)
                : undefined;
              return (
                <View
                  key={seq}
                  style={[
                    styles.entryCard,
                    line.kind === "user" && styles.userCard,
                    open && styles.permissionCard,
                  ]}
                >
                  <View style={styles.rowBetween}>
                    <Text style={styles.entryTitle}>{line.title}</Text>
                    <Text style={styles.seqTag}>#{seq}</Text>
                  </View>
                  <Text style={styles.entryBody}>{line.body}</Text>
                  {ticket && (
                    <Pressable
                      style={styles.approveBtn}
                      onPress={() => void handleAnswerPermission(ticket)}
                    >
                      <Text style={styles.approveBtnText}>Review and Answer</Text>
                    </Pressable>
                  )}
                  {open && !ticket && (
                    <Text style={styles.emptyText}>Answer this one on the desktop.</Text>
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
          placeholder="Message Manvi…"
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
