import { describe, expect, it } from "vitest";
import {
  goEnvForTarget,
  manviGoBuildArgs,
  readPinnedRevs,
  rustReleaseEnv,
  sidecarNamesForTarget,
  sidecarOutputName,
  targetExeSuffix,
} from "./build-sidecars.mjs";

describe("build-sidecars", () => {
  it("bundles all 5 sidecars on Unix and omits manvi on Windows", () => {
    expect(sidecarNamesForTarget("aarch64-apple-darwin")).toEqual([
      "devmap",
      "dcstore",
      "dcverify",
      "dcgrep",
      "manvi",
    ]);
    expect(sidecarNamesForTarget("x86_64-unknown-linux-gnu")).toEqual([
      "devmap",
      "dcstore",
      "dcverify",
      "dcgrep",
      "manvi",
    ]);
    expect(sidecarNamesForTarget("x86_64-pc-windows-msvc")).toEqual([
      "devmap",
      "dcstore",
      "dcverify",
      "dcgrep",
    ]);
  });

  it("formats target-suffixed Tauri externalBin output names", () => {
    expect(targetExeSuffix("x86_64-pc-windows-msvc")).toBe(".exe");
    expect(targetExeSuffix("aarch64-apple-darwin")).toBe("");
    expect(sidecarOutputName("devmap", "x86_64-pc-windows-msvc")).toBe(
      "devmap-x86_64-pc-windows-msvc.exe",
    );
    expect(sidecarOutputName("manvi", "aarch64-apple-darwin")).toBe(
      "manvi-aarch64-apple-darwin",
    );
  });

  it("enables thin LTO and symbol stripping for Rust and Go release builds", () => {
    const env = rustReleaseEnv({});
    expect(env.CARGO_PROFILE_RELEASE_LTO).toBe("thin");
    expect(env.CARGO_PROFILE_RELEASE_STRIP).toBe("symbols");
    expect(env.CARGO_PROFILE_RELEASE_OPT_LEVEL).toBe("s");

    const goArgs = manviGoBuildArgs("/tmp/manvi");
    expect(goArgs).toContain("-trimpath");
    expect(goArgs).toContain("-ldflags=-s -w");
    expect(goArgs).toContain("/tmp/manvi");
  });

  it("maps Unix Rust triples to Go cross-compile targets with CGO disabled", () => {
    expect(goEnvForTarget("aarch64-apple-darwin")).toEqual({
      GOOS: "darwin",
      GOARCH: "arm64",
      CGO_ENABLED: "0",
    });
    expect(goEnvForTarget("x86_64-apple-darwin")).toEqual({
      GOOS: "darwin",
      GOARCH: "amd64",
      CGO_ENABLED: "0",
    });
    expect(goEnvForTarget("x86_64-unknown-linux-gnu")).toEqual({
      GOOS: "linux",
      GOARCH: "amd64",
      CGO_ENABLED: "0",
    });
    expect(goEnvForTarget("aarch64-unknown-linux-gnu")).toEqual({
      GOOS: "linux",
      GOARCH: "arm64",
      CGO_ENABLED: "0",
    });
  });

  it("reads pinned 40-hex DevCouncil and Manvi revisions from tool_install/mod.rs", () => {
    const revs = readPinnedRevs();
    expect(revs.devmapRev).toMatch(/^[0-9a-f]{40}$/);
    expect(revs.manviRev).toMatch(/^[0-9a-f]{40}$/);
  });
});
