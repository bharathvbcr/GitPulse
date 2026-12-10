import type { InstalledModView, ModSlotNodeManifest, ModsSnapshot } from "./types";

export const MOD_CHANGED_MESSAGE = "This mod changed; review it again";

/** One line naming what a slot contribution shows and, for a button, what it runs. */
export function describeSlotNode(
  node: ModSlotNodeManifest | Readonly<Record<string, unknown>> | null | undefined,
): string {
  if (!node || typeof node !== "object") return "item";
  const record = node as Readonly<Record<string, unknown>>;
  const kind = typeof record.kind === "string" && record.kind.trim() !== "" ? record.kind : "item";
  const text = (key: string): string | null =>
    typeof record[key] === "string" && record[key] !== "" ? JSON.stringify(record[key]) : null;
  switch (kind) {
    case "text":
    case "badge":
      return [kind, text("text")].filter(Boolean).join(" ");
    case "button": {
      const action =
        typeof record.action_id === "string" && record.action_id.trim() !== ""
          ? record.action_id
          : typeof record.actionId === "string" && record.actionId.trim() !== ""
            ? record.actionId
            : "(none)";
      return [kind, text("label"), "runs " + action].filter(Boolean).join(" ");
    }
    case "progress":
      return [kind, text("label")].filter(Boolean).join(" ");
    default:
      return kind;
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
