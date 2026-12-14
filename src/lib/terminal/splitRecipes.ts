import { invoke } from "@tauri-apps/api/core";
import { writable } from "svelte/store";
import { isTauri } from "../platform";
import {
  clampSplitRatio,
  leaf,
  MAX_SPLIT_PANES,
  type SplitDirection,
  type SplitNode,
} from "./splitTree";
import type { TabKind, TerminalTab } from "./tabs";

export type RecipeTreeTemplate =
  | { readonly kind: "leaf"; readonly slot: number }
  | {
      readonly kind: "branch";
      readonly direction: SplitDirection;
      readonly ratio: number;
      readonly a: RecipeTreeTemplate;
      readonly b: RecipeTreeTemplate;
    };

export interface SplitRecipePaneSpec {
  readonly slot: number;
  readonly label: string;
  readonly launcher: TabKind;
  readonly initialCommand?: string;
}

export interface SavedSplitRecipe {
  readonly id: string;
  readonly name: string;
  readonly tree: RecipeTreeTemplate;
  readonly panes: readonly SplitRecipePaneSpec[];
  readonly createdAt: number;
}

export const MAX_SAVED_SPLIT_RECIPES = 24;

export interface SplitRecipesBackend {
  list(): Promise<unknown>;
  save(recipe: SavedSplitRecipe): Promise<unknown>;
  remove(id: string): Promise<unknown>;
  replaceAll(recipes: readonly SavedSplitRecipe[]): Promise<unknown>;
}

const tauriSplitRecipesBackend: SplitRecipesBackend = {
  async list() {
    if (!isTauri()) return [];
    return invoke<unknown>("cmd_terminal_list_recipes");
  },
  async save(recipe) {
    if (!isTauri()) return;
    await invoke("cmd_terminal_save_recipe", { recipe });
  },
  async remove(id) {
    if (!isTauri()) return;
    await invoke("cmd_terminal_delete_recipe", { id });
  },
  async replaceAll(recipes) {
    if (!isTauri()) return;
    await invoke("cmd_terminal_replace_recipes", { recipes });
  },
};

function isSupportedKind(kind: unknown): kind is TabKind {
  return typeof kind === "string" && kind.length > 0 && kind.length <= 32;
}

function sanitizeTemplate(node: unknown): RecipeTreeTemplate | null {
  if (!node || typeof node !== "object" || Array.isArray(node)) return null;
  const obj = node as Record<string, unknown>;
  if (obj.kind === "leaf") {
    if (typeof obj.slot !== "number" || !Number.isInteger(obj.slot) || obj.slot < 0 || obj.slot >= MAX_SPLIT_PANES) {
      return null;
    }
    return { kind: "leaf", slot: obj.slot };
  }
  if (obj.kind === "branch") {
    if (obj.direction !== "row" && obj.direction !== "col") return null;
    const a = sanitizeTemplate(obj.a);
    const b = sanitizeTemplate(obj.b);
    if (!a || !b) return null;
    return {
      kind: "branch",
      direction: obj.direction,
      ratio: clampSplitRatio(typeof obj.ratio === "number" ? obj.ratio : 0.5),
      a,
      b,
    };
  }
  return null;
}

export function sanitizeSavedSplitRecipes(raw: unknown): SavedSplitRecipe[] {
  if (!Array.isArray(raw)) return [];
  const out: SavedSplitRecipe[] = [];
  const seenIds = new Set<string>();
  for (const item of raw) {
    if (!item || typeof item !== "object" || Array.isArray(item)) continue;
    const obj = item as Record<string, unknown>;
    if (typeof obj.id !== "string" || !obj.id.trim() || seenIds.has(obj.id)) continue;
    if (typeof obj.name !== "string" || !obj.name.trim()) continue;
    const tree = sanitizeTemplate(obj.tree);
    if (!tree || !Array.isArray(obj.panes)) continue;
    const panes: SplitRecipePaneSpec[] = [];
    for (const p of obj.panes) {
      if (!p || typeof p !== "object" || Array.isArray(p)) continue;
      const pane = p as Record<string, unknown>;
      if (typeof pane.slot !== "number" || !Number.isInteger(pane.slot) || pane.slot < 0) continue;
      if (!isSupportedKind(pane.launcher)) continue;
      panes.push({
        slot: pane.slot,
        label: typeof pane.label === "string" && pane.label.trim() ? pane.label.trim().slice(0, 64) : pane.launcher,
        launcher: pane.launcher,
        ...(typeof pane.initialCommand === "string" && pane.initialCommand.trim()
          ? { initialCommand: pane.initialCommand.trim() }
          : {}),
      });
    }
    if (panes.length < 2) continue;
    seenIds.add(obj.id);
    out.push({
      id: obj.id,
      name: obj.name.trim().slice(0, 64),
      tree,
      panes,
      createdAt: typeof obj.createdAt === "number" && Number.isFinite(obj.createdAt) ? obj.createdAt : Date.now(),
    });
    if (out.length >= MAX_SAVED_SPLIT_RECIPES) break;
  }
  return out;
}

/**
 * Captures the current split group's tree geometry, pane labels, launchers, and
 * initial commands into a portable `SavedSplitRecipe`.
 */
export function captureSplitRecipe(
  name: string,
  root: SplitNode,
  tabs: readonly TerminalTab[],
): SavedSplitRecipe | null {
  const cleanName = name.trim().slice(0, 64);
  if (!cleanName) return null;
  const tabById = new Map(tabs.map((tab) => [tab.id, tab]));
  const panes: SplitRecipePaneSpec[] = [];

  function walk(node: SplitNode): RecipeTreeTemplate | null {
    if (node.kind === "leaf") {
      const tab = tabById.get(node.paneId);
      const slot = panes.length;
      if (slot >= MAX_SPLIT_PANES) return null;
      const launcher: TabKind = tab?.launcher === "file" || tab?.launcher === "browser" ? "shell" : (tab?.launcher ?? "shell");
      const label = (tab?.title || tab?.launchName || launcher).trim().slice(0, 64) || launcher;
      panes.push({
        slot,
        label,
        launcher,
        ...(tab?.initialCommand ? { initialCommand: tab.initialCommand } : {}),
      });
      return { kind: "leaf", slot };
    }
    const a = walk(node.a);
    const b = walk(node.b);
    if (!a || !b) return null;
    return {
      kind: "branch",
      direction: node.direction,
      ratio: clampSplitRatio(node.ratio),
      a,
      b,
    };
  }

  const tree = walk(root);
  if (!tree || panes.length < 2) return null;
  const id = `recipe-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 6)}`;
  return {
    id,
    name: cleanName,
    tree,
    panes,
    createdAt: Date.now(),
  };
}

/** Instantiates a `SplitNode` from a `RecipeTreeTemplate` and created pane IDs. */
export function materializeRecipeTree(
  template: RecipeTreeTemplate,
  paneIdsBySlot: readonly string[],
  mintBranchId: () => string,
): SplitNode | null {
  if (template.kind === "leaf") {
    const paneId = paneIdsBySlot[template.slot];
    return paneId ? leaf(paneId) : null;
  }
  const id = mintBranchId();
  const a = materializeRecipeTree(template.a, paneIdsBySlot, mintBranchId);
  const b = materializeRecipeTree(template.b, paneIdsBySlot, mintBranchId);
  if (!a || !b) return a ?? b;
  return {
    kind: "branch",
    id,
    direction: template.direction,
    ratio: clampSplitRatio(template.ratio),
    a,
    b,
  };
}

export function createSplitRecipesStore(
  backend: SplitRecipesBackend = tauriSplitRecipesBackend,
) {
  let list: SavedSplitRecipe[] = [];
  const { subscribe, set } = writable<SavedSplitRecipe[]>(list);

  function publish(next: SavedSplitRecipe[]) {
    list = next.slice(0, MAX_SAVED_SPLIT_RECIPES);
    set(list);
  }

  return {
    subscribe,
    getAll: () => list,
    async hydrate(): Promise<SavedSplitRecipe[]> {
      try {
        const raw = await backend.list();
        const clean = sanitizeSavedSplitRecipes(raw);
        publish(clean);
        return clean;
      } catch {
        return list;
      }
    },
    save(recipe: SavedSplitRecipe): void {
      const withoutDupName = list.filter((r) => r.name.toLowerCase() !== recipe.name.toLowerCase());
      publish([recipe, ...withoutDupName]);
      void backend.save(recipe).catch(() => {});
    },
    remove(id: string): void {
      publish(list.filter((r) => r.id !== id));
      void backend.remove(id).catch(() => {});
    },
    replaceAll(raw: unknown): SavedSplitRecipe[] {
      const clean = sanitizeSavedSplitRecipes(raw);
      publish(clean);
      void backend.replaceAll(clean).catch(() => {});
      return clean;
    },
    clear(): void {
      publish([]);
      void backend.replaceAll([]).catch(() => {});
    },
  };
}

export const splitRecipesStore = createSplitRecipesStore();
