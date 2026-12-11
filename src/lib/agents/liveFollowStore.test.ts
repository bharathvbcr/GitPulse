import { get } from "svelte/store";
import { describe, expect, it } from "vitest";
import type { TerminalAgentTouchedFilePayload } from "../terminal/agentEvents";
import { createLiveFollowStore, MAX_FILES_PER_SESSION } from "./liveFollowStore";

describe("createLiveFollowStore", () => {
  it("subscribes to touched-file events, deduplicates paths, and increments touchCount", () => {
    let handler: ((payload: TerminalAgentTouchedFilePayload) => void) | null = null;
    let unsubscribed = false;
    let tick = 1000;

    const store = createLiveFollowStore({
      now: () => (tick += 500),
      subscribe: (fn) => {
        handler = fn;
        return () => {
          unsubscribed = true;
        };
      },
    });

    const stop = store.start();
    expect(handler).not.toBeNull();

    handler!({ id: "pty-1", repo_path: "/repo/app", path: "src/a.ts", artifact: false });
    handler!({ id: "pty-1", repo_path: "/repo/app", path: "src/b.ts", artifact: false });
    handler!({ id: "pty-1", repo_path: "/repo/app", path: "./src/a.ts", artifact: false });
    handler!({ id: "pty-1", repo_path: "/repo/app", path: ".claude/plans/plan.md", artifact: true });

    const state = get(store);
    const files = state.bySession["pty-1"];
    expect(files).toHaveLength(3);
    // Most recently touched is first
    expect(files[0].path).toBe(".claude/plans/plan.md");
    expect(files[0].artifact).toBe(true);
    expect(files[1].path).toBe("src/a.ts");
    expect(files[1].touchCount).toBe(2);
    expect(files[2].path).toBe("src/b.ts");

    stop();
    expect(unsubscribed).toBe(true);
  });

  it("caps tracked files per session and tracks previous fingerprint digests", () => {
    const store = createLiveFollowStore({ now: () => 5000, subscribe: () => () => {} });
    for (let i = 0; i < MAX_FILES_PER_SESSION + 10; i += 1) {
      store.recordTouchedFile({
        id: "pty-cap",
        repo_path: "/repo/app",
        path: `src/file-${i}.ts`,
        artifact: false,
      });
    }
    expect(get(store).bySession["pty-cap"]).toHaveLength(MAX_FILES_PER_SESSION);

    store.commitDigests({ "plane:r1": "fp-12345678" });
    expect(get(store).previousDigests["plane:r1"]).toBe("fp-12345678");

    store.clearSession("pty-cap");
    expect(get(store).bySession["pty-cap"]).toBeUndefined();
  });
});
