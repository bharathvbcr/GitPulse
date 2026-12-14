/**
 * Progressive disclosure scheduler for contextual, milestone-triggered tips.
 *
 * Replaces permanent first-run banners and always-on coach marks with a single
 * non-blocking surface that:
 * - Shows zero tips on clean launch until the user reaches a real milestone.
 * - Shows at most one contextual tip at a time (never stacks overlays).
 * - Shows each milestone at most once per session.
 * - Permanently respects dismissal state stored in `interfaceStore.seenCoachMarks`.
 */
import { writable, get, type Readable } from "svelte/store";
import { interfaceStore } from "../stores/interfaceStore";

export type DisclosureMilestoneId =
  | "multi-repo-fleet"
  | "terminal-agents"
  | "tools-setup"
  | "coach-palette";

export interface DisclosureTip {
  readonly id: DisclosureMilestoneId;
  readonly storageKey: string;
  readonly title: string;
  readonly description: string;
  readonly shortcut?: string;
}

export const DISCLOSURE_TIPS: Readonly<Record<DisclosureMilestoneId, DisclosureTip>> = {
  "multi-repo-fleet": {
    id: "multi-repo-fleet",
    storageKey: "disclosure:multi-repo-fleet",
    title: "Track multiple repositories with Fleet",
    description:
      "You have multiple repositories open. Enable Fleet to monitor status, sync, and worktrees across every repository in one overview.",
  },
  "terminal-agents": {
    id: "terminal-agents",
    storageKey: "disclosure:terminal-agents",
    title: "Unlock AI coding agents",
    description:
      "Enable Agents & Mavi or switch to Full Agentic to launch Claude, Codex, Manvi, and other AI CLIs directly from the terminal dock.",
  },
  "tools-setup": {
    id: "tools-setup",
    storageKey: "disclosure:tools-setup",
    title: "DevCouncil & Manvi setup",
    description:
      "Install DevCouncil (DevMap + Analysis suite) and Manvi in one step, or connect Claude Code, Codex, and Cursor to Waylode's MCP server — core Git works without either.",
  },
  "coach-palette": {
    id: "coach-palette",
    storageKey: "coach-palette",
    title: "Command palette",
    description:
      "Press ⌘K anytime to search files, switch branches, run git commands, or jump to commits.",
    shortcut: "⌘K",
  },
};

export interface DisclosureState {
  readonly activeTip: DisclosureTip | null;
}

export interface ProgressiveDisclosureDeps {
  isDismissed?: (storageKey: string) => boolean;
  markDismissed?: (storageKey: string) => void;
  /** Returns true when another modal/tour overlay owns focus and tips must stay hidden. */
  isSuppressed?: () => boolean;
}

export interface ProgressiveDisclosureStore extends Readable<DisclosureState> {
  /**
   * Attempts to show the contextual tip for `milestone`.
   * Returns `true` if the tip became active, or `false` if suppressed, already
   * shown this session, permanently dismissed, or another tip is currently active.
   */
  triggerMilestone(milestone: DisclosureMilestoneId): boolean;
  /** Permanently dismisses the currently active tip (or a specific milestone). */
  dismiss(milestone?: DisclosureMilestoneId): void;
  /** Hides the active tip without permanently dismissing it (e.g. when a tour opens). */
  clearActive(): void;
  /** Test seam: resets per-session state. */
  resetSession(): void;
}

export function createProgressiveDisclosure(
  deps: ProgressiveDisclosureDeps = {},
): ProgressiveDisclosureStore {
  const isDismissed =
    deps.isDismissed ??
    ((key: string) => Boolean(get(interfaceStore).seenCoachMarks?.[key]));
  const markDismissed =
    deps.markDismissed ?? ((key: string) => interfaceStore.dismissCoachMark(key));
  const isSuppressed = deps.isSuppressed ?? (() => false);

  const shownThisSession = new Set<DisclosureMilestoneId>();
  const state = writable<DisclosureState>({ activeTip: null });

  return {
    subscribe: state.subscribe,
    triggerMilestone(milestone: DisclosureMilestoneId): boolean {
      const tip = DISCLOSURE_TIPS[milestone];
      if (!tip) return false;
      if (isSuppressed()) return false;
      if (shownThisSession.has(milestone)) return false;
      if (isDismissed(tip.storageKey)) return false;
      // Never stack: at most one contextual tip may be visible at a time.
      if (get(state).activeTip !== null) return false;
      shownThisSession.add(milestone);
      state.set({ activeTip: tip });
      return true;
    },
    dismiss(milestone?: DisclosureMilestoneId): void {
      const current = get(state).activeTip;
      const target = milestone ? DISCLOSURE_TIPS[milestone] : current;
      if (!target) return;
      shownThisSession.add(target.id);
      markDismissed(target.storageKey);
      if (current?.id === target.id) {
        state.set({ activeTip: null });
      }
    },
    clearActive(): void {
      if (get(state).activeTip !== null) {
        state.set({ activeTip: null });
      }
    },
    resetSession(): void {
      shownThisSession.clear();
      state.set({ activeTip: null });
    },
  };
}

export const progressiveDisclosure = createProgressiveDisclosure();
