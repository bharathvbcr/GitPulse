/**
 * Shared memoized commit-ref index for all commit graph views (`CommitTable`
 * and `CommitGraphRail`), derived once from `graphStore.refs` and
 * `repoStore.tags`.
 *
 * It subscribes to the fine-grained field stores rather than the whole
 * `graphStore`/`repoStore`, so unrelated publishes (selection, loading flags,
 * branches) never even reach the memo check.
 */
import { derived } from "svelte/store";
import { createRefsByCommitStore } from "../graph/graphDecorations";
import { graphStore } from "./graphStore";
import { repoStore } from "./repoStore";

export const refsByCommitStore = createRefsByCommitStore(
  derived(graphStore.refs, (refs) => ({ refs })),
  derived(repoStore.tags, (tags) => ({ tags })),
);
