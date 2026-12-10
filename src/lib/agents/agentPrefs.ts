/**
 * Lightweight validators and preference types for the Agents surface.
 *
 * Kept outside `plane.ts` and `viewModel.ts` so `interfaceStore.ts` can
 * validate stored preferences at startup without pulling the Agents projection
 * engine or view-model search helpers into the startup bundle.
 */
export type AgentFilter = "all" | "attention" | "notifications" | "gaps" | "live" | "parallel";

export function isAgentFilter(value: unknown): value is AgentFilter {
  return (
    value === "all" ||
    value === "attention" ||
    value === "notifications" ||
    value === "gaps" ||
    value === "live" ||
    value === "parallel"
  );
}

export type AgentGroupMode = "auto" | "repo" | "flat";

export function isAgentGroupMode(value: unknown): value is AgentGroupMode {
  return value === "auto" || value === "repo" || value === "flat";
}
