import type {
  BranchFolder,
  BranchInfo,
  BranchSection,
  RemoteBranchPagination,
  TagInfo,
} from "./types";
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

export interface SectionPagerRow {
  kind: "section-pager";
  depth: 0;
  sectionId: string;
  remoteName: string;
  loadedCount: number;
  totalCount: number;
  remainingCount: number;
  loadingMore: boolean;
  error: string | null;
  key: string;
}

export type FlatRow = SectionHeaderRow | FolderHeaderRow | BranchRow | TagRow | SectionPagerRow;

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
  remotePagination?: Readonly<Record<string, RemoteBranchPagination>>,
  hidePagers: boolean = false,
): FlatRow[] {
  const rows: FlatRow[] = [];
  // Git names are unique within a section in healthy data; synthetic or buggy
  // listings still used to emit duplicate keys and crash BranchList's each.
  const key = uniqueKeyAllocator();

  const pushFolders = (folders: BranchFolder[], depth: number, sectionId: string): void => {
    for (const folder of folders) {
      rows.push({
        kind: "folder-header",
        depth,
        sectionId,
        folderId: folder.id,
        folder,
        key: key(`f:${folder.id}`),
      });
      if (isCollapsed(folder.id, "local")) continue;
      pushFolders(folder.folders, depth + 1, sectionId);
      for (const branch of folder.branches) {
        rows.push({
          kind: "branch",
          depth: depth + 1,
          branch,
          key: key(`b:${sectionId}:${branch.name}`),
        });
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
    pushFolders(section.folders, 0, section.id);
    for (const branch of section.branches) {
      rows.push({ kind: "branch", depth: 0, branch, key: key(`b:${section.id}:${branch.name}`) });
    }
    if (!hidePagers && section.kind === "remote" && section.remoteName && remotePagination) {
      const page = remotePagination[section.remoteName];
      if (page && (page.hasMore || page.loadingMore || page.error)) {
        rows.push({
          kind: "section-pager",
          depth: 0,
          sectionId: section.id,
          remoteName: section.remoteName,
          loadedCount: page.loadedCount,
          totalCount: page.totalCount,
          remainingCount: Math.max(0, page.totalCount - page.loadedCount),
          loadingMore: page.loadingMore,
          error: page.error,
          key: key(`p:${section.id}`),
        });
      }
    }
  }
  return rows;
}
