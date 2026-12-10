/**
 * Waylode CodeMirror 6 theme bridge.
 *
 * Maps Waylode's CSS custom properties from `src/app.css` onto CodeMirror's
 * editor surfaces, gutters, selection, search highlights, Git diff markers,
 * inline hunk expansion widgets, and blame annotations so light/dark and custom
 * themes apply automatically with zero hardcoded palette colors.
 */

import { EditorView } from "@codemirror/view";
import type { Extension } from "@codemirror/state";

export function createWaylodeTheme(): Extension {
  return EditorView.theme({
    "&": {
      height: "100%",
      backgroundColor: "rgb(var(--c-bg))",
      color: "rgb(var(--c-text))",
      fontFamily: "var(--font-mono)",
      fontSize: "inherit",
    },
    "&.cm-focused": {
      outline: "none",
    },
    ".cm-scroller": {
      fontFamily: "var(--font-mono)",
      lineHeight: "var(--gp-cm-line-height, 1.5)",
      overflow: "auto",
    },
    ".cm-content": {
      caretColor: "rgb(var(--c-accent))",
      padding: "4px 0",
    },
    ".cm-cursor, .cm-dropCursor": {
      borderLeftColor: "rgb(var(--c-accent))",
      borderLeftWidth: "2px",
    },
    "&.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground, .cm-selectionBackground, .cm-content ::selection":
      {
        backgroundColor: "rgb(var(--c-accent) / 0.22)",
      },
    ".cm-activeLine": {
      backgroundColor: "rgb(var(--c-surface) / 0.45)",
    },
    ".cm-line.cm-gp-selected-line": {
      backgroundColor: "rgb(var(--c-accent) / 0.14)",
      boxShadow: "inset 2px 0 0 rgb(var(--c-accent))",
    },
    ".cm-gutters": {
      backgroundColor: "rgb(var(--c-bg))",
      color: "rgb(var(--c-text-faint))",
      borderRight: "1px solid var(--gp-edge-soft)",
      userSelect: "none",
    },
    ".cm-activeLineGutter": {
      backgroundColor: "rgb(var(--c-surface) / 0.55)",
      color: "rgb(var(--c-text))",
    },
    ".cm-lineNumbers .cm-gutterElement": {
      padding: "0 10px 0 8px",
      minWidth: "44px",
      textAlign: "right",
      cursor: "pointer",
      fontSize: "var(--text-meta)",
    },
    ".cm-lineNumbers .cm-gutterElement:hover": {
      color: "rgb(var(--c-text))",
    },
    /* Search match marks (driven by CodeViewer's FindField) */
    ".cm-gp-search-match": {
      backgroundColor: "rgb(var(--c-warn) / 0.3)",
      borderRadius: "2px",
    },
    ".cm-gp-search-match-active": {
      backgroundColor: "rgb(var(--c-warn))",
      color: "rgb(var(--c-on-warn))",
      borderRadius: "2px",
    },
    /* Show whitespace markers */
    ".cm-gp-ws": {
      color: "rgb(var(--c-text-faint) / 0.7)",
    },
    /* Git diff gutter */
    ".cm-git-diff-gutter": {
      width: "12px",
    },
    ".cm-git-diff-gutter .cm-gutterElement": {
      display: "flex",
      alignItems: "center",
      justifyContent: "center",
      padding: "0",
      cursor: "pointer",
    },
    ".cm-git-diff-marker": {
      width: "4px",
      height: "100%",
      minHeight: "14px",
      borderRadius: "2px",
      transition: "transform 120ms ease, width 120ms ease",
    },
    ".cm-git-diff-gutter .cm-gutterElement:hover .cm-git-diff-marker": {
      width: "6px",
    },
    ".cm-git-diff-added": {
      backgroundColor: "rgb(var(--c-ok))",
    },
    ".cm-git-diff-modified": {
      backgroundColor: "rgb(var(--c-warn))",
    },
    ".cm-git-diff-deleted": {
      width: "0",
      height: "0",
      minHeight: "0",
      borderRadius: "0",
      borderTop: "4px solid transparent",
      borderBottom: "4px solid transparent",
      borderLeft: "6px solid rgb(var(--c-danger))",
    },
    ".cm-git-diff-staged": {
      boxShadow: "inset 0 0 0 1px rgb(var(--c-ok) / 0.85)",
      opacity: "0.85",
    },
    ".cm-git-diff-expanded": {
      width: "6px",
    },
    /* In-flow Git hunk expansion widget */
    ".cm-git-hunk-widget": {
      margin: "4px 12px 6px 4px",
      borderRadius: "var(--gp-r-sm)",
      border: "1px solid var(--gp-edge)",
      backgroundColor: "rgb(var(--c-surface))",
      overflow: "hidden",
      fontFamily: "var(--font-mono)",
      fontSize: "var(--text-meta)",
    },
    ".cm-git-hunk-header": {
      display: "flex",
      flexWrap: "wrap",
      alignItems: "center",
      justifyContent: "space-between",
      gap: "6px 8px",
      padding: "4px 8px",
      backgroundColor: "rgb(var(--c-surface-hover) / 0.7)",
      borderBottom: "1px solid var(--gp-edge-soft)",
      fontFamily: "var(--font-sans)",
      fontSize: "var(--text-micro)",
      color: "rgb(var(--c-text-muted))",
      userSelect: "none",
    },
    ".cm-git-hunk-title": {
      display: "flex",
      alignItems: "center",
      gap: "6px",
      minWidth: "0",
      flex: "1 1 180px",
      overflow: "hidden",
    },
    ".cm-git-hunk-title > span:last-child": {
      overflow: "hidden",
      textOverflow: "ellipsis",
      whiteSpace: "nowrap",
    },
    ".cm-git-hunk-badge": {
      padding: "1px 6px",
      borderRadius: "9999px",
      fontWeight: "600",
      fontSize: "var(--text-micro)",
      flexShrink: "0",
    },
    ".cm-git-hunk-badge-unstaged": {
      backgroundColor: "rgb(var(--c-warn) / 0.16)",
      color: "rgb(var(--c-warn))",
    },
    ".cm-git-hunk-badge-staged": {
      backgroundColor: "rgb(var(--c-ok) / 0.16)",
      color: "rgb(var(--c-ok))",
    },
    ".cm-git-hunk-actions": {
      display: "flex",
      alignItems: "center",
      gap: "4px",
      flexShrink: "0",
    },
    ".cm-git-hunk-btn": {
      padding: "2px 8px",
      borderRadius: "9999px",
      border: "1px solid var(--gp-edge)",
      backgroundColor: "rgb(var(--c-bg))",
      color: "rgb(var(--c-text))",
      fontSize: "var(--text-micro)",
      fontWeight: "500",
      cursor: "pointer",
    },
    ".cm-git-hunk-btn:hover": {
      borderColor: "rgb(var(--c-accent) / 0.65)",
      backgroundColor: "rgb(var(--c-surface-hover))",
    },
    ".cm-git-hunk-btn-stage": {
      color: "rgb(var(--c-ok))",
      borderColor: "rgb(var(--c-ok) / 0.4)",
    },
    ".cm-git-hunk-btn-unstage": {
      color: "rgb(var(--c-warn))",
      borderColor: "rgb(var(--c-warn) / 0.4)",
    },
    ".cm-git-hunk-btn-revert": {
      color: "rgb(var(--c-danger))",
      borderColor: "rgb(var(--c-danger) / 0.4)",
    },
    ".cm-git-hunk-body": {
      maxHeight: "260px",
      overflow: "auto",
      padding: "2px 0",
    },
    ".cm-git-hunk-row": {
      display: "flex",
      alignItems: "baseline",
      padding: "0 10px",
      whiteSpace: "pre",
      lineHeight: "1.45",
    },
    ".cm-git-hunk-row-del": {
      backgroundColor: "rgb(var(--c-danger) / 0.14)",
      color: "rgb(var(--c-text))",
    },
    ".cm-git-hunk-row-add": {
      backgroundColor: "rgb(var(--c-ok) / 0.14)",
      color: "rgb(var(--c-text))",
    },
    ".cm-git-hunk-row-ctx": {
      color: "rgb(var(--c-text-muted))",
    },
    ".cm-git-hunk-sign": {
      width: "16px",
      flexShrink: "0",
      userSelect: "none",
      fontWeight: "600",
    },
    ".cm-git-hunk-row-del .cm-git-hunk-sign": {
      color: "rgb(var(--c-danger))",
    },
    ".cm-git-hunk-row-add .cm-git-hunk-sign": {
      color: "rgb(var(--c-ok))",
    },
    /* Blame gutter */
    ".cm-git-blame-gutter": {
      width: "210px",
      borderRight: "1px solid var(--gp-edge-soft)",
      backgroundColor: "rgb(var(--c-surface) / 0.35)",
    },
    ".cm-git-blame-gutter .cm-gutterElement": {
      padding: "0 6px 0 4px",
      overflow: "hidden",
      whiteSpace: "nowrap",
      textOverflow: "ellipsis",
      fontSize: "var(--text-micro)",
      display: "flex",
      alignItems: "center",
      gap: "6px",
    },
    ".cm-git-blame-bar": {
      width: "3px",
      alignSelf: "stretch",
      flexShrink: "0",
      borderRadius: "1px",
    },
    ".cm-git-blame-hash": {
      fontFamily: "var(--font-mono)",
      color: "rgb(var(--c-accent))",
      flexShrink: "0",
    },
    ".cm-git-blame-author": {
      color: "rgb(var(--c-text-muted))",
      overflow: "hidden",
      textOverflow: "ellipsis",
      flex: "1 1 auto",
      minWidth: "0",
    },
    ".cm-git-blame-date": {
      color: "rgb(var(--c-text-faint))",
      flexShrink: "0",
    },
    ".cm-git-blame-repeat": {
      opacity: "0.35",
    },
    /* DevMap symbol pills */
    ".cm-gp-symbol-pills": {
      marginLeft: "12px",
      display: "inline-flex",
      alignItems: "center",
      gap: "4px",
      userSelect: "none",
      fontFamily: "var(--font-sans)",
      fontSize: "var(--text-micro)",
      verticalAlign: "middle",
    },
  });
}
