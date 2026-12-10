/**
 * Thin desktop re-export over `@waylode/core/diff`.
 *
 * Single implementation shared between desktop and mobile.
 */
export {
  WORD_DIFF_CELL_BUDGET,
  WORD_DIFF_PAIR_HALO,
  annotateAround,
  annotateRange,
  annotateUnifiedDiff,
  classifyMetaLine,
  computeWordDiff,
  createParseCache,
  emptyDiffCopy,
  isImagePath,
  parseUnifiedDiff,
  replacementBlock,
  replacementBlockBounds,
  type AnnotatedDiffLine,
  type DiffChunkKind,
  type DiffSegment,
  type IntraLineDiff,
  type ParseCache,
  type ReplacementBlock,
} from "@waylode/core/diff";
