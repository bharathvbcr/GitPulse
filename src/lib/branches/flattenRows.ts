import type { BranchFolder, BranchInfo, BranchSection, TagInfo } from "./types";
import { uniqueKeyAllocator } from "../ui/eachKeys";

export interface SectionHeaderRow {
  kind: "section-header";
  depth: 0;
  /** Section object carried alongside its id so renderers skip a lookup pass. */
  section: BranchSection;
  sectionId: string;
  key: string;
}

export interface FolderHeaderRow {
  kind: "folder-header";
  depth: number;
  sectionId: string;
  folderId: string;
  folder: BranchFolder;
  key: string;
}

export interface BranchRow {
  kind: "branch";
  depth: number;
  branch: BranchInfo;
  key: string;
}

export interface TagRow {
  kind: "tag";
  depth: 0;
  tag: TagInfo;
  key: string;
}

export interface SectionExpandRow {
  kind: "section-expand";
  depth: 0;
  sectionId: string;
  section: BranchSection;
  shownCount: number;
  totalCount: number;
  hiddenCount: number;
  key: string;
}

export type FlatRow = SectionHeaderRow | FolderHeaderRow | BranchRow | TagRow | SectionExpandRow;

/** Default maximum branch rows emitted for an expanded remote section before showing an expansion footer. */
export const REMOTE_PREVIEW_LIMIT = 50;

export interface FlattenRowsOptions {
  /**
   * Maximum branch rows emitted for an expanded remote section before emitting
   * a `section-expand` row. Pass `null` or `Infinity` to bypass the preview cap
   * (e.g. while a text search filter is active). Defaults to `REMOTE_PREVIEW_LIMIT` (50).
   */
  remotePreviewLimit?: number | null;
  /** Remote section IDs explicitly expanded by the user beyond the preview cap. */
  expandedRemoteSections?: ReadonlySet<string>;
}

/** Mirrors BranchList's collapsed-state lookup (folders pass kind "local"). */
export type CollapsedLookup = (id: string, kind: BranchSection["kind"]) => boolean;

export interface FolderToggle {
  /** False when no section or folder exists for expand/collapse to change. */
  enabled: boolean;
  /** The action that changes the tree. Stays "expand" when disabled so the chip does not disappear. */
  action: "expand" | "collapse";
}

/**
 * Header fold control. Walks the same sections and folders expandAll and
 * collapseAll write, through the list's own collapsed lookup. Any closed
 * node means Expand; every node open means Collapse.
 */
export function folderToggleAction(
  sections: readonly BranchSection[],
  isCollapsed: CollapsedLookup,
): FolderToggle {
  let nodes = 0;
  let anyCollapsed = false;
  const visit = (id: string, kind: BranchSection["kind"]) => {
    nodes += 1;
    if (isCollapsed(id, kind)) anyCollapsed = true;
  };
  const walk = (folders: readonly BranchFolder[]) => {
    for (const folder of folders) {
      visit(folder.id, "local");
      walk(folder.folders);
    }
  };
  for (const section of sections) {
    visit(section.id, section.kind);
    walk(section.folders);
  }
  if (nodes === 0) return { enabled: false, action: "expand" };
  return { enabled: true, action: anyCollapsed ? "expand" : "collapse" };
}

/**
 * Flattens grouped sections into render-order rows for the sidebar's single
 * shared scroller. Collapsed sections/folders contribute only their header
 * row. Keys are deterministic section/folder/name prefixes; uniqueness within
 * a section is usually unique from git; collisions are suffix-disambiguated.
 */
export function flattenRows(
  sections: BranchSection[],
  isCollapsed: CollapsedLookup,
  options: FlattenRowsOptions = {}
): FlatRow[] {
  const rows: FlatRow[] = [];
  // Git names are unique within a section in healthy data; synthetic or buggy
  // listings still used to emit duplicate keys and crash BranchList's each.
  const key = uniqueKeyAllocator();
  const rawLimit = options.remotePreviewLimit;
  const previewLimit =
    rawLimit === null ? Infinity : rawLimit === undefined ? REMOTE_PREVIEW_LIMIT : rawLimit;
  const expandedRemoteSections = options.expandedRemoteSections;

  const pushFolders = (
    folders: BranchFolder[],
    depth: number,
    sectionId: string,
    budget: { remaining: number; capped: boolean; emitted: number }
  ): void => {
    for (const folder of folders) {
      if (budget.remaining <= 0) {
        budget.capped = true;
        return;
      }
      rows.push({
        kind: "folder-header",
        depth,
        sectionId,
        folderId: folder.id,
        folder,
        key: key(`f:${folder.id}`),
      });
      if (isCollapsed(folder.id, "local")) continue;
      pushFolders(folder.folders, depth + 1, sectionId, budget);
      if (budget.capped) return;
      for (const branch of folder.branches) {
        if (budget.remaining <= 0) {
          budget.capped = true;
          return;
        }
        rows.push({
          kind: "branch",
          depth: depth + 1,
          branch,
          key: key(`b:${sectionId}:${branch.name}`),
        });
        budget.remaining -= 1;
        budget.emitted += 1;
      }
    }
  };

  for (const section of sections) {
    rows.push({
      kind: "section-header",
      depth: 0,
      section,
      sectionId: section.id,
      key: key(`s:${section.id}`),
    });
    if (isCollapsed(section.id, section.kind)) continue;
    if (section.kind === "tags") {
      for (const tag of section.tags) {
        rows.push({ kind: "tag", depth: 0, tag, key: key(`t:${tag.name}`) });
      }
      continue;
    }
    const isBoundedRemote =
      section.kind === "remote" &&
      Number.isFinite(previewLimit) &&
      previewLimit >= 0 &&
      !expandedRemoteSections?.has(section.id);
    const budget = {
      remaining: isBoundedRemote ? previewLimit : Infinity,
      capped: false,
      emitted: 0,
    };
    pushFolders(section.folders, 0, section.id, budget);
    if (!budget.capped) {
      for (const branch of section.branches) {
        if (budget.remaining <= 0) {
          budget.capped = true;
          break;
        }
        rows.push({ kind: "branch", depth: 0, branch, key: key(`b:${section.id}:${branch.name}`) });
        budget.remaining -= 1;
        budget.emitted += 1;
      }
    }
    if (budget.capped) {
      const totalCount = section.totalCount ?? section.branchCount;
      rows.push({
        kind: "section-expand",
        depth: 0,
        sectionId: section.id,
        section,
        shownCount: budget.emitted,
        totalCount,
        hiddenCount: Math.max(0, totalCount - budget.emitted),
        key: key(`e:${section.id}`),
      });
    }
  }
  return rows;
}
