import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { PLATFORM_INSTALLERS, expectedUploadNames } from "./check-release-assets.mjs";

const releaseWorkflow = readFileSync(new URL("../.github/workflows/release.yml", import.meta.url), "utf8");
const buildWorkflow = readFileSync(new URL("../.github/workflows/build-installers.yml", import.meta.url), "utf8");
const signWorkflow = readFileSync(new URL("../.github/workflows/sign-installers.yml", import.meta.url), "utf8");
const downloadAction = readFileSync(new URL("../.github/actions/download-release-assets/action.yml", import.meta.url), "utf8");
const installSh = readFileSync(new URL("../distribution/install.sh", import.meta.url), "utf8");
const installPs1 = readFileSync(new URL("../distribution/install.ps1", import.meta.url), "utf8");

describe("signing and distribution pipeline contract (Primary)", () => {
  it("exposes build-installers.yml and sign-installers.yml as reusable workflows invoked by release.yml", () => {
    expect(buildWorkflow).toMatch(/^on:\n {2}workflow_call:/m);
    expect(signWorkflow).toMatch(/^on:\n {2}workflow_call:/m);
    expect(releaseWorkflow).toContain("uses: ./.github/workflows/build-installers.yml");
    expect(releaseWorkflow).toContain("uses: ./.github/workflows/sign-installers.yml");
    expect(releaseWorkflow).toContain("sign-updater: false");
  });

  it("isolates signing secrets to each caller's release-signing environment with no secrets passthrough", () => {
    expect(signWorkflow).toContain("environment: release-signing");
    expect(signWorkflow).not.toMatch(/^\s+secrets:/m);
    expect(releaseWorkflow).not.toContain("secrets: inherit");
    expect(releaseWorkflow).not.toMatch(/^\s+secrets:/m);
    // Optional Tauri updater signing defaults to false so repos without updater pubkeys stay clean.
    const inputsBlock = signWorkflow.slice(signWorkflow.indexOf("workflow_call:"), signWorkflow.indexOf("\npermissions:"));
    expect(inputsBlock).toContain("sign-updater:");
    expect(inputsBlock).toContain("type: boolean");
    expect(inputsBlock).toContain("default: false");
    expect(signWorkflow).toContain("if: ${{ inputs.sign-updater }}");
    // Signing workflow must cover macOS Developer ID + notarization + .pkg, Windows Authenticode, Linux GPG .asc, and optional updater signing.
    expect(signWorkflow).toContain("sign-macos:");
    expect(signWorkflow).toContain("sign-windows:");
    expect(signWorkflow).toContain("Sign Linux Installers With GPG");
    expect(signWorkflow).toContain("Sign The Updater Payloads");
  });

  it("keeps download-release-assets aligned with PLATFORM_INSTALLERS in check-release-assets.mjs", () => {
    const downloaded = [...downloadAction.matchAll(/name:\s+release-assets-([a-z0-9.-]+)/g)].map((m) => m[1]).sort();
    expect(downloaded).toEqual(Object.keys(PLATFORM_INSTALLERS).sort());
  });

  it("verifies OS signatures and uploads the exact expectedUploadNames manifest in publish", () => {
    const publish = releaseWorkflow.slice(releaseWorkflow.indexOf("\n  publish:"), releaseWorkflow.indexOf("\n  attest:"));
    expect(publish).toContain("node scripts/check-release-assets.mjs --verify-signatures");
    expect(publish).toContain("--require-authenticode");
    expect(publish).toContain("expectedUploadNames");
    expect(expectedUploadNames("1.2.3")).toContain("Waylode_1.2.3_universal.pkg");
    expect(expectedUploadNames("1.2.3")).toContain("Waylode_1.2.3_amd64.deb.asc");
    expect(expectedUploadNames("1.2.3")).toContain("Waylode_1.2.3_linux_x86_64_headless.tar.gz");
  });

  it("keeps attest directly in caller release.yml so OIDC identity matches install.sh and install.ps1", () => {
    const attest = releaseWorkflow.slice(releaseWorkflow.indexOf("\n  attest:"), releaseWorkflow.indexOf("\n  verify:"));
    expect(attest).toContain("id-token: write");
    expect(attest).toContain("attestations: write");
    expect(attest).toContain("uses: sigstore/cosign-installer@");
    expect(attest).toContain("uses: actions/attest-build-provenance@");
    expect(installSh).toContain('WORKFLOW_PATH="${REPO}/.github/workflows/release.yml"');
    expect(installSh).toContain('WORKFLOW_URI="https://github.com/${WORKFLOW_PATH}@refs/tags/${VERSION}"');
    expect(installPs1).toContain('$WorkflowPath = "$Repo/.github/workflows/release.yml"');
    expect(installPs1).toContain('$WorkflowUri = "https://github.com/$WorkflowPath@refs/tags/$Version"');
  });

  it("pins every non-local uses: reference across all pipeline workflows and actions to a 40-char SHA", () => {
    const files = [
      ["release.yml", releaseWorkflow],
      ["build-installers.yml", buildWorkflow],
      ["sign-installers.yml", signWorkflow],
      ["download-release-assets/action.yml", downloadAction],
    ] as const;
    for (const [name, content] of files) {
      const uses = [...content.matchAll(/^\s*uses:\s+(\S+)/gm)].map((m) => m[1]);
      const unpinned = uses.filter((u) => !u.startsWith("./.github/") && !/@[0-9a-f]{40}$/.test(u));
      expect(unpinned, `${name} has unpinned uses`).toEqual([]);
    }
  });
});
