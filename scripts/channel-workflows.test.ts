import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  CHANNELS,
  CHANNELS_WRITTEN,
  channelOf,
  normalizeChannelInput,
} from "./check-release-version.mjs";
import {
  buildManifest,
  manifestFileName,
  validateManifest,
} from "./publish-channel-manifests.mjs";
import {
  buildUpdateMeta,
  loadUpdaterPubkey,
  parseUpdaterPublicKey,
  serializeUpdateMeta,
  validateUpdateMeta,
} from "./sign-updater-assets.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

describe("unified stable/labs channel manifests and signing", () => {
  it("emits only stable and labs channels and migrates legacy beta/preview inputs", () => {
    expect(CHANNELS).toEqual(["stable", "labs"]);
    expect(CHANNELS_WRITTEN.stable).toEqual(["stable", "labs"]);
    expect(CHANNELS_WRITTEN.labs).toEqual(["labs"]);
    expect(channelOf("1.2.3")).toBe("stable");
    expect(channelOf("1.2.3-beta.1")).toBe("labs");

    const warnings: string[] = [];
    expect(normalizeChannelInput("stable", (m) => warnings.push(m))).toEqual({
      channel: "stable",
      migratedFrom: null,
    });
    expect(normalizeChannelInput("labs", (m) => warnings.push(m))).toEqual({
      channel: "labs",
      migratedFrom: null,
    });
    expect(normalizeChannelInput("beta", (m) => warnings.push(m))).toEqual({
      channel: "labs",
      migratedFrom: "beta",
    });
    expect(normalizeChannelInput("preview", (m) => warnings.push(m))).toEqual({
      channel: "labs",
      migratedFrom: "preview",
    });
    expect(warnings).toHaveLength(2);
    expect(() => normalizeChannelInput("nightly")).toThrow();
    expect(manifestFileName("stable")).toBe("latest-stable.json");
    expect(manifestFileName("labs")).toBe("latest-labs.json");
    expect(manifestFileName("beta")).toBe("latest-labs.json");
  });

  it("parses the embedded Minisign public key from src-tauri/tauri.conf.json", () => {
    const pubkey = loadUpdaterPubkey(path.join(REPO_ROOT, "src-tauri", "tauri.conf.json"));
    const parsed = parseUpdaterPublicKey(pubkey);
    expect(parsed.keyId.length).toBe(8);
  });

  it("builds and validates update-meta and channel manifests without beta/preview/nightly", () => {
    const version = "1.0.0-beta.1";
    const meta = buildUpdateMeta({
      version,
      notes: "Test labs release notes",
      minSupported: "0.2.0",
      critical: false,
      payloadSha256: () => "a".repeat(64),
    });
    expect(meta.channels).toEqual(["labs"]);
    const metaText = serializeUpdateMeta(meta);
    expect(validateUpdateMeta(metaText, version).channels).toEqual(["labs"]);

    const fakeSig = Buffer.from("x".repeat(80)).toString("base64");
    const signatures: Record<string, string> = {};
    for (const entry of Object.values(meta.platforms)) {
      signatures[entry.file] = fakeSig;
    }
    const manifest = buildManifest({
      version,
      signatures,
      pubDate: "2026-12-01T00:00:00Z",
      notes: "Test labs release notes",
      channel: "labs",
      metaText,
      metaSig: fakeSig,
      state: { halted: false, haltReason: "", percent: 25 },
    });
    const validated = validateManifest(manifest);
    expect((validated.waylode as { channel: string }).channel).toBe("labs");
    expect((validated.waylode as { rollout: { percent: number } }).rollout.percent).toBe(25);
  });

  it("includes sign-installers.yml and channel-manifests.yml workflows", () => {
    const signWf = readFileSync(
      path.join(REPO_ROOT, ".github", "workflows", "sign-installers.yml"),
      "utf8",
    );
    const chanWf = readFileSync(
      path.join(REPO_ROOT, ".github", "workflows", "channel-manifests.yml"),
      "utf8",
    );
    expect(signWf).toContain("scripts/sign-updater-assets.mjs");
    expect(chanWf).toContain("scripts/publish-channel-manifests.mjs");
    expect(chanWf).toContain("stable or labs");
  });
});
