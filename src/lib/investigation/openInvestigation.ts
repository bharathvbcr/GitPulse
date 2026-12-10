/**
 * Single deep-link entry point into History → Investigate from BlameViewer,
 * FileHistoryMenu, ContentSearch, or anywhere else in the workspace.
 */
import { get } from "svelte/store";
import { currentRepoPath, repoStore } from "../stores/repoStore";
import { interfaceStore } from "../stores/interfaceStore";
import { investigationStore } from "./investigationStore";
import type { InvestigationSeed } from "./types";

export function openInvestigation(seed: InvestigationSeed, repoPath?: string | null): void {
  const targetRepo = repoPath ?? get(currentRepoPath);
  interfaceStore.setGlobalSurface("repository");
  repoStore.setActiveTab("history", "investigate");
  if (targetRepo) {
    investigationStore.seed(targetRepo, seed);
  }
}
