import { useMemo, type ReactElement } from "react";
import { Pressable, StyleSheet, Text, View, type ViewStyle } from "react-native";
import { FlashList } from "@shopify/flash-list";
import {
  parseUnifiedDiffToFlatLines,
  type AnnotatedDiffLine,
} from "../diff/mobileDiff";
import type { DiffHunkFile } from "../protocol/types";
import { colors, radii, spacing } from "../theme/tokens";

export interface DiffHunkListProps {
  readonly files: readonly DiffHunkFile[];
  readonly totalFiles?: number;
  readonly loading?: boolean;
  readonly truncated?: boolean;
  readonly truncationReason?: string;
  readonly hasMore?: boolean;
  readonly onLoadMore?: () => void;
  readonly ListHeaderComponent?: ReactElement | null;
  readonly ListFooterComponent?: ReactElement | null;
  readonly contentContainerStyle?: ViewStyle;
}

/**
 * Single-scroll virtualized diff hunk list backed directly by `FlashList`.
 * Never wraps `FlashList` inside a fixed-height container or nested vertical `ScrollView`;
 * callers pass `ListHeaderComponent` and `ListFooterComponent` to compose a unified scroll surface.
 */
export function DiffHunkList({
  files,
  totalFiles,
  loading = false,
  truncated = false,
  truncationReason,
  hasMore = false,
  onLoadMore,
  ListHeaderComponent,
  ListFooterComponent,
  contentContainerStyle,
}: DiffHunkListProps) {
  const rows = useMemo<AnnotatedDiffLine[]>(() => {
    const flattened: AnnotatedDiffLine[] = [];
    for (const file of files) {
      const statusTag = file.status ? `[${file.status}] ` : "";
      const truncTag = file.truncated ? " [truncated]" : "";
      const binTag = file.binary ? " [binary]" : "";
      flattened.push({
        id: `file-header:${file.path}`,
        type: "meta",
        content: `${statusTag}${file.path}  (+${file.additions} / -${file.deletions})${binTag}${truncTag}`,
      });
      if (file.binary) {
        flattened.push({
          id: `file-binary:${file.path}`,
          type: "meta",
          content: "Binary file diff omitted on mobile.",
        });
      } else if (file.hunk) {
        flattened.push(...parseUnifiedDiffToFlatLines(file.path, file.hunk));
      }
    }
    return flattened;
  }, [files]);

  const footer = (
    <View>
      {(truncated || truncationReason) && (
        <View style={styles.truncationBanner}>
          <Text style={styles.truncationText}>
            {truncationReason ??
              `Diff truncated to stay within 64 KiB control-plane frame budget (${files.length}/${totalFiles ?? files.length} files loaded).`}
          </Text>
        </View>
      )}
      {hasMore && onLoadMore && (
        <Pressable style={styles.loadMoreBtn} onPress={onLoadMore} disabled={loading}>
          <Text style={styles.loadMoreText}>
            {loading ? "Loading next page…" : "Load More Diff Files"}
          </Text>
        </Pressable>
      )}
      {ListFooterComponent}
    </View>
  );

  const empty = (
    <View style={styles.empty}>
      <Text style={styles.emptyText}>
        {loading
          ? "Loading uncommitted diff hunks from host…"
          : "No uncommitted diff hunks in this session."}
      </Text>
    </View>
  );

  return (
    <FlashList
      data={rows}
      keyExtractor={(item: AnnotatedDiffLine) => item.id}
      renderItem={({ item }: { item: AnnotatedDiffLine }) => <DiffLineRow line={item} />}
      ListHeaderComponent={ListHeaderComponent}
      ListEmptyComponent={empty}
      ListFooterComponent={footer}
      contentContainerStyle={contentContainerStyle}
    />
  );
}

function DiffLineRow({ line }: { line: AnnotatedDiffLine }) {
  const rowBg =
    line.type === "add"
      ? colors.diffAddBg
      : line.type === "del"
        ? colors.diffDelBg
        : line.type === "hdr"
          ? colors.diffHdrBg
          : line.type === "meta"
            ? colors.surface
            : "transparent";

  const prefix = line.type === "add" ? "+" : line.type === "del" ? "-" : " ";

  return (
    <View style={[styles.row, { backgroundColor: rowBg }]}>
      <Text style={styles.gutter}>
        {line.oldNo ?? ""} {line.newNo ?? ""}
      </Text>
      <Text style={styles.code} numberOfLines={0}>
        {line.type !== "meta" && line.type !== "hdr" ? prefix : ""}
        {line.segments
          ? line.segments.map((seg, idx) => (
              <Text
                key={idx}
                style={
                  seg.kind === "Added"
                    ? styles.wordAdd
                    : seg.kind === "Removed"
                      ? styles.wordDel
                      : undefined
                }
              >
                {seg.text}
              </Text>
            ))
          : line.content}
      </Text>
    </View>
  );
}

const styles = StyleSheet.create({
  empty: {
    padding: spacing.lg,
    backgroundColor: colors.surface,
    borderRadius: radii.md,
    borderWidth: 1,
    borderColor: colors.border,
    marginBottom: spacing.md,
  },
  emptyText: {
    color: colors.textMuted,
    fontSize: 13,
  },
  truncationBanner: {
    backgroundColor: colors.warningBg,
    borderWidth: 1,
    borderColor: colors.warning,
    borderRadius: radii.sm,
    padding: spacing.sm,
    marginTop: spacing.sm,
    marginBottom: spacing.sm,
  },
  truncationText: {
    color: colors.warning,
    fontSize: 12,
    fontWeight: "600",
  },
  loadMoreBtn: {
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.accent,
    borderRadius: radii.sm,
    paddingVertical: spacing.sm + 2,
    alignItems: "center",
    marginTop: spacing.xs,
    marginBottom: spacing.md,
  },
  loadMoreText: {
    color: colors.accent,
    fontSize: 13,
    fontWeight: "700",
  },
  row: {
    flexDirection: "row",
    paddingHorizontal: spacing.sm,
    paddingVertical: 2,
  },
  gutter: {
    width: 56,
    fontFamily: "Courier",
    fontSize: 11,
    color: colors.textDim,
  },
  code: {
    flex: 1,
    fontFamily: "Courier",
    fontSize: 12,
    color: colors.text,
  },
  wordAdd: {
    backgroundColor: colors.diffAddWordBg,
  },
  wordDel: {
    backgroundColor: colors.diffDelWordBg,
  },
});
