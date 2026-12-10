import { normalizeSlotNode } from "../ui/slotRegistry";
import type { InstalledModView, ModsSnapshot } from "./types";

export const MOD_CHANGED_MESSAGE = "This mod changed; review it again";

/** One line naming what a slot contribution shows and, for a button, what it runs. */
export function describeSlotNode(node: unknown): string {
  const normalized = normalizeSlotNode(node);
  if (!normalized) {
    const rawKind =
      node && typeof node === "object" && !Array.isArray(node) && typeof (node as Record<string, unknown>).kind === "string"
        ? ((node as Record<string, unknown>).kind as string).trim()
        : "";
    return rawKind ? `invalid ${rawKind} (skipped)` : "invalid slot node (skipped)";
  }
  switch (normalized.kind) {
    case "text":
    case "badge":
      return `${normalized.kind} ${JSON.stringify(normalized.text)}`;
    case "button":
      return `button ${JSON.stringify(normalized.label)} runs ${normalized.actionId}`;
    case "progress":
      return `progress ${JSON.stringify(normalized.label)}`;
    case "divider":
    case "spacer":
      return normalized.kind;
  }
}

/**
 * Whether the mod the person was shown is still byte for byte what the app
 * holds now. A mod that is gone, or whose content hash differs, is not.
 */
export function unchangedSinceShown(shown: InstalledModView, fresh: ModsSnapshot): boolean {
  return fresh.mods.some(
    (m) => m.manifest.id === shown.manifest.id && m.contentSha256 === shown.contentSha256,
  );
}
