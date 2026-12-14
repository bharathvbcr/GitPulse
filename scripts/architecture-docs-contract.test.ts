import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { readCommandsSource } from "./commands-source";
import { DEFAULT_LIB_RS, parseRegisteredHandlers } from "./check-ipc-contract.mjs";

/**
 * The architecture docs listed "Tokio" beside "Rayon" as though both were
 * direct dependencies, so a contributor could reasonably write `use tokio::…`
 * and find it does not compile. Tokio was then present only transitively
 * through Tauri; it is now a direct, exactly pinned dependency (the sized
 * runtime in `pools.rs` and the background-command semaphore).
 *
 * A prose claim about a manifest drifts the moment the manifest changes, so
 * this pins the manifest, the lockfile and the sentence together: changing any
 * of them alone should fail here and point at the one that needs rewriting.
 */
const cargo = readFileSync(new URL("../src-tauri/Cargo.toml", import.meta.url), "utf8");
const architecture = readFileSync(new URL("../docs/ARCHITECTURE.md", import.meta.url), "utf8");
const readme = readFileSync(new URL("../README.md", import.meta.url), "utf8");

/** Crate names in the `[dependencies]` table only. */
function directDependencies(manifest: string): string[] {
  const start = manifest.indexOf("[dependencies]");
  expect(start, "[dependencies] must exist").toBeGreaterThanOrEqual(0);
  const rest = manifest.slice(start + "[dependencies]".length);
  const end = rest.search(/^\[/m);
  const table = end === -1 ? rest : rest.slice(0, end);
  return [...table.matchAll(/^([a-zA-Z0-9_-]+)\s*=/gm)].map((match) => match[1]);
}

describe("architecture documentation contract", () => {
  const deps = directDependencies(cargo);

  it("keeps local documentation links valid after moving guides into the archive", () => {
    const root = new URL("../", import.meta.url);
    // Ignore local drafts and generated trees; they do not ship in a clone.
    const tracked = execFileSync("git", ["ls-files", "-z", "--", "*.md"], {
      cwd: root,
      encoding: "utf8",
      timeout: 5_000,
    }).split("\0").filter((name) => /^(docs\/|wiki\/|README\.md$|CONTRIBUTING\.md$|CHANGELOG\.md$)/.test(name));
    const docs = new Set([
      ...tracked,
      "docs/README.md",
      "docs/INSTALLATION.md",
      "docs/GETTING_STARTED.md",
    ]);
    const broken: string[] = [];
    let checked = 0;
    for (const doc of docs) {
      const url = new URL(doc, root);
      const source = readFileSync(url, "utf8").replace(/```[\s\S]*?```/g, "");
      for (const match of source.matchAll(/\[[^\]\n]*\]\(([^)\n]+)\)|(?:href|src)="([^"]+)"/g)) {
        const href = (match[1] ?? match[2]).trim().replace(/^<|>$/g, "");
        if (/^[\w+.-]+:|^\/\//.test(href) || href.startsWith("#")) continue;
        checked++;
        const target = new URL(href, url);
        target.hash = "";
        if (!existsSync(target)) broken.push(`${doc}: ${href}`);
      }
    }
    expect(checked).toBeGreaterThan(100);
    expect(broken).toEqual([]);
  });

  it("reads the dependency table it is asserting about", () => {
    expect(deps).toContain("tauri");
    expect(deps).toContain("rayon");
  });

  it("keeps the docs' claim about tokio as a direct dependency true", () => {
    // Tokio became a direct dependency deliberately (the sized runtime and the
    // background-command semaphore), and ARCHITECTURE.md's async-runtime note
    // says so. If this fails, the manifest, the lockfile or that sentence has
    // drifted from the others; fix the one that is wrong, do not delete this.
    expect(deps).toContain("tokio");
    const line = /^tokio\s*=.*$/m.exec(cargo)?.[0] ?? "";
    const pinned = /version\s*=\s*"=([0-9][^"]*)"/.exec(line)?.[1];
    expect(pinned, "tokio must carry an exact '=' version pin").toBeDefined();
    const lock = readFileSync(new URL("../src-tauri/Cargo.lock", import.meta.url), "utf8");
    const resolved = [
      ...lock.matchAll(/\[\[package\]\]\nname = "tokio"\nversion = "([^"]+)"/g),
    ].map((match) => match[1]);
    expect(resolved, "Cargo.lock must resolve exactly the pinned tokio").toEqual([pinned]);
    expect(architecture).toContain("`tokio` are the direct concurrency dependencies");
    expect(architecture).toContain("2 to 4 async workers, at most 64 blocking threads");
    expect(architecture).not.toContain("Tokio is present, but transitively through Tauri");
  });

  it("does not name Tokio in the backend diagrams alongside a real dependency", () => {
    for (const [name, source] of [
      ["ARCHITECTURE.md", architecture],
      ["README.md", readme],
    ] as const) {
      const diagram = /subgraph Backend\["[^"]*"\]/.exec(source)?.[0] ?? "";
      expect(diagram, `${name} must have a backend subgraph`).not.toBe("");
      expect(diagram, `${name} diagram must not imply a direct Tokio dependency`).not.toContain(
        "Tokio",
      );
    }
  });

  it("points at the real off-thread mechanism", () => {
    expect(architecture).toContain("tauri::async_runtime::spawn_blocking");
    const commands = readCommandsSource();
    // The doc names `off_thread`; it must still exist and use that runtime.
    expect(commands).toContain("async fn off_thread");
    expect(commands).toContain("tauri::async_runtime::spawn_blocking");
  });

  it("states DevCouncil as modules, Manvi as the wrap, and Waylode as a selecting host", () => {
    const moduleIntegration = readFileSync(
      new URL("../docs/MODULE_INTEGRATION.md", import.meta.url),
      "utf8",
    );
    for (const [name, source] of [
      ["README.md", readme],
      ["ARCHITECTURE.md", architecture],
      ["MODULE_INTEGRATION.md", moduleIntegration],
    ] as const) {
      expect(source, `${name} must name DevCouncil as components/modules`).toContain(
        "components and modules",
      );
      expect(source, `${name} must say Manvi wraps them`).toMatch(/Manvi[\s\S]{0,80}wrap/i);
      expect(source, `${name} must say Waylode uses Manvi`).toMatch(
        /Waylode[\s*]*uses[\s*]*Manvi/i,
      );
    }
  });

  it("keeps the issue chooser's links into this repository pointing at files that exist", () => {
    // The issue chooser is the one surface whose links nothing else reads: it
    // is not Markdown, so the link walk above never sees it, and a reader only
    // finds a broken one by clicking it while trying to report something. Its
    // blob URLs are this repository's own paths wearing a github.com prefix,
    // so they can be resolved here. (Whether a *Discussions* link works is a
    // repository setting, not a file, and is deliberately not asserted — that
    // one can only be checked against the API.)
    const root = new URL("../", import.meta.url);
    const config = readFileSync(new URL(".github/ISSUE_TEMPLATE/config.yml", root), "utf8");
    const blob = /https:\/\/github\.com\/[\w.-]+\/[\w.-]+\/blob\/[\w.-]+\/(\S+?)(?=[\s)]|$)/g;
    const targets = [...config.matchAll(blob)].map((match) => match[1]);
    expect(targets.length, "no in-repository links found to check").toBeGreaterThan(0);
    const missing = targets.filter((relative) => !existsSync(new URL(relative, root)));
    expect(missing).toEqual([]);
  });

  it("keeps inline <code> repository paths in architecture docs pointing at real paths", () => {
    const root = new URL("../", import.meta.url);
    const moduleIntegration = readFileSync(new URL("docs/MODULE_INTEGRATION.md", root), "utf8");
    const missing: string[] = [];
    for (const [name, source] of [
      ["docs/ARCHITECTURE.md", architecture],
      ["docs/MODULE_INTEGRATION.md", moduleIntegration],
    ] as const) {
      for (const match of source.matchAll(
        /<code>((?:src-tauri|src|contracts|scripts|docs)\/[^<*]+)<\/code>/g,
      )) {
        if (!existsSync(new URL(match[1], root))) {
          missing.push(`${name}: ${match[1]}`);
        }
      }
    }
    expect(missing).toEqual([]);
  });

  it("keeps backticked repository paths across README, docs, and wiki pointing at real paths", () => {
    const root = new URL("../", import.meta.url);
    const tracked = execFileSync("git", ["ls-files", "-z", "--", "*.md"], {
      cwd: root,
      encoding: "utf8",
      timeout: 5_000,
    })
      .split("\0")
      .filter(
        (name) =>
          name &&
          (name === "README.md" || name.startsWith("docs/") || name.startsWith("wiki/")) &&
          !name.startsWith("docs/archive/"),
      );

    // Paths that are intentionally absent from a fresh checkout: gitignored build outputs,
    // ignored local drafts, illustrative hypothetical paths, external-repo citations, or
    // paths explicitly named as deleted/planned in historical notes.
    const KNOWN_NON_REPO_PATHS = new Set([
      "src-tauri/target",
      "src-tauri/target/release/bundle/macos/",
      "src-tauri/target/release/bundle/macos/Waylode.app",
      "src-tauri/.vendor-lock/previous",
      "docs/PROMO.md",
      "docs/evidence/",
      "apps/mobile/osv-scanner.toml",
      "crates/git-status-parity/",
      "crates/x/lcov.info",
      "packages/shared/lib.rs",
      "packages/app/main.rs",
      "apps/desktop/package.json",
      "docs/user/source-control.md",
      "docs/user/subagents.md",
      "docs/user/workflows.md",
      "src/sync/worktree.ts",
    ]);

    const repoPathRe =
      /`((?:src-tauri|src|crates|plugins|scripts|apps|contracts|docs|wiki|specs|packages|protocols|harness|tests|\.github|\.agents)\/[^`\s<>|"'{}()[\]]+)`/g;

    const missing: string[] = [];
    let checked = 0;

    for (const doc of tracked) {
      const lines = readFileSync(new URL(doc, root), "utf8").split("\n");
      let inFence = false;
      lines.forEach((line, index) => {
        if (/^\s*```/.test(line)) {
          inFence = !inFence;
          return;
        }
        if (inFence) return;
        for (const match of line.matchAll(repoPathRe)) {
          const rawPath = match[1];
          if (
            rawPath.includes("*") ||
            rawPath.includes("<") ||
            rawPath.includes("...") ||
            rawPath.includes("…") ||
            rawPath.includes("NNNN")
          ) {
            continue;
          }
          const clean = rawPath
            .replace(/[.,:;]+$/, "")
            .replace(/:L?\d+(?:-L?\d+)?$/, "")
            .replace(/#.*$/, "")
            .replace(/::.*$/, "");
          if (!clean || KNOWN_NON_REPO_PATHS.has(clean)) continue;
          checked++;
          const existsAtRoot = existsSync(new URL(clean, root));
          const existsInTauri = existsSync(new URL(`src-tauri/${clean}`, root));
          if (!existsAtRoot && !existsInTauri) {
            missing.push(`${doc}:${index + 1}: ${rawPath}`);
          }
        }
      });
    }

    expect(checked).toBeGreaterThan(100);
    expect(missing).toEqual([]);
  });

  it("keeps MODULE_INTEGRATION handler count aligned with registered IPC handlers", () => {
    const moduleIntegration = readFileSync(
      new URL("../docs/MODULE_INTEGRATION.md", import.meta.url),
      "utf8",
    );
    const { handlers, errors } = parseRegisteredHandlers(readFileSync(DEFAULT_LIB_RS, "utf8"));
    expect(errors.length, "lib.rs registry must parse cleanly").toBe(0);
    const claims = [...moduleIntegration.matchAll(/(\d[\d,]*)\s+Handlers\b/gi)];
    expect(claims.length, "MODULE_INTEGRATION.md must state a handler count").toBeGreaterThan(0);
    for (const match of claims) {
      expect(Number(match[1].replace(/,/g, ""))).toBe(handlers.size);
    }
  });
});
