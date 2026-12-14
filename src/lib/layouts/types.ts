/**
 * TypeScript mirrors of `src-tauri/src/user_config/layouts.rs` (`waylode-layout/1`).
 * Checked field-for-field by `scripts/check-coverage-types.mjs` and
 * `scripts/enum-variant-contract.test.ts`.
 */

export type LayoutSplitDirection = "horizontal" | "vertical";

export type PaneKind =
  | "terminal"
  | "diff"
  | "code"
  | "agents"
  | "kanban"
  | "tasks"
  | "browser";

export type LayoutSplitNode = {
  type: "split";
  direction: LayoutSplitDirection;
  ratio: number;
  first: LayoutNode;
  second: LayoutNode;
};

export type LayoutPaneNode = {
  type: "pane";
  id: string;
  kind: PaneKind;
  title?: string;
  cwd?: string;
  command?: string[];
  agent?: string;
  env?: Record<string, string>;
};

export type LayoutNode = LayoutSplitNode | LayoutPaneNode;

export interface LayoutDocument {
  schema: string;
  name: string;
  description?: string;
  root: LayoutNode;
}

export interface ExecutablePaneAction {
  pane_id: string;
  argv: string[];
  agent: string | null;
}

export type LayoutApplyVerdict =
  | { status: "allowed_structural" }
  | {
      status: "allowed_approved";
      sha256: string;
      actions: ExecutablePaneAction[];
    }
  | {
      status: "requires_consent";
      sha256: string;
      reason: string;
      actions: ExecutablePaneAction[];
    }
  | {
      status: "refused_by_gate";
      pane_id: string;
      reason: string;
    };

export interface RepoLayoutPreview {
  file: string;
  sha256: string;
  content: string;
  layouts: LayoutDocument[];
  has_executable: boolean;
  approved: boolean;
}

export interface UserLayoutEntry {
  file: string;
  layout: LayoutDocument;
  has_executable: boolean;
}

export interface LayoutListResult {
  user_layouts: UserLayoutEntry[];
  repo_preview: RepoLayoutPreview | null;
}

export interface LayoutApplyResult {
  layout: LayoutDocument;
  verdict: LayoutApplyVerdict;
}

export type LayoutSource = "user" | "repo";

export interface LayoutRef {
  readonly source: LayoutSource;
  readonly name: string;
}
