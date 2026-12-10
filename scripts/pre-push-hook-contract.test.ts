import { execFileSync, spawnSync } from "node:child_process";
import { copyFileSync, cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { delimiter, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { resolveLefthookBin } from "./install-git-hooks.mjs";

/**
 * The release workflow triggers on `push: tags: v*`, checks the tag out, and
 * builds THAT tree. Every gate it runs — the version manifests, the changelog
 * section — is evaluated at the tagged commit, so a tag left behind on an older
 * commit passes all of them and publishes a self-consistent build of the wrong
 * tree. The job cannot know which commit you meant; only the machine holding
 * both the tag and the work can tell. That is why the check is a pre-push hook
 * and why it needs a contract: an unrun hook and a passing hook look identical.
 *
 * Everything here is derived from the workflow and the scripts it calls, so a
 * renamed gate or a widened trigger fails this rather than the release.
 */
const REPO_ROOT = fileURLToPath(new URL("..", import.meta.url));

/**
 * Git reaches a hook through a shell — on Windows the `sh` bundled with Git for
 * Windows, because a file with a shebang is not directly executable there.
 * `execFileSync(".githooks/pre-push")` therefore died with ENOENT on the
 * Windows leg of CI, failing a check that had not run. Invoking bash by name is
 * both how git actually reaches the hook and the one spelling that works on all
 * three platforms; a relative path keeps Git Bash from having to read a
 * backslashed Windows path. Where there is no bash at all the case is SKIPPED
 * rather than passed, because a check that could not run must never look like
 * one that ran and passed.
 */
const hasBash = (() => {
  try {
    execFileSync("bash", ["-c", "exit 0"], { stdio: "ignore" });
    return true;
  } catch {
    return false;
  }
})();
const hook = readFileSync(new URL("../.githooks/pre-push", import.meta.url), "utf8");
const workflow = readFileSync(new URL("../.github/workflows/release.yml", import.meta.url), "utf8");
const state = readFileSync(new URL("./release-state.mjs", import.meta.url), "utf8");

describe("pre-push release hook", () => {
  it("is tracked with the executable bit git will hand to every clone", () => {
    // `git ls-files -s` reports the INDEX mode, which is the same on every
    // platform. A filesystem stat would report 0644 on a Windows checkout for
    // a file git considers executable, so the mode has to be read from git.
    const entry = execFileSync("git", ["ls-files", "-s", ".githooks/pre-push"], {
      cwd: REPO_ROOT,
      encoding: "utf8",
    }).trim();
    expect(entry, ".githooks/pre-push is not tracked").not.toBe("");
    expect(entry.split(/\s+/)[0]).toBe("100755");
  });

  it("guards exactly the ref glob the release workflow triggers on", () => {
    // If the workflow ever widens its trigger, the hook stops covering it and
    // this fails rather than a release quietly slipping past.
    const trigger = workflow.match(/tags:\s*\n\s*-\s*'([^']+)'/);
    expect(trigger?.[1]).toBe("v*");
    expect(hook).toContain("refs/tags/v*)");
  });

  it("lets a stable or beta tag through its shape check and nothing else", () => {
    // The version gate accepts vX.Y.Z and vX.Y.Z-beta.N; a hook that only knew
    // the first refused every beta before the gate could see it.
    const pattern = hook.match(/grep -Eq '(\^v[^']+)'/)?.[1];
    expect(pattern, "the hook's tag-shape pattern moved").toBeDefined();
    const shape = new RegExp(pattern ?? "$^");
    for (const ok of ["v0.2.0", "v0.2.0-beta.1", "v1.0.0-beta.12"]) expect(shape.test(ok), ok).toBe(true);
    for (const bad of ["v0.03", "v0.2.0-rc.1", "v0.2.0-beta.0", "v0.2.0-beta", "v0.2.0-beta.1x"]) {
      expect(shape.test(bad), bad).toBe(false);
    }
  });

  it("reuses the gates rather than reimplementing them", () => {
    // Named explicitly so renaming a script breaks the test, not the release.
    for (const gate of [
      "scripts/check-release-version.mjs",
      "scripts/release-notes.mjs",
      "scripts/release-state.mjs",
    ]) {
      expect(hook, `the hook no longer runs ${gate}`).toContain(gate);
    }
  });

  it("refuses a tag whose commit has not passed the CI the release gate requires", () => {
    // A tag can be well-formed, on HEAD, and agree with every manifest and
    // still be unreleasable: release-state refuses to prepare a draft without
    // a successful push run of both workflows on that exact commit. Running
    // the gate's own `ready` stage is what makes the hook's answer the same
    // answer the runner would give, half an hour earlier.
    expect(hook).toContain("release-state.mjs ready");
    expect(hook).toContain("RELEASE_COMMIT=");
    expect(state).toContain('if (stage === "ready")');
    for (const required of ["ci.yml", "coverage.yml"]) {
      expect(state, `the gate no longer requires ${required}`).toContain(required);
    }
  });

  it("checks CI locally because neither required workflow runs on the tag", () => {
    // The hook's whole premise. If ci.yml or coverage.yml ever gained a tag
    // trigger, pushing the tag would produce the runs the gate wants and this
    // check would become redundant — so the premise is asserted, not assumed.
    for (const name of ["ci.yml", "coverage.yml"]) {
      const text = readFileSync(new URL(`../.github/workflows/${name}`, import.meta.url), "utf8");
      const triggers = text.slice(text.indexOf("on:"), text.indexOf("concurrency:"));
      expect(triggers, `${name} has no push trigger`).toContain("branches:");
      expect(triggers, `${name} now runs on tags; the hook's CI check is stale`).not.toContain(
        "tags:",
      );
    }
  });

  it("refuses a tag that is not the commit being released", () => {
    // The whole point: a stale tag is the one failure CI cannot see.
    expect(hook).toMatch(/tag_commit.*!=.*head_sha|\$tag_commit"\s*!=\s*"\$head_sha/);
    expect(hook).toContain("git tag -f");
  });

  it("names an escape hatch, because refusing a deliberate re-release would be wrong", () => {
    // Re-releasing an older commit is legitimate; the hook must say how.
    expect(hook).toContain("--no-verify");
  });

  it.skipIf(!hasBash)("lets a branch push through untouched", () => {
    // A hook that blocks ordinary pushes gets uninstalled, and then guards
    // nothing at all.
    // The hook lists the commits a push would add, so the input names a commit
    // this checkout has; pushing a branch to its own tip adds none.
    const head = execFileSync("git", ["rev-parse", "HEAD"], { cwd: REPO_ROOT, encoding: "utf8" }).trim();
    const result = execFileSync("bash", [".githooks/pre-push", "origin", "unused-url"], {
      cwd: REPO_ROOT,
      input: `refs/heads/main ${head} refs/heads/main ${head}\n`,
      encoding: "utf8",
    });
    expect(result).toBe("");
  });
});

const tempDirs: string[] = [];

afterEach(() => {
  for (const dir of tempDirs.splice(0)) {
    rmSync(dir, { recursive: true, force: true });
  }
});

describe("Lefthook pre-push integration", { timeout: 30_000 }, () => {
  const lefthookYml = readFileSync(new URL("../lefthook.yml", import.meta.url), "utf8");

  it("wires pre-push in lefthook.yml to .githooks/pre-push with stdin forwarding", () => {
    expect(lefthookYml).toContain("pre-push:");
    expect(lefthookYml).toContain("use_stdin: true");
    expect(lefthookYml).toContain("bash .githooks/pre-push {1} {2}");
  });

  it.skipIf(!hasBash)("blocks a stale v* release tag and allows an ordinary branch push through Lefthook", () => {
    const lefthookBin = resolveLefthookBin(REPO_ROOT);
    expect(lefthookBin, "lefthook binary must be installed").not.toBeNull();

    const dir = mkdtempSync(join(tmpdir(), "gitpulse-lh-prepush-"));
    const remote = mkdtempSync(join(tmpdir(), "gitpulse-lh-remote-"));
    tempDirs.push(dir, remote);

    const emptyConfig = join(dir, ".empty-gitconfig");
    writeFileSync(emptyConfig, "");
    const env: NodeJS.ProcessEnv = {
      ...process.env,
      GIT_CONFIG_GLOBAL: emptyConfig,
      GIT_CONFIG_NOSYSTEM: "1",
      PATH: `${join(REPO_ROOT, "node_modules", ".bin")}${delimiter}${process.env.PATH ?? ""}`,
    };
    for (const key of ["GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL"]) {
      delete env[key];
    }

    execFileSync("git", ["init", "-q", "--bare"], { cwd: remote, env });
    execFileSync("git", ["init", "-q", "-b", "main"], { cwd: dir, env });
    execFileSync("git", ["config", "commit.gpgsign", "false"], { cwd: dir, env });
    execFileSync("git", ["config", "user.name", "Ada"], { cwd: dir, env });
    execFileSync("git", ["config", "user.email", "ada@gitpulse.dev"], { cwd: dir, env });
    execFileSync("git", ["remote", "add", "origin", remote], { cwd: dir, env });
    cpSync(join(REPO_ROOT, ".githooks"), join(dir, ".githooks"), { recursive: true });
    copyFileSync(join(REPO_ROOT, "lefthook.yml"), join(dir, "lefthook.yml"));

    writeFileSync(join(dir, "a.txt"), "one\n");
    execFileSync("git", ["add", "--", "a.txt"], { cwd: dir, env });
    execFileSync("git", ["commit", "--no-verify", "-q", "-m", "first"], { cwd: dir, env });
    execFileSync("git", ["tag", "v0.1.0"], { cwd: dir, env });

    writeFileSync(join(dir, "b.txt"), "two\n");
    execFileSync("git", ["add", "--", "b.txt"], { cwd: dir, env });
    execFileSync("git", ["commit", "--no-verify", "-q", "-m", "second"], { cwd: dir, env });

    execFileSync(lefthookBin!, ["install"], {
      cwd: dir,
      env,
      shell: process.platform === "win32" && lefthookBin!.endsWith(".cmd"),
    });

    // Ordinary branch push succeeds through Lefthook pre-push.
    const branchPush = spawnSync("git", ["push", "origin", "main"], { cwd: dir, env, encoding: "utf8" });
    expect(branchPush.status, branchPush.stderr).toBe(0);

    // Stale v* release tag (1 commit behind HEAD) is blocked through Lefthook pre-push.
    const tagPush = spawnSync("git", ["push", "origin", "v0.1.0"], { cwd: dir, env, encoding: "utf8" });
    expect(tagPush.status).not.toBe(0);
    expect(`${tagPush.stdout}\n${tagPush.stderr}`).toContain("1 commit(s) behind HEAD");
  });
});
