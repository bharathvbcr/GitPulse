import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import {
  loadIdentityManifest,
  renderNsisProtocolHooks,
  syncIdentityManifest,
} from "./sync-identity-manifest.mjs";

const tempDirs: string[] = [];

function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(path.join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

function writeFile(root: string, rel: string, content: string): void {
  const full = path.join(root, rel);
  mkdirSync(path.dirname(full), { recursive: true });
  writeFileSync(full, content, "utf8");
}

function seedFixtureRepo(): string {
  const repo = makeTempDir("identity-manifest-");
  const realManifest = readFileSync(
    path.resolve(import.meta.dirname, "../contracts/identity-migration.json"),
    "utf8",
  );
  const realBoundary = readFileSync(
    path.resolve(import.meta.dirname, "../contracts/edition-boundary.schema.json"),
    "utf8",
  );
  writeFile(repo, "contracts/identity-migration.json", realManifest);
  writeFile(repo, "contracts/edition-boundary.schema.json", realBoundary);
  writeFile(repo, "contracts/EDITION_CHECKSUMS", "");
  writeFile(
    repo,
    "src-tauri/tauri.conf.json",
    JSON.stringify(
      {
        identifier: "dev.vbcr.waylode",
        bundle: {
          macOS: { hardenedRuntime: false },
          windows: { nsis: { installMode: "currentUser" } },
        },
        plugins: {
          updater: {
            pubkey: "STALE_KEY",
          },
        },
      },
      null,
      2,
    ) + "\n",
  );
  writeFile(
    repo,
    "src-tauri/Info.plist",
    `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>
  <string>Waylode</string>
</dict>
</plist>
`,
  );
  writeFile(
    repo,
    "src-tauri/windows/nsis-hooks.nsh",
    `!macro NSIS_HOOK_PREINSTALL
  ; preserved preinstall hook
!macroend
`,
  );
  return repo;
}

afterEach(() => {
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

describe("sync-identity-manifest", () => {
  it("passes --check on the current repository checkout", () => {
    const repoRoot = path.resolve(import.meta.dirname, "..");
    const result = syncIdentityManifest(repoRoot, { write: false });
    expect(result.ok, result.drifted.join("\n")).toBe(true);
    expect(result.drifted).toEqual([]);
  });

  it("detects drift, repairs all managed files with --write, and passes --check afterwards", () => {
    const repo = seedFixtureRepo();
    const before = syncIdentityManifest(repo, { write: false });
    expect(before.ok).toBe(false);
    expect(before.drifted.length).toBeGreaterThanOrEqual(4);

    const synced = syncIdentityManifest(repo, { write: true });
    expect(synced.ok).toBe(true);
    expect(synced.updated.length).toBeGreaterThanOrEqual(4);

    const after = syncIdentityManifest(repo, { write: false });
    expect(after.ok, after.drifted.join("\n")).toBe(true);

    // Preserves existing NSIS_HOOK_PREINSTALL verbatim while adding generated URL scheme hooks.
    const nsis = readFileSync(path.join(repo, "src-tauri/windows/nsis-hooks.nsh"), "utf8");
    expect(nsis).toContain("!macro NSIS_HOOK_PREINSTALL");
    expect(nsis).toContain("; preserved preinstall hook");
    expect(nsis).toContain("!macro NSIS_HOOK_POSTINSTALL");
    expect(nsis).toContain("waylode");
    expect(nsis).toContain("gitpulse");

    // Info.plist registers both canonical waylode and legacy gitpulse schemes.
    const plist = readFileSync(path.join(repo, "src-tauri/Info.plist"), "utf8");
    expect(plist).toContain("<key>CFBundleURLTypes</key>");
    expect(plist).toContain("<string>waylode</string>");
    expect(plist).toContain("<string>gitpulse</string>");

    // tauri.conf.json aligns hardenedRuntime, signingIdentity fallback, installMode, and updater pubkey.
    const conf = JSON.parse(readFileSync(path.join(repo, "src-tauri/tauri.conf.json"), "utf8"));
    const manifest = loadIdentityManifest(repo);
    expect(conf.bundle.macOS.hardenedRuntime).toBe(true);
    expect(conf.bundle.macOS.signingIdentity).toBe("-");
    expect(conf.bundle.windows.nsis.installMode).toBe("both");
    expect(conf.plugins.updater.pubkey).toBe(manifest.packaging.updater.pubkey);
  });

  it("renders deterministic NSIS URL scheme registration for canonical and legacy schemes", () => {
    const repoRoot = path.resolve(import.meta.dirname, "..");
    const manifest = loadIdentityManifest(repoRoot);
    const block = renderNsisProtocolHooks(manifest);
    expect(block).toContain("BEGIN GENERATED: identity-migration-url-schemes");
    expect(block).toContain("END GENERATED: identity-migration-url-schemes");
    expect(block).toContain("Software\\Classes\\waylode");
    expect(block).toContain("Software\\Classes\\gitpulse");
  });
});
