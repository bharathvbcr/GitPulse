import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { render } from "svelte/server";
import EnvFileDrawer from "./EnvFileDrawer.svelte";
import type { EnvFileParity } from "../../secrets/envParityTypes";

const here = dirname(fileURLToPath(import.meta.url));
const drawerSource = readFileSync(join(here, "EnvFileDrawer.svelte"), "utf8");

const SAMPLE_FILE: EnvFileParity = {
  worktree_path: "/repo/wt-auth",
  worktree_name: "wt-auth",
  is_main: false,
  relative_path: ".env",
  is_template: false,
  gitignore_status: "unignored",
  key_count: 2,
  missing_keys: ["JWT_SECRET", "REDIS_URL"],
  extra_keys: ["DEBUG_MODE"],
  entries: [
    { key: "DATABASE_URL", line: 2, is_empty: false, status: "matched" },
    { key: "DEBUG_MODE", line: 5, is_empty: true, status: "extra" },
  ],
};

describe("EnvFileDrawer", () => {
  it("renders masked rows by default with parity filter chips and Add missing keys action", () => {
    const { body } = render(EnvFileDrawer, {
      props: {
        open: true,
        repoPath: "/repo",
        file: SAMPLE_FILE,
        onclose: () => {},
        onupdated: () => {},
      },
    });

    expect(body).toContain('role="dialog"');
    expect(body).toContain(".env");
    expect(body).toContain("wt-auth");
    expect(body).toContain("Unignored");
    expect(body).toContain("Add missing keys (2)");
    expect(body).toContain("DATABASE_URL");
    expect(body).toContain("JWT_SECRET");
    expect(body).toContain("DEBUG_MODE");
    expect(body).toContain("••••••••");
    expect(body).toContain("(empty)");
    expect(body).toContain("All 4");
    expect(body).toContain("Missing 2");
    expect(body).toContain("Extra 1");
    expect(body).toContain("Matched 1");
  });

  it("renders nothing when closed", () => {
    const { body } = render(EnvFileDrawer, {
      props: {
        open: false,
        repoPath: "/repo",
        file: SAMPLE_FILE,
        onclose: () => {},
        onupdated: () => {},
      },
    });
    expect(body).not.toContain('role="dialog"');
  });

  it("purges plaintext memory on close, file switch, and destroy without module-level caching", () => {
    expect(drawerSource).not.toContain("<script module");
    expect(drawerSource).toContain("purgeDrawerMemory");
    expect(drawerSource).toContain("onDestroy(() => {\n    purgeMemoryNow();");
    expect(drawerSource).toContain('invoke<EnvRevealedValue>("cmd_reveal_env_value"');
    expect(drawerSource).toContain('invoke<EnvMutationResult>("cmd_update_env_entry"');
    expect(drawerSource).toContain('invoke<EnvMutationResult>("cmd_sync_missing_env_keys"');
  });
});
