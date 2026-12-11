import { isFullyTrusted, needsExtension, type TrustPreview } from "./repositoryTrust";
import type { FolderPreview } from "./trustedFolders";

/**
 * What the sidebar says about how far a repository's approval reaches:
 *
 * - `extend`: an approval from before worktrees were covered, with siblings it
 *   leaves out.
 * - `inert`: no approval at all. The repository's own Git files name no program
 *   to run, so it opened for reading with nothing asked; what runs its code
 *   (staging, committing, stashing, scripts, agents, terminals) still needs one.
 * - `none`: nothing to say.
 */
export type TrustNoticeKind = "none" | "extend" | "inert";

export function trustNoticeKind(preview: TrustPreview): TrustNoticeKind {
  if (needsExtension(preview)) return "extend";
  if (preview.scope === "inert") return "inert";
  return "none";
}

/** The words of the `inert` notice. */
export const INERT_BANNER_TEXT =
  "Git and Waylode's read tools work in this repository, and nothing in its Git setup runs code. Staging, committing, stashing, scripts, agents and terminals need your approval.";

/**
 * Asks for the approval an inert repository lacks, and brings back what the
 * refusals had left out: the stash list, the operation probe and the last
 * fetch time, which are read with the same admission as a stage. Resolves to
 * whether the repository is now trusted; a decline changes nothing.
 */
export async function trustInertRepository(
  repo: string,
  deps: {
    trustRepo(path: string): Promise<string | null>;
    rehydrate(path: string): Promise<void>;
    inspect(path: string): Promise<TrustPreview>;
  },
): Promise<boolean> {
  const trusted = await deps.trustRepo(repo);
  if (trusted === null) return false;
  await deps.rehydrate(trusted);
  return isFullyTrusted(await deps.inspect(repo));
}

/**
 * Grants trust to an eligible parent folder of an inert repository via the
 * backend's native confirmation dialog, then re-inspects and rehydrates the
 * repository if the approval took effect.
 */
export async function trustInertParentFolder(
  repo: string,
  folder: Pick<FolderPreview, "path" | "identity">,
  deps: {
    grantFolder(path: string, expectedIdentity: string): Promise<boolean>;
    rehydrate(path: string): Promise<void>;
    inspect(path: string): Promise<TrustPreview>;
    announceGranted(path: string): void;
  },
): Promise<boolean> {
  const granted = await deps.grantFolder(folder.path, folder.identity);
  if (!granted) return false;
  const after = await deps.inspect(repo);
  if (!isFullyTrusted(after)) return false;
  await deps.rehydrate(after.path);
  deps.announceGranted(after.path);
  return true;
}
