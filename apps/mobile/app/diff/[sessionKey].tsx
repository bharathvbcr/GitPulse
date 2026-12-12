import { useCallback, useEffect, useState } from "react";
import { ActivityIndicator, Pressable, StyleSheet, Text, View } from "react-native";
import { useLocalSearchParams } from "expo-router";
import { DiffHunkList } from "@/components/DiffHunkList";
import type { DiffHunkFile, SessionDiffResp } from "@/protocol/types";
import { useControlPlane } from "@/state/ControlPlaneContext";
import { colors, radii, spacing } from "@/theme/tokens";
import { MONO_FONT_FAMILY } from "@/ui";

function makeDiffRequestId(): string {
  return `diff-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
}

/**
 * Dedicated full-screen Diff Hunk viewer route so `FlashList` owns the entire
 * vertical viewport instead of being nested inside a `ScrollView`.
 * Fetches unified diffs on demand via read-only `session_diff_req` / `session_diff_resp`.
 */
export default function SessionDiffScreen() {
  const { sessionKey, filePath } = useLocalSearchParams<{
    sessionKey: string;
    filePath?: string;
  }>();
  const { state, requestSessionDiff } = useControlPlane();

  const decodedKey = sessionKey ? decodeURIComponent(sessionKey) : "";
  const decodedFilePath = filePath ? decodeURIComponent(filePath) : undefined;
  const session = state.sessions.find((s) => s.session_key === decodedKey);

  const [staged, setStaged] = useState(false);
  const [files, setFiles] = useState<readonly DiffHunkFile[]>(() => {
    if (!session?.diff_files) return [];
    if (!decodedFilePath) return session.diff_files;
    return session.diff_files.filter((f) => f.path === decodedFilePath);
  });
  const [respMeta, setRespMeta] = useState<Pick<
    SessionDiffResp,
    "total_files" | "page_offset" | "has_more" | "truncated" | "truncation_reason"
  > | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const fetchPage = useCallback(
    async (pageOffset: number, append: boolean) => {
      if (!decodedKey) return;
      setLoading(true);
      setError(null);
      try {
        const resp = await requestSessionDiff({
          request_id: makeDiffRequestId(),
          session_key: decodedKey,
          file_path: decodedFilePath,
          staged,
          page_offset: pageOffset,
        });
        if (resp.error) {
          setError(resp.error);
        }
        setFiles((prev) => (append ? [...prev, ...resp.files] : resp.files));
        setRespMeta({
          total_files: resp.total_files,
          page_offset: resp.page_offset,
          has_more: resp.has_more,
          truncated: resp.truncated,
          truncation_reason: resp.truncation_reason,
        });
      } catch (e) {
        setError(e instanceof Error ? e.message : String(e));
      } finally {
        setLoading(false);
      }
    },
    [decodedKey, decodedFilePath, staged, requestSessionDiff],
  );

  useEffect(() => {
    void fetchPage(0, false);
  }, [fetchPage]);

  const handleLoadMore = () => {
    if (!respMeta?.has_more || loading) return;
    void fetchPage(files.length, true);
  };

  return (
    <View style={styles.screen}>
      {/* Compact Header & Staged/Unstaged Toggle */}
      <View style={styles.toolbar}>
        <View style={styles.toolbarMeta}>
          <Text style={styles.repoTitle} numberOfLines={1}>
            {session?.repo_label ?? decodedKey}
            {session?.branch ? ` • ${session.branch}` : ""}
          </Text>
          <Text style={styles.scopeSub} numberOfLines={1}>
            {decodedFilePath
              ? decodedFilePath
              : respMeta
                ? `Showing ${files.length} of ${respMeta.total_files} changed files`
                : "Read-only host Git diff"}
          </Text>
        </View>

        <View style={styles.toggleRow}>
          <Pressable
            style={[styles.toggleBtn, !staged && styles.toggleBtnActive]}
            onPress={() => setStaged(false)}
            disabled={loading}
          >
            <Text style={[styles.toggleText, !staged && styles.toggleTextActive]}>
              Unstaged
            </Text>
          </Pressable>
          <Pressable
            style={[styles.toggleBtn, staged && styles.toggleBtnActive]}
            onPress={() => setStaged(true)}
            disabled={loading}
          >
            <Text style={[styles.toggleText, staged && styles.toggleTextActive]}>
              Staged
            </Text>
          </Pressable>
          <Pressable
            style={styles.refreshBtn}
            onPress={() => void fetchPage(0, false)}
            disabled={loading}
          >
            <Text style={styles.refreshText}>{loading ? "…" : "Reload"}</Text>
          </Pressable>
        </View>
      </View>

      {respMeta?.truncated && (
        <View style={styles.warnBanner}>
          <Text style={styles.warnText}>
            Bounded diff view: {respMeta.truncation_reason ?? "Truncated to stay within control frame budget."}
          </Text>
        </View>
      )}

      {error && (
        <View style={styles.errorBanner}>
          <Text style={styles.errorText}>{error}</Text>
        </View>
      )}

      {/* Full-viewport FlashList container — NO wrapping ScrollView */}
      <View style={styles.listWrap}>
        {loading && files.length === 0 ? (
          <View style={styles.loadingWrap}>
            <ActivityIndicator color={colors.accent} />
            <Text style={styles.loadingText}>Fetching read-only diff from host…</Text>
          </View>
        ) : (
          <DiffHunkList files={files} />
        )}
      </View>

      {respMeta?.has_more && (
        <Pressable
          style={[styles.loadMoreBtn, loading && styles.disabled]}
          onPress={handleLoadMore}
          disabled={loading}
        >
          <Text style={styles.loadMoreText}>
            {loading ? "Loading more files…" : "Load Next Page"}
          </Text>
        </Pressable>
      )}
    </View>
  );
}

const styles = StyleSheet.create({
  screen: {
    flex: 1,
    backgroundColor: colors.bg,
    padding: spacing.md,
  },
  toolbar: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.sm,
    marginBottom: spacing.sm,
  },
  toolbarMeta: {
    marginBottom: spacing.xs,
  },
  repoTitle: {
    color: colors.text,
    fontSize: 14,
    fontWeight: "800",
  },
  scopeSub: {
    color: colors.textDim,
    fontFamily: MONO_FONT_FAMILY,
    fontSize: 11,
    marginTop: 2,
  },
  toggleRow: {
    flexDirection: "row",
    gap: spacing.xs,
    marginTop: spacing.xs,
  },
  toggleBtn: {
    paddingHorizontal: spacing.md,
    paddingVertical: 6,
    borderRadius: radii.sm,
    borderWidth: 1,
    borderColor: colors.border,
    backgroundColor: colors.bg,
  },
  toggleBtnActive: {
    borderColor: colors.accent,
    backgroundColor: colors.infoBg,
  },
  toggleText: {
    color: colors.textMuted,
    fontSize: 12,
    fontWeight: "600",
  },
  toggleTextActive: {
    color: colors.text,
  },
  refreshBtn: {
    marginLeft: "auto",
    paddingHorizontal: spacing.md,
    paddingVertical: 6,
    borderRadius: radii.sm,
    borderWidth: 1,
    borderColor: colors.border,
    backgroundColor: colors.surfaceElevated,
  },
  refreshText: {
    color: colors.accent,
    fontSize: 12,
    fontWeight: "700",
  },
  warnBanner: {
    backgroundColor: colors.warningBg,
    borderColor: colors.warning,
    borderWidth: 1,
    borderRadius: radii.sm,
    padding: spacing.sm,
    marginBottom: spacing.sm,
  },
  warnText: {
    color: colors.warning,
    fontSize: 12,
    fontWeight: "600",
  },
  errorBanner: {
    backgroundColor: colors.dangerBg,
    borderColor: colors.danger,
    borderWidth: 1,
    borderRadius: radii.sm,
    padding: spacing.sm,
    marginBottom: spacing.sm,
  },
  errorText: {
    color: colors.danger,
    fontSize: 12,
  },
  listWrap: {
    flex: 1,
  },
  loadingWrap: {
    flex: 1,
    alignItems: "center",
    justifyContent: "center",
    gap: spacing.sm,
  },
  loadingText: {
    color: colors.textMuted,
    fontSize: 13,
  },
  loadMoreBtn: {
    marginTop: spacing.sm,
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.accent,
    borderRadius: radii.sm,
    paddingVertical: spacing.sm + 2,
    alignItems: "center",
  },
  disabled: {
    opacity: 0.45,
  },
  loadMoreText: {
    color: colors.accent,
    fontSize: 13,
    fontWeight: "700",
  },
});
