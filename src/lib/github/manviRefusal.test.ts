// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { get } from "svelte/store";
import { describe, expect, it } from "vitest";
import { IpcError } from "../ipc/invoke";
import { toastStore } from "../stores/toastStore";
import { changePage, compareRef, explainRefusal, MANVI_REFUSED } from "./manviRefusal";

const text = "Blocked by the MANVI harness [command.not_allowed/hard]: gh pr create is not allowed";
const named = { kind: "unclassified", message: text, detail: { manvi_rule: "command.not_allowed" } };

describe("a change Manvi refuses", () => {
  it("is explained, with a button to the page", () => {
    for (const error of [named, new IpcError("unclassified", text, named.detail)]) {
      const told = explainRefusal(error, "https://github.com/o/r/pull/7") as IpcError;
      expect([told.message, told.kind, told.detail]).toEqual([`${MANVI_REFUSED}\n\n${text}`, "unclassified", named.detail]);
    }
    const toasts = get(toastStore);
    expect(toasts.map((t) => [t.message, t.action?.label])).toEqual([[MANVI_REFUSED, "Open on GitHub"]]);
  });

  it("is told from other refusals by the rule the host names, and those keep their own text", () => {
    for (const other of [
      // The same words without the rule are a message for a person.
      text,
      { kind: "unclassified", message: text },
      { kind: "secret_scan_blocked", message: "a credential was found", detail: { hits: [] } },
      new Error("GraphQL: protected branch hook declined"),
    ]) {
      expect(explainRefusal(other, "https://github.com/o/r/pull/7")).toBe(other);
    }
  });

  it("opens exactly the page of what was shown", () => {
    expect(changePage("o/r", { kind: "merge", number: 7 })).toBe("https://github.com/o/r/pull/7");
    expect(changePage("ghe.corp/o/r", { kind: "issue" })).toBe("https://ghe.corp/o/r/issues/new");
    expect(changePage("o/r", { kind: "create", base: "main", head: "feat/x" })).toBe(
      "https://github.com/o/r/compare/main...feat%2Fx?expand=1",
    );
    expect(changePage("o/r", { kind: "create", base: "main" })).toBeNull();
  });

  it("names a fork's branch with its owner, and offers no compare page where the owner is unknown", () => {
    const remote = (name: string, owner: string, selected: boolean) => ({ name, owner, selected, host: "github.com", repo: "r" });
    const fork = [remote("origin", "me", false), remote("upstream", "o", true)];
    expect(changePage("o/r", { kind: "create", base: "main", head: compareRef("feat", fork) })).toBe(
      "https://github.com/o/r/compare/main...me%3Afeat?expand=1",
    );
    expect(compareRef("feat", undefined)).toBe("feat");
    const unnamed = [remote("mine", "me", false), remote("upstream", "o", true)];
    expect(changePage("o/r", { kind: "create", base: "main", head: compareRef("feat", unnamed) })).toBeNull();
    // Pushed to another remote than origin: that one's owner, or no link when it is not known.
    const three = [...fork, remote("team", "crew", false)];
    expect(compareRef("feat", three, "team")).toBe("crew:feat");
    expect(compareRef("feat", three, "upstream")).toBe("feat");
    expect(compareRef("feat", three, "mirror")).toBeNull();
    const read = (file: string) => readFileSync(new URL(file, import.meta.url), "utf8");
    expect(read("../components/github/PullRequestCreate.svelte")).toContain("compareHead: compareRef(branch, remotes, to?.remote)");
    expect(read("../components/CodeStackViewer.svelte")).toContain("compareRef(item.branch, stackPrRemotes, action.head_remote)");
    expect(read("../components/GitHubPanel.svelte")).toContain("remotes={ctx.remotes}");
  });

  it("is explained wherever Waylode sends one", () => {
    const read = (file: string) => readFileSync(new URL(file, import.meta.url), "utf8");
    expect(read("./prActions.ts").match(/explainRefusal\(/g)).toHaveLength(2);
    expect(read("../stores/repoStore.ts")).toContain("explainRefusal(error, changePage(target.repository, { kind: \"issue\" }))");
    expect(read("../components/CodeStackViewer.svelte")).toContain("explainRefusal(error, ");
    expect(read("../components/github/PrOrchestrationPanel.svelte")).toContain("res.refusal.message = `${MANVI_REFUSED}\\n\\n${res.refusal.message}`");
  });
});
