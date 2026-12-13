import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

/**
 * Windows `cargo test --lib` builds `waylode_lib-*.exe`. tauri-winres links
 * its resource only as `rustc-link-arg-bins`, and `rustc-link-arg-tests` only
 * covers `tests/*.rs`, so the lib harness died at load with
 * STATUS_ENTRYPOINT_NOT_FOUND (0xc0000139) — no test name, nothing checked.
 *
 * Catch-all `/MANIFEST:EMBED` reaches that harness, but the same flag on bins
 * while tauri-winres still embeds RT_MANIFEST is CVT1100 (duplicate resource).
 */
const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const cargo = readFileSync(path.join(REPO, "src-tauri", "Cargo.toml"), "utf8");
const buildRs = readFileSync(path.join(REPO, "src-tauri", "build.rs"), "utf8");
const manifest = readFileSync(path.join(REPO, "src-tauri", "tests.manifest"), "utf8");

describe("Windows test binaries and the lib cdylib share the comctl32 manifest", () => {
  it("declares a cdylib that cargo test --lib will load", () => {
    const lib = cargo.match(/\[lib\]([\s\S]*?)(?=\n\[|$)/)?.[1] ?? "";
    expect(lib).toContain("cdylib");
  });

  it("embeds comctl32 once via catch-all link args, not a second RT_MANIFEST on bins", () => {
    expect(buildRs).toContain("new_without_app_manifest");
    expect(buildRs).toContain("try_build");
    expect(buildRs).not.toMatch(/tauri_build::build\s*\(\s*\)/);
    expect(buildRs).toContain("tests.manifest");
    expect(buildRs).toContain('println!("cargo:rustc-link-arg=/MANIFEST:EMBED")');
    // The path is passed bare. Wrapping it in literal quotes made mt.exe read
    // the quote as part of the file name (c1010070, LNK1327) on the runner.
    expect(buildRs).toContain('println!("cargo:rustc-link-arg=/MANIFESTINPUT:{path}")');
    expect(buildRs).not.toMatch(/MANIFESTINPUT:\\"/);
    expect(buildRs).not.toMatch(/println!\("cargo:rustc-link-arg-tests=/);
    expect(buildRs).not.toMatch(/println!\("cargo:rustc-link-arg-bins=/);
    expect(buildRs).not.toMatch(/println!\("cargo:rustc-cdylib-link-arg=/);
  });

  it("declares Common Controls v6, asInvoker trustInfo, Windows 10/11 supportedOS, and longPathAware", () => {
    expect(manifest).toContain('name="Microsoft.Windows.Common-Controls"');
    expect(manifest).toContain('version="6.0.0.0"');
    expect(manifest).toContain("<trustInfo");
    expect(manifest).toMatch(/<requestedExecutionLevel\s+[^>]*level="asInvoker"/);
    expect(manifest).toMatch(/<supportedOS\s+Id="\{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a\}"/i);
    expect(manifest).toMatch(/<longPathAware\b[^>]*>\s*true\s*<\/longPathAware>/);
  });

  it("keeps XML comments free of -- so mt.exe can parse the manifest", () => {
    const comments = [...manifest.matchAll(/<!--([\s\S]*?)-->/g)].map((m) => m[1]);
    expect(comments.length).toBeGreaterThan(0);
    for (const comment of comments) {
      expect(comment, "XML comments cannot contain -- (mt.exe c1010070)").not.toContain("--");
    }
  });
});
