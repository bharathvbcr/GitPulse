import type { BlameOptions } from "../files/types";

export interface FileHistoryOptions {
  revision?: string | null;
  max_commits?: number | null;
  skip?: number | null;
  follow?: boolean;
}

export interface FileHistoryEntry {
  id: string;
  short_id: string;
  author_name: string;
  author_email: string;
  timestamp: number;
  summary: string;
  path: string;
  previous_path?: string;
  status: string;
}

export interface FileHistoryReport {
  entries: FileHistoryEntry[];
  has_more: boolean;
  truncated: boolean;
  truncated_reason: string | null;
  revision: string;
}

export interface LineHistoryOptions {
  revision?: string | null;
  max_commits?: number | null;
  skip?: number | null;
}

export interface LineHistoryEntry {
  id: string;
  short_id: string;
  author_name: string;
  author_email: string;
  timestamp: number;
  summary: string;
  patch: string;
  patch_clipped: boolean;
}

export interface LineHistoryReport {
  entries: LineHistoryEntry[];
  file_path: string;
  start_line: number;
  end_line: number;
  has_more: boolean;
  truncated: boolean;
  truncated_reason: string | null;
  revision: string;
}

export type PickaxeMode = "string" | "regex";

export interface PickaxeOptions {
  mode?: PickaxeMode;
  ignore_case?: boolean;
  file_path?: string | null;
  revision?: string | null;
  max_commits?: number | null;
  skip?: number | null;
}

export interface PickaxeFileChange {
  status: string;
  path: string;
  previous_path?: string;
}

export interface PickaxeHit {
  id: string;
  short_id: string;
  author_name: string;
  author_email: string;
  timestamp: number;
  summary: string;
  files: PickaxeFileChange[];
}

export interface PickaxeReport {
  hits: PickaxeHit[];
  mode: PickaxeMode;
  pattern: string;
  has_more: boolean;
  truncated: boolean;
  truncated_reason: string | null;
  revision: string;
}

export type InvestigationMode =
  | "pickaxe_s"
  | "pickaxe_g"
  | "file_history"
  | "line_history"
  | "blame";

export type InspectorTab = "diff" | "blame";

export interface NormalizedBlameFlags {
  ignore_whitespace: boolean;
  detect_moved: boolean;
  detect_copied: boolean;
  ignore_revs_file: string;
}

export interface InvestigationStep {
  id: string;
  mode: InvestigationMode;
  query: string;
  filePath: string;
  revision: string;
  lineStart: number;
  lineEnd: number;
  ignoreCase: boolean;
  followRenames: boolean;
  blameFlags: NormalizedBlameFlags;
  selectedCommitId: string | null;
  selectedPath: string | null;
  inspectorTab: InspectorTab;
  label: string;
  createdAt: number;
}

export interface InvestigationSeed {
  mode?: InvestigationMode;
  query?: string;
  filePath?: string;
  revision?: string | null;
  lineStart?: number | null;
  lineEnd?: number | null;
  ignoreCase?: boolean;
  followRenames?: boolean;
  blameOptions?: BlameOptions;
  selectedCommitId?: string | null;
  inspectorTab?: InspectorTab;
  autoRun?: boolean;
}
