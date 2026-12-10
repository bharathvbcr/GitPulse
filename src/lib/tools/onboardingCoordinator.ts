/**
 * Single-slot coordinator for onboarding surfaces rendered at LAYERS.TOUR.
 *
 * At most one onboarding surface (`tour`, `coach-mark`, or `setup-wizard`) may
 * hold the active slot at any time:
 * - Passive tips (`coach-mark`) only acquire the slot when it is free.
 * - User-initiated flows (`tour`, `setup-wizard`) preempt `coach-mark`
 *   immediately and restore any previously open high-priority flow when closed.
 */
import { writable, type Readable } from "svelte/store";

export type OnboardingSlot = "tour" | "coach-mark" | "setup-wizard";

export interface OnboardingCoordinatorState {
  active: OnboardingSlot | null;
  ownerId: string | null;
}

interface SlotEntry {
  slot: OnboardingSlot;
  ownerId: string | null;
}

export interface OnboardingCoordinator extends Readable<OnboardingCoordinatorState> {
  claim(slot: OnboardingSlot, ownerId?: string | null): boolean;
  release(slot: OnboardingSlot, ownerId?: string | null): void;
  reset(): void;
}

const EMPTY_STATE: OnboardingCoordinatorState = { active: null, ownerId: null };

export function createOnboardingCoordinator(): OnboardingCoordinator {
  let state: OnboardingCoordinatorState = { ...EMPTY_STATE };
  let stack: SlotEntry[] = [];
  const { subscribe, set } = writable<OnboardingCoordinatorState>(state);

  function publish() {
    const top = stack[stack.length - 1];
    state = top ? { active: top.slot, ownerId: top.ownerId } : { ...EMPTY_STATE };
    set(state);
  }

  return {
    subscribe,
    claim(slot: OnboardingSlot, ownerId: string | null = null): boolean {
      const top = stack[stack.length - 1];

      if (slot === "coach-mark") {
        if (!top) {
          stack = [{ slot, ownerId }];
          publish();
          return true;
        }
        if (top.slot === "coach-mark" && top.ownerId === ownerId) {
          return true;
        }
        return false;
      }

      // High-priority user-initiated flows (`tour`, `setup-wizard`) preempt
      // any passive coach mark and move to the top of the stack.
      stack = stack.filter((entry) => entry.slot !== "coach-mark" && entry.slot !== slot);
      stack.push({ slot, ownerId });
      publish();
      return true;
    },
    release(slot: OnboardingSlot, ownerId: string | null = null): void {
      const next = stack.filter((entry) => {
        if (entry.slot !== slot) return true;
        if (ownerId !== null && entry.ownerId !== ownerId) return true;
        return false;
      });
      if (next.length === stack.length) return;
      stack = next;
      publish();
    },
    reset(): void {
      stack = [];
      publish();
    },
  };
}

export const onboardingCoordinator = createOnboardingCoordinator();
