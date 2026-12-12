import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Platform,
  Pressable,
  StyleSheet,
  Text,
  View,
  type LayoutChangeEvent,
  type NativeScrollEvent,
  type NativeSyntheticEvent,
  type TextStyle,
} from "react-native";
import { FlashList, type FlashListRef } from "@shopify/flash-list";
import type { TerminalCursor, TerminalRow, TerminalSpan } from "@waylode/crypto";
import {
  resolveTerminalColor,
  TERMINAL_CURSOR_BG,
  TERMINAL_CURSOR_FG,
  TERMINAL_DEFAULT_BG,
  TERMINAL_DEFAULT_FG,
  type Vt100CombinedSnapshot,
} from "../terminal/vt100Bridge";

export interface NativeTerminalViewProps {
  readonly snapshot: Vt100CombinedSnapshot;
  readonly onResize?: (rows: number, cols: number) => void;
}

interface RenderedRowItem {
  readonly id: string;
  readonly row: TerminalRow;
  readonly isVisibleRow: boolean;
  readonly visibleRowIndex: number;
}

const FONT_SIZE = 12;
const LINE_HEIGHT = 18;
/** Approximate monospace advance width for 12pt Menlo/Courier/monospace. */
const CHAR_WIDTH = 7.3;
const VIEWPORT_PADDING_X = 12;
const VIEWPORT_PADDING_Y = 8;
const MONO_FONT = Platform.select({
  ios: "Menlo",
  android: "monospace",
  default: "monospace",
});

function buildSpanStyle(span: TerminalSpan): TextStyle {
  const fg = resolveTerminalColor(span.fg, TERMINAL_DEFAULT_FG);
  const bg = resolveTerminalColor(span.bg, TERMINAL_DEFAULT_BG);
  const resolvedFg = span.inverse ? bg : fg;
  const resolvedBg = span.inverse ? fg : span.bg.kind === "default" ? "transparent" : bg;
  return {
    color: resolvedFg,
    backgroundColor: resolvedBg,
    fontWeight: span.bold ? "700" : "400",
    fontStyle: span.italic ? "italic" : "normal",
    textDecorationLine: span.underline ? "underline" : "none",
    opacity: span.dim ? 0.6 : 1,
  };
}

function renderRowWithCursor(row: TerminalRow, cursor: TerminalCursor | null) {
  if (!cursor || !cursor.visible) {
    if (row.spans.length === 0) {
      return <Text style={styles.emptyLine}> </Text>;
    }
    return row.spans.map((span, idx) => (
      <Text key={idx} style={buildSpanStyle(span)}>
        {span.text}
      </Text>
    ));
  }

  const elements: React.ReactNode[] = [];
  let colOffset = 0;
  let cursorRendered = false;

  row.spans.forEach((span, idx) => {
    const startCol = colOffset;
    const endCol = colOffset + span.text.length;
    colOffset = endCol;

    if (!cursorRendered && cursor.col >= startCol && cursor.col < endCol) {
      cursorRendered = true;
      const splitIdx = cursor.col - startCol;
      const before = span.text.slice(0, splitIdx);
      const cell = span.text.slice(splitIdx, splitIdx + 1) || " ";
      const after = span.text.slice(splitIdx + 1);
      const style = buildSpanStyle(span);

      if (before) {
        elements.push(
          <Text key={`${idx}-b`} style={style}>
            {before}
          </Text>,
        );
      }
      elements.push(
        <Text key={`${idx}-c`} style={[style, styles.cursorCell]}>
          {cell}
        </Text>,
      );
      if (after) {
        elements.push(
          <Text key={`${idx}-a`} style={style}>
            {after}
          </Text>,
        );
      }
    } else {
      elements.push(
        <Text key={idx} style={buildSpanStyle(span)}>
          {span.text}
        </Text>,
      );
    }
  });

  if (!cursorRendered) {
    const padSpaces = Math.max(0, cursor.col - colOffset);
    if (padSpaces > 0) {
      elements.push(<Text key="pad">{" ".repeat(padSpaces)}</Text>);
    }
    elements.push(
      <Text key="cursor-tail" style={styles.cursorCell}>
        {" "}
      </Text>,
    );
  }

  return elements;
}

/**
 * Native virtualized VT100 terminal surface powered by `@shopify/flash-list`.
 *
 * Replaces the legacy `WebView` `<pre>` terminal with native styled monospace rows,
 * cursor highlighting, bounded scrollback virtualization, layout-driven PTY resize,
 * and a floating `↓ Jump to live` pill when inspecting scrollback.
 */
export function NativeTerminalView({ snapshot, onResize }: NativeTerminalViewProps) {
  const listRef = useRef<FlashListRef<RenderedRowItem>>(null);
  const [pinnedToLive, setPinnedToLive] = useState(true);
  const lastSizeRef = useRef<{ rows: number; cols: number }>({
    rows: snapshot.rows,
    cols: snapshot.cols,
  });
  const resizeTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const items = useMemo<RenderedRowItem[]>(() => {
    const combined: RenderedRowItem[] = [];
    for (let i = 0; i < snapshot.scrollbackRows.length; i += 1) {
      const row = snapshot.scrollbackRows[i]!;
      combined.push({
        id: `sb-${row.index}-${i}`,
        row,
        isVisibleRow: false,
        visibleRowIndex: -1,
      });
    }
    for (let i = 0; i < snapshot.visibleRows.length; i += 1) {
      const row = snapshot.visibleRows[i]!;
      combined.push({
        id: `vis-${i}`,
        row,
        isVisibleRow: true,
        visibleRowIndex: i,
      });
    }
    return combined;
  }, [snapshot.scrollbackRows, snapshot.visibleRows]);

  useEffect(() => {
    if (pinnedToLive && items.length > 0) {
      listRef.current?.scrollToEnd({ animated: false });
    }
  }, [items.length, snapshot.visibleRows, pinnedToLive]);

  useEffect(() => {
    return () => {
      if (resizeTimerRef.current !== null) {
        clearTimeout(resizeTimerRef.current);
      }
    };
  }, []);

  const handleLayout = useCallback(
    (event: LayoutChangeEvent) => {
      if (!onResize) return;
      const { width, height } = event.nativeEvent.layout;
      const usableW = Math.max(40, width - VIEWPORT_PADDING_X * 2);
      const usableH = Math.max(LINE_HEIGHT, height - VIEWPORT_PADDING_Y * 2);
      const cols = Math.max(20, Math.min(240, Math.floor(usableW / CHAR_WIDTH)));
      const rows = Math.max(6, Math.min(120, Math.floor(usableH / LINE_HEIGHT)));

      if (rows === lastSizeRef.current.rows && cols === lastSizeRef.current.cols) {
        return;
      }
      lastSizeRef.current = { rows, cols };
      if (resizeTimerRef.current !== null) {
        clearTimeout(resizeTimerRef.current);
      }
      resizeTimerRef.current = setTimeout(() => {
        resizeTimerRef.current = null;
        onResize(rows, cols);
      }, 120);
    },
    [onResize],
  );

  const handleScroll = useCallback((event: NativeSyntheticEvent<NativeScrollEvent>) => {
    const { contentOffset, contentSize, layoutMeasurement } = event.nativeEvent;
    const distanceFromBottom = contentSize.height - (contentOffset.y + layoutMeasurement.height);
    setPinnedToLive(distanceFromBottom <= LINE_HEIGHT * 2);
  }, []);

  const handleJumpToLive = useCallback(() => {
    setPinnedToLive(true);
    listRef.current?.scrollToEnd({ animated: true });
  }, []);

  const renderItem = useCallback(
    ({ item }: { item: RenderedRowItem }) => {
      const cursorForRow =
        item.isVisibleRow && item.visibleRowIndex === snapshot.cursor.row ? snapshot.cursor : null;
      return (
        <View style={styles.rowContainer}>
          <Text style={styles.rowText} selectable>
            {renderRowWithCursor(item.row, cursorForRow)}
          </Text>
        </View>
      );
    },
    [snapshot.cursor],
  );

  return (
    <View style={styles.viewport} onLayout={handleLayout}>
      <FlashList
        ref={listRef}
        data={items}
        keyExtractor={(item) => item.id}
        renderItem={renderItem}
        extraData={snapshot.cursor}
        contentContainerStyle={styles.listContent}
        onScroll={handleScroll}
        scrollEventThrottle={32}
        keyboardShouldPersistTaps="handled"
      />

      {!pinnedToLive && (
        <Pressable
          style={styles.jumpPill}
          onPress={handleJumpToLive}
          accessibilityRole="button"
          accessibilityLabel="Jump to live terminal output"
        >
          <Text style={styles.jumpPillIcon}>↓</Text>
          <Text style={styles.jumpPillText}>Jump to live</Text>
        </Pressable>
      )}
    </View>
  );
}

const styles = StyleSheet.create({
  viewport: {
    flex: 1,
    backgroundColor: TERMINAL_DEFAULT_BG,
  },
  listContent: {
    paddingHorizontal: VIEWPORT_PADDING_X,
    paddingVertical: VIEWPORT_PADDING_Y,
  },
  rowContainer: {
    minHeight: LINE_HEIGHT,
    justifyContent: "center",
  },
  rowText: {
    fontFamily: MONO_FONT,
    fontSize: FONT_SIZE,
    lineHeight: LINE_HEIGHT,
    color: TERMINAL_DEFAULT_FG,
    includeFontPadding: false,
  },
  emptyLine: {
    color: TERMINAL_DEFAULT_FG,
  },
  cursorCell: {
    backgroundColor: TERMINAL_CURSOR_BG,
    color: TERMINAL_CURSOR_FG,
    fontWeight: "700",
  },
  jumpPill: {
    position: "absolute",
    right: 12,
    bottom: 12,
    flexDirection: "row",
    alignItems: "center",
    gap: 6,
    backgroundColor: "rgba(17, 28, 45, 0.92)",
    borderWidth: 1,
    borderColor: "rgba(142, 213, 255, 0.35)",
    borderRadius: 999,
    paddingHorizontal: 12,
    paddingVertical: 6,
  },
  jumpPillIcon: {
    color: "#8ed5ff",
    fontSize: 12,
    fontWeight: "700",
  },
  jumpPillText: {
    color: "#d9e3fd",
    fontSize: 11,
    fontWeight: "600",
  },
});
