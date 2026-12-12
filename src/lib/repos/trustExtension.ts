import { writable } from "svelte/store";

/**
 * Announced when an approval is extended to a repository's worktrees.
 *
 * The offer and the rows that depend on it are no longer in one component.
 * The banner sits above the branch list so it cannot scroll out of sight,
 * while the worktree rows stay below it — and a grant made up there has to
 * reach them, or the panel keeps showing the gaps the grant just closed.
 *
 * `repoStore.refresh` cannot carry this. It re-hydrates a session under its
 * existing `generation`, and `generation` is what panels compare to tell a
 * stale response from a current one; nothing keyed on it re-runs, by design.
 * So the signal is its own thing rather than a bend in that one.
 *
 * A counter, not a flag: two extensions in one session are two events, and a
 * boolean that has to be reset has a window in which it is wrong.
 */
export const trustExtended = writable(0);

/** Call after a grant that actually widened what can be read. */
export function announceTrustExtended(): void {
  trustExtended.update((count) => count + 1);
}

/**
 * The checkout whose approval was just granted, with a counter so two grants of
 * one path are two events. Announced by `requestRepositoryTrust` itself, so a
 * grant made anywhere (the launch seam, a mutation's retry, a terminal's Trust
 * button, the sidebar) reaches the sidebar notice and the facets a refusal had
 * left out; before this only the banner's own button did.
 */
export const trustGranted = writable<{ path: string; count: number } | null>(null);

/** Call after an approval that now covers `path` was recorded. */
export function announceTrustGranted(path: string): void {
  trustGranted.update((last) => ({ path, count: (last?.count ?? 0) + 1 }));
}

/**
 * Announced when trust for `path` is revoked so preflight caches and
 * readiness banners drop stale trusted state immediately.
 */
export const trustRevoked = writable<{ path: string; count: number } | null>(null);

/** Call after trust for `path` was revoked. */
export function announceTrustRevoked(path: string): void {
  trustRevoked.update((last) => ({ path, count: (last?.count ?? 0) + 1 }));
}
