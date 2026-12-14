import { isTauri } from "../platform";
import {
  spendApi,
  type PricingCatalogRefreshResult,
  type SpendScope,
  type SpendSummary,
  type WorktreeSpendRow,
} from "./spendHud";

function normalizePath(p: string): string {
  return p.replace(/[\\/]+$/, "");
}

class SpendStore {
  summary = $state<SpendSummary | null>(null);
  repoPath = $state<string | null>(null);
  scope = $state<SpendScope>("today");
  loading = $state(false);
  refreshingPricing = $state(false);
  pricingNotice = $state<string | null>(null);
  error = $state<string | null>(null);

  private fetchSeq = 0;

  setScope(next: SpendScope) {
    this.scope = next;
  }

  async refresh(repo: string | null): Promise<SpendSummary | null> {
    this.repoPath = repo;
    if (!repo) {
      this.summary = null;
      this.error = null;
      return null;
    }
    if (!isTauri()) return this.summary;
    const mine = ++this.fetchSeq;
    this.loading = true;
    try {
      const next = await spendApi.summary(repo);
      if (mine === this.fetchSeq) {
        this.summary = next;
        this.error = null;
      }
      return next;
    } catch (err) {
      if (mine === this.fetchSeq) {
        this.error = err instanceof Error ? err.message : String(err);
      }
      return null;
    } finally {
      if (mine === this.fetchSeq) {
        this.loading = false;
      }
    }
  }

  /**
   * Strictly opt-in, explicitly user-triggered catalog refresh.
   * Updates `models-pricing-cache.json` after backend schema v1 validation,
   * then re-fetches the active repository spend summary.
   */
  async refreshPricing(sourceUrl?: string | null): Promise<PricingCatalogRefreshResult | null> {
    if (!isTauri() || this.refreshingPricing) return null;
    this.refreshingPricing = true;
    this.error = null;
    this.pricingNotice = null;
    try {
      const result = await spendApi.refreshPricing(sourceUrl);
      this.pricingNotice = `Updated ${result.model_count} models`;
      if (this.repoPath) {
        await this.refresh(this.repoPath);
      }
      return result;
    } catch (err) {
      this.error = err instanceof Error ? err.message : String(err);
      return null;
    } finally {
      this.refreshingPricing = false;
    }
  }

  spendForWorktree(worktreePath: string | null | undefined): WorktreeSpendRow | null {
    if (!worktreePath || !this.summary) return null;
    const target = normalizePath(worktreePath);
    for (const row of this.summary.worktrees) {
      if (normalizePath(row.worktree_path) === target) {
        return row;
      }
    }
    return null;
  }

  reset() {
    this.fetchSeq++;
    this.summary = null;
    this.repoPath = null;
    this.scope = "today";
    this.loading = false;
    this.refreshingPricing = false;
    this.pricingNotice = null;
    this.error = null;
  }
}

export const spendStore = new SpendStore();
