// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { PullRequestViewedFiles } from "./types";

/** The viewed marks of one pull request, as the Files tab draws them. */
export interface ViewedFiles {
  viewed: ReadonlySet<string>;
  /** Marked viewed on GitHub, and changed by a later push. */
  changed: ReadonlySet<string>;
  /** Marked only on this computer: GitHub could not be asked, or refused. */
  localOnly: readonly string[];
  loading: boolean;
  /** Whether GitHub's own marks are among `viewed`. */
  synced: boolean;
  /** What went wrong last, when something did. */
  error: { action: "read" | "write"; cause: unknown } | null;
}

export interface ViewedSyncIo {
  read: () => Promise<PullRequestViewedFiles>;
  write: (pullRequestId: string, path: string, viewed: boolean) => Promise<unknown>;
  /** The marks kept on this computer. */
  local: {
    paths: () => ReadonlySet<string>;
    set: (path: string, viewed: boolean, id?: string) => void;
    /** Paths whose locally persisted content hash no longer matches the current revision. */
    stale?: () => ReadonlySet<string>;
    /** Reconciles stored content hashes against the current file SHAs. */
    reconcile?: (ids: ReadonlyMap<string, string>) => void;
  };
  onChange: (files: ViewedFiles) => void;
}

/**
 * Keeps the "Viewed" marks of one pull request in step with GitHub.
 *
 * A press shows at once. It is written to GitHub when GitHub's marks could be
 * read, one write per file at a time with the last press winning, and kept on
 * this computer otherwise, so a review read offline is not lost. What is only
 * here stays marked, and is sent when the person asks for it.
 */
export function createViewedSync(io: ViewedSyncIo) {
  let remote: { id: string; states: Map<string, string> } | null = null;
  /** What the person asked for and GitHub has not confirmed. */
  const wanted = new Map<string, boolean>();
  /** Latest known blob SHA per file path so local fallback marks persist their content hash. */
  const knownShas = new Map<string, string>();
  const writing = new Set<string>();
  let error: ViewedFiles["error"] = null;
  let loading = false;
  let reads = 0;
  let disposed = false;

  const onGitHub = (path: string) => remote?.states.get(path) === "VIEWED";

  function emit() {
    if (disposed) return;
    const local = io.local.paths();
    const viewed = new Set(local);
    const changed = new Set<string>(io.local.stale?.() ?? []);
    for (const [path, state] of remote?.states ?? []) {
      if (state === "VIEWED") viewed.add(path);
      if (state === "DISMISSED") changed.add(path);
    }
    for (const [path, want] of wanted) {
      if (want) viewed.add(path);
      else viewed.delete(path);
    }
    io.onChange({
      viewed,
      changed: new Set([...changed].filter((path) => !viewed.has(path))),
      localOnly: [...local].filter((path) => !onGitHub(path) && !wanted.has(path)),
      loading,
      synced: remote !== null,
      error,
    });
  }

  async function send(path: string): Promise<void> {
    if (!remote || writing.has(path) || !wanted.has(path)) return;
    const target = remote;
    writing.add(path);
    try {
      let want = wanted.get(path);
      while (want !== undefined && want !== (target.states.get(path) === "VIEWED")) {
        await io.write(target.id, path, want);
        target.states.set(path, want ? "VIEWED" : "UNVIEWED");
        remote?.states.set(path, want ? "VIEWED" : "UNVIEWED");
        want = wanted.get(path);
      }
      // GitHub has it now, or has it unmarked: nothing is left to keep here.
      if (io.local.paths().has(path)) io.local.set(path, false);
    } catch (cause) {
      error = { action: "write", cause };
      if (wanted.get(path)) io.local.set(path, true, knownShas.get(path) ?? "");
    } finally {
      wanted.delete(path);
      writing.delete(path);
      emit();
    }
  }

  /** One file after another: each write starts `gh`, and many files can be waiting. */
  async function sendWaiting(): Promise<void> {
    for (const path of [...wanted.keys()]) await send(path);
  }

  return {
    async load(): Promise<void> {
      const read = (reads += 1);
      loading = true;
      error = null;
      emit();
      try {
        const next = await io.read();
        if (read !== reads) return;
        remote = {
          id: next.pull_request_id,
          states: new Map(next.files.map((file) => [file.path, file.state])),
        };
      } catch (cause) {
        if (read !== reads) return;
        error = { action: "read", cause };
        // Pressed while the first read was on its way. A refresh that fails
        // keeps the marks read before it, and what is being written to them.
        if (!remote) {
          for (const [path, want] of wanted) io.local.set(path, want, knownShas.get(path) ?? "");
          wanted.clear();
        }
      }
      loading = false;
      emit();
      void sendWaiting();
    },
    toggle(path: string, viewed: boolean, blobSha?: string): void {
      const sha = blobSha ?? knownShas.get(path) ?? "";
      if (sha) knownShas.set(path, sha);
      error = error?.action === "write" ? null : error;
      if (remote || loading) {
        wanted.set(path, viewed);
        emit();
        void send(path);
      } else {
        io.local.set(path, viewed, sha);
        emit();
      }
    },
    /** Reconciles persisted local viewed marks against current file blob SHAs. */
    reconcile(shas: ReadonlyMap<string, string>): void {
      for (const [path, sha] of shas) {
        if (sha) knownShas.set(path, sha);
      }
      if (shas.size > 0) {
        io.local.reconcile?.(shas);
        emit();
      }
    },
    /** Sends the marks kept on this computer to GitHub. */
    sendLocal(): void {
      if (!remote) return;
      error = null;
      for (const path of io.local.paths()) if (!onGitHub(path)) wanted.set(path, true);
      emit();
      void sendWaiting();
    },
    /** Stops reporting. A press GitHub's marks were never read for is kept here. */
    dispose(): void {
      disposed = true;
      reads += 1;
      if (!remote) {
        for (const [path, want] of wanted) io.local.set(path, want, knownShas.get(path) ?? "");
      }
    },
  };
}

export type ViewedSync = ReturnType<typeof createViewedSync>;
