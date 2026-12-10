import { describe, expect, it } from "vitest";
import {
  buildUpdaterManifest,
  manifestFilenameForVersion,
  validateUpdaterManifest,
} from "./generate-updater-manifest.mjs";

const SAMPLE_SIG = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUldRQkFnTUVCUVlIQw==";

describe("generate-updater-manifest", () => {
  it("routes stable versions to latest.json and beta versions to beta.json", () => {
    expect(manifestFilenameForVersion("0.2.0")).toBe("latest.json");
    expect(manifestFilenameForVersion("1.10.3")).toBe("latest.json");
    expect(manifestFilenameForVersion("0.2.0-beta.1")).toBe("beta.json");
    expect(manifestFilenameForVersion("0.2.0-beta.12")).toBe("beta.json");
    expect(() => manifestFilenameForVersion("0.2.0-alpha.1")).toThrow();
    expect(() => manifestFilenameForVersion("not-a-version")).toThrow();
  });

  it("builds and validates a signed stable latest.json manifest across desktop targets", () => {
    const version = "0.2.0";
    const { filename, manifest } = buildUpdaterManifest({
      version,
      tag: `v${version}`,
      repo: "bharathvbcr/GitPulse",
      pubDate: "2026-12-09T00:00:00Z",
      notes: "Stable release notes",
      signatures: {
        [`Waylode_${version}_universal.app.tar.gz`]: SAMPLE_SIG,
        [`Waylode_${version}_amd64.AppImage`]: SAMPLE_SIG,
        [`Waylode_${version}_aarch64.AppImage`]: SAMPLE_SIG,
        [`Waylode_${version}_x64-setup.exe`]: SAMPLE_SIG,
        [`Waylode_${version}_arm64-setup.exe`]: SAMPLE_SIG,
      },
    });

    expect(filename).toBe("latest.json");
    expect(Object.keys(manifest.platforms).sort()).toEqual([
      "darwin-aarch64",
      "darwin-x86_64",
      "linux-aarch64",
      "linux-x86_64",
      "windows-aarch64",
      "windows-x86_64",
    ]);
    expect(manifest.platforms["darwin-aarch64"].url).toBe(
      "https://github.com/bharathvbcr/GitPulse/releases/download/v0.2.0/Waylode_0.2.0_universal.app.tar.gz",
    );
    expect(manifest.platforms["linux-x86_64"].url).toBe(
      "https://github.com/bharathvbcr/GitPulse/releases/download/v0.2.0/Waylode_0.2.0_amd64.AppImage",
    );
    expect(manifest.platforms["windows-x86_64"].url).toBe(
      "https://github.com/bharathvbcr/GitPulse/releases/download/v0.2.0/Waylode_0.2.0_x64-setup.exe",
    );
    expect(validateUpdaterManifest(manifest, filename)).toEqual({ ok: true, errors: [] });
  });

  it("builds and validates a signed beta.json manifest for -beta.N prereleases", () => {
    const version = "0.2.0-beta.3";
    const { filename, manifest } = buildUpdaterManifest({
      version,
      tag: `v${version}`,
      repo: "bharathvbcr/GitPulse",
      pubDate: "2026-12-09T00:00:00Z",
      signatures: {
        [`Waylode_${version}_universal.app.tar.gz.sig`]: SAMPLE_SIG,
        [`Waylode_${version}_amd64.AppImage.sig`]: SAMPLE_SIG,
      },
    });

    expect(filename).toBe("beta.json");
    expect(manifest.platforms["darwin-aarch64"].signature).toBe(SAMPLE_SIG);
    expect(manifest.platforms["linux-x86_64"].signature).toBe(SAMPLE_SIG);
    expect(validateUpdaterManifest(manifest, "beta.json")).toEqual({ ok: true, errors: [] });
    expect(validateUpdaterManifest(manifest, "latest.json").ok).toBe(false);
  });

  it("rejects insecure URLs, empty signatures, and empty platform maps", () => {
    const bad = {
      version: "0.2.0",
      notes: "",
      pub_date: "2026-12-09T00:00:00Z",
      platforms: {
        "linux-x86_64": {
          signature: "",
          url: "http://example.com/Waylode.AppImage",
        },
      },
    };
    const verdict = validateUpdaterManifest(bad, "latest.json");
    expect(verdict.ok).toBe(false);
    expect(verdict.errors.some((e) => e.includes("empty signature"))).toBe(true);
    expect(verdict.errors.some((e) => e.includes("HTTPS"))).toBe(true);
  });
});
