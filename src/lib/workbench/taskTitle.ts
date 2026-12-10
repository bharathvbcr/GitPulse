/**
 * Lightweight title sanitizer shared by `taskTabs.ts` and `taskDelete.ts`.
 *
 * Kept outside `taskDelete.ts` so `RepoTabBar.svelte` -> `taskTabs.ts` does not
 * pull `taskDelete.ts`, `taskActions.ts`, and `workbench/client.ts` into the
 * startup bundle.
 */
export function displayTitle(title: unknown, cap = 80): string {
  if (typeof title !== "string") return "(untitled)";
  const cleaned = title.replace(/[\u0000-\u001F\u007F]/g, " ").replace(/\s+/g, " ").trim();
  if (!cleaned) return "(untitled)";
  if (!Number.isFinite(cap) || cap < 8) return cleaned.slice(0, 8);
  return cleaned.length > cap ? `${cleaned.slice(0, cap - 1)}…` : cleaned;
}
