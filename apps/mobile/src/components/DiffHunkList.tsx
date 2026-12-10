import { useMemo } from "react";
import { StyleSheet, Text, View } from "react-native";
import { FlashList } from "@shopify/flash-list";
import {
  parseUnifiedDiffToFlatLines,
  type AnnotatedDiffLine,
} from "../diff/mobileDiff";
import type { DiffHunkFile } from "../protocol/types";
import { colors, fonts, radii, spacing } from "../theme/tokens";

export type DiffListRow =
  | {
      readonly kind: "file-header";
      readonly id: string;
      readonly path: string;
      readonly additions: number;
      readonly deletions: number;
    }
  | {
      readonly kind: "line";
      readonly id: string;
      readonly line: AnnotatedDiffLine;
    };

/**
 * Flattens diff files into a single virtualizable row stream (file headers +
 * parsed unified diff lines) for top-level `@shopify/flash-list` rendering.
 */
export function flattenDiffFiles(files: readonly DiffHunkFile[]): DiffListRow[] {
  const flattened: DiffListRow[] = [];
  for (const file of files) {
    flattened.push({
      kind: "file-header",
      id: `file-header:${file.path}`,
      path: file.path,
      additions: file.additions,
      deletions: file.deletions,
    });
    const lines = parseUnifiedDiffToFlatLines(file.path, file.unified_diff);
    for (const line of lines) {
      flattened.push({
        kind: "line",
        id: line.id,
        line,
      });
    }
  }
  return flattened;
}

export function DiffEmptyState() {
  return (
    <View style={styles.empty}>
      <Text style={styles.emptyText}>No uncommitted diff hunks in this session.</Text>
    </View>
  );
}

export function DiffRowItem({ row }: { row: DiffListRow }) {
  if (row.kind === "file-header") {
    return (
      <View style={styles.fileHeader}>
        <Text style={styles.filePath} numberOfLines={1}>
          {row.path}
        </Text>
        <Text style={styles.fileStats}>
          <Text style={styles.statAdd}>+{row.additions}</Text>
          <Text style={styles.statSep}> / </Text>
          <Text style={styles.statDel}>-{row.deletions}</Text>
        </Text>
      </View>
    );
  }

  return <DiffLineRow line={row.line} />;
}

export function DiffHunkList({ files }: { files: readonly DiffHunkFile[] }) {
  const rows = useMemo(() => flattenDiffFiles(files), [files]);

  if (rows.length === 0) {
    return <DiffEmptyState />;
  }

  return (
    <View style={styles.container}>
      <FlashList
        data={rows}
        keyExtractor={(item: DiffListRow) => item.id}
        renderItem={({ item }: { item: DiffListRow }) => <DiffRowItem row={item} />}
      />
    </View>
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
          : colors.surface;

  const prefix = line.type === "add" ? "+" : line.type === "del" ? "-" : " ";
  const lineNo =
    line.type === "hdr"
      ? "@@"
      : line.type === "del"
        ? String(line.oldNo ?? "")
        : line.type === "add"
          ? String(line.newNo ?? "")
          : String(line.newNo ?? line.oldNo ?? "");

  return (
    <View style={[styles.row, { backgroundColor: rowBg }]}>
      <Text
        style={[
          styles.gutter,
          line.type === "add" && styles.gutterAdd,
          line.type === "del" && styles.gutterDel,
        ]}
      >
        {lineNo}
      </Text>
      <Text
        style={[styles.code, line.type === "hdr" && styles.codeHdr]}
        numberOfLines={0}
      >
        {line.type !== "meta" && line.type !== "hdr" ? (
          <Text
            style={
              line.type === "add"
                ? styles.prefixAdd
                : line.type === "del"
                  ? styles.prefixDel
                  : undefined
            }
          >
            {prefix}
          </Text>
        ) : null}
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
  container: {
    flex: 1,
    backgroundColor: colors.bg,
    borderRadius: radii.md,
    borderWidth: 1,
    borderColor: colors.border,
    overflow: "hidden",
  },
  empty: {
    padding: spacing.lg,
    backgroundColor: colors.surface,
    borderRadius: radii.md,
    borderWidth: 1,
    borderColor: colors.border,
  },
  emptyText: {
    color: colors.textMuted,
    fontSize: 13,
  },
  fileHeader: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    gap: spacing.sm,
    backgroundColor: colors.surfaceElevated,
    borderTopWidth: 1,
    borderBottomWidth: 1,
    borderLeftWidth: 1,
    borderRightWidth: 1,
    borderColor: colors.border,
    borderTopLeftRadius: radii.md,
    borderTopRightRadius: radii.md,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm,
    marginTop: spacing.sm,
  },
  filePath: {
    flex: 1,
    flexShrink: 1,
    fontFamily: fonts.mono,
    fontSize: 12,
    fontWeight: "700",
    color: colors.text,
  },
  fileStats: {
    flexShrink: 0,
    fontFamily: fonts.mono,
    fontSize: 12,
    fontWeight: "700",
  },
  statAdd: {
    color: colors.success,
  },
  statSep: {
    color: colors.textDim,
  },
  statDel: {
    color: colors.danger,
  },
  row: {
    flexDirection: "row",
    paddingHorizontal: spacing.sm,
    paddingVertical: 3,
    borderLeftWidth: 1,
    borderRightWidth: 1,
    borderColor: colors.border,
  },
  gutter: {
    width: 40,
    paddingRight: spacing.sm,
    textAlign: "right",
    fontFamily: fonts.mono,
    fontSize: 11,
    color: colors.textDim,
  },
  gutterAdd: {
    color: colors.success,
  },
  gutterDel: {
    color: colors.danger,
  },
  code: {
    flex: 1,
    fontFamily: fonts.mono,
    fontSize: 12,
    lineHeight: 18,
    color: colors.text,
  },
  codeHdr: {
    color: colors.accent,
  },
  prefixAdd: {
    color: colors.success,
    fontWeight: "700",
  },
  prefixDel: {
    color: colors.danger,
    fontWeight: "700",
  },
  wordAdd: {
    backgroundColor: colors.diffAddWordBg,
  },
  wordDel: {
    backgroundColor: colors.diffDelWordBg,
  },
});
