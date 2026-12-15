import { describe, expect, it } from "vitest";
import fs from "node:fs";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { CHANNELS, CHANNELS_WRITTEN, channelOf } from "./check-release-version.mjs";

const REPO_ROOT = path.resolve(__dirname, "..");

describe("native updater release scripts & channel schema", () => {
  it("tauri.conf.json embeds a valid Minisign Ed25519 public key", () => {
    const conf = JSON.parse(
      fs.readFileSync(path.join(REPO_ROOT, "src-tauri/tauri.conf.json"), "utf8"),
    );
    const pubkey = conf?.plugins?.updater?.pubkey;
    expect(typeof pubkey).toBe("string");
    const decodedText = Buffer.from(pubkey, "base64").toString("utf8").trim();
    const lines = decodedText.split(/\r?\n/).map((l) => l.trim()).filter(Boolean);
    const keyLine = lines.length >= 2 && lines[0].startsWith("untrusted comment:")
      ? lines[1]
      : pubkey;
    const raw = Buffer.from(keyLine, "base64");
    expect(raw.length).toBe(42);
    expect(raw.subarray(0, 2).toString("ascii")).toBe("Ed");
  });

  it("canonical channel schema is strictly stable and labs", () => {
    expect(CHANNELS).toEqual(["stable", "labs"]);
    expect(CHANNELS_WRITTEN.stable).toEqual(["stable", "labs"]);
    expect(CHANNELS_WRITTEN.labs).toEqual(["labs"]);
    expect(channelOf("1.2.3")).toBe("stable");
    expect(channelOf("1.2.3-beta.1")).toBe("labs");
  });

  it("publish-channel-manifests.mjs rejects legacy channels beta, preview, and nightly", () => {
    for (const badChannel of ["beta", "preview", "nightly"]) {
      let failed = false;
      try {
        execFileSync(
          process.execPath,
          [
            path.join(REPO_ROOT, "scripts/publish-channel-manifests.mjs"),
            "--action",
            "halt",
            "--channel",
            badChannel,
            "--reason",
            "test",
            "--dry-run",
          ],
          { stdio: "pipe" },
        );
      } catch (err: unknown) {
        failed = true;
        const stderr = (err as { stderr?: Buffer })?.stderr?.toString("utf8") ?? "";
        expect(stderr).toMatch(/stable.*labs|unknown|invalid|--channel/i);
      }
      expect(failed).toBe(true);
    }
  });

  it("sign-updater-assets.mjs prints usage with --help", () => {
    const out = execFileSync(
      process.execPath,
      [path.join(REPO_ROOT, "scripts/sign-updater-assets.mjs"), "--help"],
      { encoding: "utf8" },
    );
    expect(out).toContain("--dir");
    expect(out).toContain("--version");
  });
});
