import type { BranchInfo, TagList } from "../../branches/types";
import type { RepoOperation } from "../../repos/operation";
import type {
  IpcError,
  OpenOrActivateRepoPayload,
  RefreshRepoBundlePayload,
  RepoMetadataBundle,
  RepoSnapshotBundle,
  ResolvedRepoBatchEntry,
} from "../../repos/hydration";
import type { StashList } from "../../repos/stash";
import type { FileStatus, ResolvedRepo } from "../../repos/storeTypes";
import type {
  CommitGraphBundleRequest,
  CommitGraphPayload,
  InvokeFn,
  InvokeOptions,
} from "../graphStore";

function toInlineIpcError(err: unknown): IpcError {
  if (err && typeof err === "object" && "kind" in err && "message" in err) {
    return err as IpcError;
  }
  return {
    kind: "unclassified",
    message: err instanceof Error ? err.message : String(err),
  };
}

async function readMetadataBundle(
  baseInvoke: InvokeFn,
  repoPath: string,
): Promise<RepoMetadataBundle> {
  const [tagsRes, opRes, stashRes, fetchRes] = await Promise.allSettled([
    baseInvoke<TagList>("cmd_list_tags", { repoPath }),
    baseInvoke<RepoOperation | null>("cmd_repo_operation", { repoPath }),
    baseInvoke<StashList>("cmd_stash_list", { repoPath }),
    baseInvoke<number | null>("cmd_last_fetch_at", { repoPath }),
  ]);

  return {
    tags: tagsRes.status === "fulfilled" ? tagsRes.value : null,
    tags_failed: tagsRes.status === "rejected",
    operation: opRes.status === "fulfilled" ? opRes.value : null,
    operation_probe_failed: opRes.status === "rejected",
    stash: stashRes.status === "fulfilled" ? stashRes.value : null,
    stash_failed: stashRes.status === "rejected",
    fetched_at: fetchRes.status === "fulfilled" ? fetchRes.value : null,
  };
}

async function readSnapshotBundle(
  baseInvoke: InvokeFn,
  repoPath: string,
  facet: "status" | "branches" | "metadata" | "all",
  options?: InvokeOptions,
): Promise<RepoSnapshotBundle> {
  if (facet === "status") {
    const statuses = await baseInvoke<FileStatus[]>("cmd_get_status", { repoPath }, options);
    return { statuses, branches: null, metadata: null };
  }
  if (facet === "branches") {
    const branches = await baseInvoke<BranchInfo[]>("cmd_list_branches", { repoPath });
    return { statuses: null, branches, metadata: null };
  }
  if (facet === "metadata") {
    const metadata = await readMetadataBundle(baseInvoke, repoPath);
    return { statuses: null, branches: null, metadata };
  }

  const [statuses, branches, metadata] = await Promise.all([
    baseInvoke<FileStatus[]>("cmd_get_status", { repoPath }, options),
    baseInvoke<BranchInfo[]>("cmd_list_branches", { repoPath }),
    readMetadataBundle(baseInvoke, repoPath),
  ]);
  return { statuses, branches, metadata };
}

export type SyncOrAsyncInvokeFn = (
  cmd: string,
  args?: Record<string, unknown>,
  options?: InvokeOptions,
) => unknown;

/**
 * Test-only adapter that lets existing unit test and browser harnesses (which
 * stub the fine-grained `cmd_resolve_repo`, `cmd_watch_repo`, `cmd_get_status`,
 * etc.) satisfy the new batched composite commands (`cmd_resolve_repos_batch`,
 * `cmd_open_or_activate_repo`, `cmd_refresh_repo_bundle`) without changing
 * any test assertions.
 */
export function withBatchedRepoInvoke(baseInvoke: SyncOrAsyncInvokeFn): InvokeFn {
  // Normalise sync handlers (e.g. `mockIPC((cmd, args) => ...)`) so a
  // synchronous throw turns into a rejected promise that Promise.allSettled
  // and `.then(..., onReject)` catch instead of aborting sibling reads.
  const callBase: InvokeFn = async <T = unknown>(
    cmd: string,
    args?: Record<string, unknown>,
    options?: InvokeOptions,
  ): Promise<T> => (await baseInvoke(cmd, args, options)) as T;

  return (async <T = unknown>(
    cmd: string,
    args?: Record<string, unknown>,
    options?: InvokeOptions,
  ): Promise<T> => {
    if (cmd === "cmd_resolve_repos_batch") {
      const repoPaths = (args?.repoPaths as string[] | undefined) ?? [];
      const entries = await Promise.all(
        repoPaths.map(async (path): Promise<ResolvedRepoBatchEntry> => {
          try {
            const resolved = await callBase<ResolvedRepo>("cmd_resolve_repo", { repoPath: path });
            return { Ok: resolved };
          } catch (err) {
            return { Err: err };
          }
        }),
      );
      return entries as unknown as T;
    }

    if (cmd === "cmd_open_or_activate_repo") {
      const repoPath = args?.repoPath as string;
      const scope = (args?.watchScope ?? args?.scope) as string | undefined;
      const registerWatch = args?.registerWatch !== false;
      const noteActivated = Boolean(args?.noteActivated);
      const includeSnapshot = args?.includeSnapshot !== false;
      const includeResolved = Boolean(args?.includeResolved);

      const notePromise = noteActivated
        ? callBase("cmd_note_tab_activated", { repoPath }).catch(() => undefined)
        : Promise.resolve();

      const watchPromise = registerWatch
        ? callBase<string>(
            "cmd_watch_repo",
            scope !== undefined ? { repoPath, scope } : { repoPath },
          ).then(
            (watch_path) => ({ watch_path, watch_error: null as IpcError | null }),
            (err) => ({ watch_path: null as string | null, watch_error: toInlineIpcError(err) }),
          )
        : Promise.resolve({ watch_path: null as string | null, watch_error: null as IpcError | null });

      const resolvedPromise = includeResolved
        ? callBase<ResolvedRepo>("cmd_resolve_repo", { repoPath }).catch(() => null)
        : Promise.resolve(null);

      const snapshotPromise = includeSnapshot
        ? readSnapshotBundle(callBase, repoPath, "all", options).then(
            (snapshot) => ({ ok: true as const, snapshot }),
            (err) => ({ ok: false as const, err }),
          )
        : Promise.resolve({ ok: true as const, snapshot: null });

      const [, watchRes, resolvedRes, snapshotRes] = await Promise.all([
        notePromise,
        watchPromise,
        resolvedPromise,
        snapshotPromise,
      ]);

      if (!snapshotRes.ok) {
        throw snapshotRes.err;
      }

      const payload: OpenOrActivateRepoPayload = {
        watch_path: watchRes.watch_path,
        watch_error: watchRes.watch_error,
        resolved: resolvedRes,
        snapshot: snapshotRes.snapshot,
      };
      return payload as unknown as T;
    }

    if (cmd === "cmd_refresh_repo_bundle") {
      const repoPath = args?.repoPath as string;
      const facet = (args?.facet as "status" | "branches" | "metadata" | "all") ?? "all";
      const includeResolved = Boolean(args?.includeResolved);
      const graphReq = args?.graph as CommitGraphBundleRequest | undefined;

      const [snapshotRes, resolvedRes, graphRes] = await Promise.all([
        readSnapshotBundle(callBase, repoPath, facet, options).then(
          (snapshot) => ({ ok: true as const, snapshot }),
          (err) => ({ ok: false as const, err }),
        ),
        includeResolved
          ? callBase<ResolvedRepo>("cmd_resolve_repo", { repoPath }).catch(() => null)
          : Promise.resolve(null),
        graphReq
          ? callBase<CommitGraphPayload>(
              "cmd_get_commit_graph",
              {
                repoPath,
                maxCommits: graphReq.maxCommits,
                query: graphReq.query,
                revision: graphReq.revision,
                skip: graphReq.skip,
                refScope: graphReq.refScope,
                knownToken: graphReq.knownToken,
              },
              options,
            ).then(
              (graph) => ({ graph, graph_error: null as IpcError | null }),
              (err) => ({ graph: null as CommitGraphPayload | null, graph_error: toInlineIpcError(err) }),
            )
          : Promise.resolve({ graph: null as CommitGraphPayload | null, graph_error: null as IpcError | null }),
      ]);

      if (!snapshotRes.ok) {
        throw snapshotRes.err;
      }

      const payload: RefreshRepoBundlePayload = {
        resolved: resolvedRes,
        snapshot: snapshotRes.snapshot,
        graph: graphRes.graph,
        graph_error: graphRes.graph_error,
      };
      return payload as unknown as T;
    }

    return callBase<T>(cmd, args, options);
  }) as InvokeFn;
}
