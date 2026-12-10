import { useState } from "react";
import { Pressable, StyleSheet, Text, TextInput, View } from "react-native";
import type {
  GitActionKind,
  GitActionPreviewResp,
  SessionSnapshot,
} from "../protocol/types";
import { useControlPlane } from "../state/ControlPlaneContext";
import { colors, radii, spacing } from "../theme/tokens";

const GIT_ACTIONS: ReadonlyArray<{
  readonly kind: GitActionKind;
  readonly label: string;
  readonly needsMessage?: boolean;
  readonly needsBranch?: boolean;
}> = [
  { kind: "stash_save", label: "Stash Save", needsMessage: true },
  { kind: "quick_commit", label: "Quick Commit", needsMessage: true },
  { kind: "branch_checkout", label: "Switch Branch", needsBranch: true },
  { kind: "branch_create", label: "Create Branch", needsBranch: true },
];

export function HostGitActionsPanel({
  session,
  onGitActionApplied,
}: {
  session: SessionSnapshot;
  onGitActionApplied?: () => void;
}) {
  const { previewGitAction, launchNativeGitActionConfirmSheet } = useControlPlane();
  const [selectedAction, setSelectedAction] = useState<GitActionKind>("stash_save");
  const [message, setMessage] = useState("");
  const [branchName, setBranchName] = useState("");
  const [preview, setPreview] = useState<GitActionPreviewResp | null>(null);
  const [busy, setBusy] = useState(false);
  const [statusMessage, setStatusMessage] = useState<string | null>(null);

  const supported = session.capabilities.supports_git_actions !== false;
  const currentMeta =
    GIT_ACTIONS.find((a) => a.kind === selectedAction) ?? GIT_ACTIONS[0];

  const handlePreview = async () => {
    setBusy(true);
    setStatusMessage(null);
    setPreview(null);
    try {
      const requestId = `git-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
      const resp = await previewGitAction({
        request_id: requestId,
        session_key: session.session_key,
        action: selectedAction,
        message: currentMeta.needsMessage && message.trim() ? message.trim() : undefined,
        branch_name: currentMeta.needsBranch && branchName.trim() ? branchName.trim() : undefined,
      });
      setPreview(resp);
      if (!resp.allowed) {
        setStatusMessage(resp.reason ?? "Host refused this Git action.");
      }
    } catch (err) {
      setStatusMessage(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleConfirm = async () => {
    if (!preview || !preview.allowed) return;
    setBusy(true);
    setStatusMessage(null);
    try {
      const { sheet, receipt } = await launchNativeGitActionConfirmSheet(session, preview, {
        message: currentMeta.needsMessage && message.trim() ? message.trim() : undefined,
        branch_name: currentMeta.needsBranch && branchName.trim() ? branchName.trim() : undefined,
      });
      if (sheet.status === "signed" && receipt) {
        setStatusMessage(
          `${receipt.action} -> ${receipt.status}${receipt.output ? `: ${receipt.output}` : receipt.reason ? `: ${receipt.reason}` : ""}`,
        );
        if (receipt.status === "applied") {
          setPreview(null);
          setMessage("");
          setBranchName("");
          onGitActionApplied?.();
        }
      } else if (sheet.status === "cancelled") {
        setStatusMessage("Git action cancelled before biometric signing.");
      } else {
        setStatusMessage(
          sheet.error_message ?? `Git action signing failed (${sheet.status}).`,
        );
      }
    } catch (err) {
      setStatusMessage(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <View style={styles.card}>
      <Text style={styles.title}>Host Git Actions (Preview + Hardware P-256 Sign)</Text>
      {!supported ? (
        <Text style={styles.disabledReason}>
          Host Git actions are unavailable for this session (read-only or non-Git worktree).
        </Text>
      ) : (
        <>
          <View style={styles.chipRow}>
            {GIT_ACTIONS.map((item) => {
              const active = selectedAction === item.kind;
              return (
                <Pressable
                  key={item.kind}
                  style={[styles.chip, active && styles.chipActive]}
                  onPress={() => {
                    setSelectedAction(item.kind);
                    setPreview(null);
                    setStatusMessage(null);
                  }}
                >
                  <Text style={[styles.chipText, active && styles.chipTextActive]}>
                    {item.label}
                  </Text>
                </Pressable>
              );
            })}
          </View>

          {currentMeta.needsMessage && (
            <TextInput
              style={styles.input}
              placeholder={
                selectedAction === "quick_commit"
                  ? "Commit message (required)…"
                  : "Optional stash message…"
              }
              placeholderTextColor={colors.textDim}
              value={message}
              onChangeText={(val) => {
                setMessage(val);
                setPreview(null);
              }}
            />
          )}

          {currentMeta.needsBranch && (
            <TextInput
              style={styles.input}
              placeholder="Branch name (e.g. feat/mobile-fix)…"
              placeholderTextColor={colors.textDim}
              value={branchName}
              onChangeText={(val) => {
                setBranchName(val);
                setPreview(null);
              }}
              autoCapitalize="none"
              autoCorrect={false}
            />
          )}

          <Pressable
            style={[styles.previewBtn, busy && styles.btnDisabled]}
            disabled={busy}
            onPress={() => void handlePreview()}
          >
            <Text style={styles.previewBtnText}>
              {busy ? "Working…" : `Preview ${currentMeta.label}`}
            </Text>
          </Pressable>

          {preview && (
            <View
              style={[
                styles.previewBox,
                !preview.allowed && styles.previewBoxDenied,
              ]}
            >
              <Text style={styles.previewHeading}>
                {preview.allowed ? "Preview Ready" : "Preview Blocked"} •{" "}
                {preview.current_branch ?? "detached"} ({preview.dirty_files} dirty)
              </Text>
              <Text style={styles.previewHash}>
                params_sha256: {preview.params_sha256.slice(0, 16)}…
              </Text>
              {preview.warning && (
                <Text style={styles.previewWarning}>{preview.warning}</Text>
              )}
              {preview.reason && (
                <Text style={styles.previewWarning}>{preview.reason}</Text>
              )}
              {preview.affected_files.slice(0, 5).map((file) => (
                <Text key={file} style={styles.fileLine} numberOfLines={1}>
                  • {file}
                </Text>
              ))}
              {preview.allowed && (
                <Pressable
                  style={[styles.confirmBtn, busy && styles.btnDisabled]}
                  disabled={busy}
                  onPress={() => void handleConfirm()}
                >
                  <Text style={styles.confirmBtnText}>
                    Confirm &amp; Sign with Biometrics
                  </Text>
                </Pressable>
              )}
            </View>
          )}

          {statusMessage && <Text style={styles.statusText}>{statusMessage}</Text>}
        </>
      )}
    </View>
  );
}

const styles = StyleSheet.create({
  card: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.md,
    marginBottom: spacing.md,
  },
  title: {
    fontSize: 12,
    fontWeight: "800",
    color: colors.textMuted,
    textTransform: "uppercase",
    letterSpacing: 0.4,
    marginBottom: spacing.sm,
  },
  disabledReason: {
    fontSize: 12,
    color: colors.textMuted,
    lineHeight: 17,
  },
  chipRow: {
    flexDirection: "row",
    flexWrap: "wrap",
    gap: spacing.xs,
    marginBottom: spacing.sm,
  },
  chip: {
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.pill,
    paddingHorizontal: spacing.md,
    paddingVertical: 5,
  },
  chipActive: {
    backgroundColor: colors.infoBg,
    borderColor: colors.accent,
  },
  chipText: {
    color: colors.textMuted,
    fontSize: 12,
    fontWeight: "600",
  },
  chipTextActive: {
    color: colors.text,
  },
  input: {
    backgroundColor: colors.bg,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm,
    color: colors.text,
    fontSize: 13,
    marginBottom: spacing.sm,
  },
  previewBtn: {
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.accent,
    borderRadius: radii.sm,
    paddingVertical: spacing.sm,
    alignItems: "center",
  },
  previewBtnText: {
    color: colors.accent,
    fontSize: 12,
    fontWeight: "700",
  },
  btnDisabled: {
    opacity: 0.55,
  },
  previewBox: {
    marginTop: spacing.sm,
    backgroundColor: colors.infoBg,
    borderWidth: 1,
    borderColor: colors.info,
    borderRadius: radii.sm,
    padding: spacing.sm,
  },
  previewBoxDenied: {
    backgroundColor: colors.dangerBg,
    borderColor: colors.danger,
  },
  previewHeading: {
    color: colors.text,
    fontSize: 12,
    fontWeight: "800",
  },
  previewHash: {
    color: colors.textDim,
    fontFamily: "Courier",
    fontSize: 11,
    marginTop: 2,
  },
  previewWarning: {
    color: colors.warning,
    fontSize: 12,
    marginTop: 4,
    fontWeight: "600",
  },
  fileLine: {
    color: colors.textMuted,
    fontFamily: "Courier",
    fontSize: 11,
    marginTop: 2,
  },
  confirmBtn: {
    marginTop: spacing.sm,
    backgroundColor: colors.accent,
    borderRadius: radii.sm,
    paddingVertical: spacing.sm,
    alignItems: "center",
  },
  confirmBtnText: {
    color: colors.bg,
    fontSize: 12,
    fontWeight: "800",
  },
  statusText: {
    marginTop: spacing.sm,
    fontSize: 12,
    color: colors.info,
    fontWeight: "600",
  },
});
