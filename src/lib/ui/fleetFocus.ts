import { writable } from "svelte/store";

export type FleetSection = "repositories" | "machines";

export interface FleetFocus {
  section: FleetSection;
  runnerId?: string;
}

function createFleetFocusStore() {
  const { subscribe, set } = writable<FleetFocus>({ section: "repositories" });

  return {
    subscribe,
    open(section: FleetSection, runnerId?: string) {
      set({ section, ...(runnerId ? { runnerId } : {}) });
    },
    reset() {
      set({ section: "repositories" });
    },
  };
}

export const fleetFocus = createFleetFocusStore();
