/**
 * Shared memoized commit-ref index for all commit graph views (`CommitTable`
 * and `CommitGraphRail`), derived once from `graphStore.refs` and
 * `repoStore.tags`.
 */
import { createRefsByCommitStore } from "../graph/graphDecorations";
import { graphStore } from "./graphStore";
import { repoStore } from "./repoStore";

export const refsByCommitStore = createRefsByCommitStore(graphStore, repoStore);
