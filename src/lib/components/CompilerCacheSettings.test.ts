import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("../ipc/invoke", () => ({ invoke, ipcErrorKind: () => null }));

import CompilerCacheSettings from "./CompilerCacheSettings.svelte";
import {
  clearCompilerCache,
  clearQuestion,
  getCompilerCacheStatus,
  setCompilerCacheEnabled,
  sizeLine,
  type CompilerCacheStatus,
} from "../buildCache/client";

const source = readFileSync(new URL("./CompilerCacheSettings.svelte", import.meta.url), "utf8");
const status: CompilerCacheStatus = {
  enabled: true,
  path: "/state/build-cache",
  bytes: 3 * 1024 * 1024 * 1024,
  cap_bytes: 4 * 1024 * 1024 * 1024,
  entries: 12,
  hits: 3,
  misses: 4,
  full: false,
};

describe("CompilerCacheSettings", () => {
  beforeEach(() => invoke.mockReset());

  it("compiles without warnings and says what the switch does and does not change", () => {
    const { warnings } = compile(source, { generate: "client", filename: "CompilerCacheSettings.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
    const { body } = render(CompilerCacheSettings, { props: { active: false } });
    const words = body.split(/<[^>]*>/).join("").replace(/\s+/g, " ");
    expect(words).toContain("Compiler cache for agent terminals");
    expect(words).toContain("a compiler wrapper from your environment or from cargo's configuration for the folder you build in wins, such as sccache");
    expect(words).toContain("Nothing in the cache is deleted unless you clear it.");
    // Until the stored switch is read, the box claims nothing and takes no click.
    expect(body).toContain('role="switch"');
    expect(body).toContain("Open a new terminal, or unset");
    expect(body).toMatch(/<button[^>]*disabled/);
    expect(body).not.toContain("Clear cache");
  });

  it("names the size and the folder before anything is deleted", () => {
    expect(sizeLine(status)).toBe("3.0 GiB of 4.0 GiB used.");
    expect(clearQuestion(status)).toContain("3.0 GiB");
    expect(clearQuestion(status)).toContain("/state/build-cache");
    // Clearing only ever follows that question.
    expect(source).toMatch(/const ok = await askConfirm\([\s\S]*?clearQuestion\(status\)[\s\S]*?if \(ok\) await run\(clearCompilerCache\);/);
    expect(source.match(/clearCompilerCache/g)).toHaveLength(2);
  });

  it("reads, switches and clears through the three commands", async () => {
    invoke.mockResolvedValue(status);
    await getCompilerCacheStatus();
    await setCompilerCacheEnabled(false);
    await clearCompilerCache();
    expect(invoke.mock.calls).toEqual([
      ["cmd_compiler_cache_status"],
      ["cmd_compiler_cache_set_enabled", { enabled: false }],
      ["cmd_compiler_cache_clear"],
    ]);
  });
});
