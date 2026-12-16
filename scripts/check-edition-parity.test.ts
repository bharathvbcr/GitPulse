import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import {
  checkFeatureSurfaceParity,
  checkLocalContractChecksum,
  checkRelayCapabilityParity,
  checkSharedSvelteParity,
  collect,
  summarize,
} from "./check-edition-parity.mjs";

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

afterEach(() => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop()!;
    rmSync(dir, { recursive: true, force: true });
  }
});

describe("check-edition-parity", () => {
  it("passes on the current repository checkout", () => {
    const result = collect();
    const { ok, summary } = summarize(result.rows);
    expect(ok, summary).toBe(true);
    for (const row of result.rows) {
      expect(["match", "absent"]).toContain(row.verdict);
    }
  });

  it("reports absent for sibling checks when sibling checkout is missing (single-repo CI)", () => {
    const result = collect({ sibling: "/nonexistent/waylode-sibling-checkout" });
    const { ok } = summarize(result.rows);
    expect(ok).toBe(true);
    const siblingRows = result.rows.filter((r) => r.verdict === "absent");
    expect(siblingRows.length).toBeGreaterThanOrEqual(2);
  });

  it("fails when an unallowlisted diff is injected into a shared Svelte component", () => {
    const repoA = makeTempDir("parity-a-");
    const repoB = makeTempDir("parity-b-");
    writeFile(repoA, "src/lib/components/Foo.svelte", "<p>core</p>\n");
    writeFile(repoB, "src/lib/components/Foo.svelte", "<p>labs-drift</p>\n");
    writeFile(repoA, "contracts/svelte-parity-allowlist.json", JSON.stringify({ allowlist: {} }));

    const row = checkSharedSvelteParity(repoA, repoB);
    expect(row.verdict).toBe("stale");
    expect(row.detail).toContain("src/lib/components/Foo.svelte");
  });

  it("passes when a differing shared Svelte component is in the reviewed allowlist", () => {
    const repoA = makeTempDir("parity-a-");
    const repoB = makeTempDir("parity-b-");
    writeFile(repoA, "src/lib/components/Foo.svelte", "<p>core</p>\n");
    writeFile(repoB, "src/lib/components/Foo.svelte", "<p>labs</p>\n");
    writeFile(
      repoA,
      "contracts/svelte-parity-allowlist.json",
      JSON.stringify({ allowlist: { "src/lib/components/Foo.svelte": "Approved Labs feature" } }),
    );

    const row = checkSharedSvelteParity(repoA, repoB);
    expect(row.verdict).toBe("match");
  });

  it("fails when a Rust RelayCapability string mismatches edition-boundary.schema.json", () => {
    const repo = makeTempDir("parity-cap-");
    const schema = JSON.stringify({
      examples: [
        {
          wire_tiers: [
            { tier_id: "free", capabilities: ["share_receiving_inbox"] },
            { tier_id: "pro", capabilities: ["device_sync"] },
          ],
        },
      ],
    });
    writeFile(repo, "contracts/edition-boundary.schema.json", schema);
    writeFile(
      repo,
      "src-tauri/src/remote/config.rs",
      `
      pub enum Tier { Free, Pro }
      impl Tier {
        pub fn as_str(self) -> &'static str {
          match self {
            Tier::Free => "free",
            Tier::Pro => "pro",
          }
        }
      }
      pub enum RelayCapability { ShareReceivingInbox, DeviceSync }
      impl RelayCapability {
        pub fn as_str(self) -> &'static str {
          match self {
            Self::ShareReceivingInbox => "share_receiving_inbox",
            Self::DeviceSync => "device_sync_typo",
          }
        }
        pub fn minimum_tier(self) -> Tier {
          match self {
            Self::ShareReceivingInbox => Tier::Free,
            Self::DeviceSync => Tier::Pro,
          }
        }
      }
      `,
    );

    const row = checkRelayCapabilityParity(repo);
    expect(row.verdict).toBe("stale");
    expect(row.detail).toContain("device_sync");
    expect(row.detail).toContain("device_sync_typo");
  });

  it("fails when a RelayCapability is assigned to the wrong minimum_tier", () => {
    const repo = makeTempDir("parity-tier-");
    const schema = JSON.stringify({
      examples: [
        {
          wire_tiers: [
            { tier_id: "free", capabilities: ["share_receiving_inbox"] },
            { tier_id: "pro", capabilities: ["device_sync"] },
          ],
        },
      ],
    });
    writeFile(repo, "contracts/edition-boundary.schema.json", schema);
    writeFile(
      repo,
      "src-tauri/src/remote/config.rs",
      `
      pub enum Tier { Free, Pro }
      impl Tier {
        pub fn as_str(self) -> &'static str {
          match self {
            Tier::Free => "free",
            Tier::Pro => "pro",
          }
        }
      }
      pub enum RelayCapability { ShareReceivingInbox, DeviceSync }
      impl RelayCapability {
        pub fn as_str(self) -> &'static str {
          match self {
            Self::ShareReceivingInbox => "share_receiving_inbox",
            Self::DeviceSync => "device_sync",
          }
        }
        pub fn minimum_tier(self) -> Tier {
          match self {
            Self::ShareReceivingInbox | Self::DeviceSync => Tier::Free,
          }
        }
      }
      `,
    );

    const row = checkRelayCapabilityParity(repo);
    expect(row.verdict).toBe("stale");
    expect(row.detail).toContain("tier mismatch");
    expect(row.detail).toContain("device_sync");
  });

  it("fails unverifiable when spec copy of edition-boundary.schema.json is missing", () => {
    const repo = makeTempDir("parity-spec-");
    const content = '{"schema_version":1}\n';
    writeFile(repo, "contracts/edition-boundary.schema.json", content);
    const hash = createHash("sha256").update(content).digest("hex");
    writeFile(repo, "contracts/CHECKSUMS", `${hash}  edition-boundary.schema.json\n`);

    const row = checkLocalContractChecksum(repo);
    expect(row.verdict).toBe("unverifiable");
    expect(row.detail).toContain("specs/003-primary-and-labs-editions/contracts/edition-boundary.schema.json");
  });

  it("fails when features/client.ts surface IDs diverge from features/registry.rs", () => {
    const repo = makeTempDir("parity-feat-");
    writeFile(
      repo,
      "src-tauri/src/features/registry.rs",
      `FeatureDef { id: "audit_export", settings: &["account_cloud"] }`,
    );
    writeFile(
      repo,
      "src/lib/features/client.ts",
      `{ id: "audit_export", surfaces: { settings: ["account-cloud"] } }`,
    );

    const row = checkFeatureSurfaceParity(repo);
    expect(row.verdict).toBe("stale");
    expect(row.detail).toContain("audit_export");
  });

  it("fails when contracts/edition-boundary.schema.json does not match contracts/CHECKSUMS", () => {
    const repo = makeTempDir("parity-sum-");
    const content = '{"schema_version":1}\n';
    writeFile(repo, "contracts/edition-boundary.schema.json", content);
    const wrongHash = createHash("sha256").update("different").digest("hex");
    writeFile(repo, "contracts/CHECKSUMS", `${wrongHash}  edition-boundary.schema.json\n`);

    const row = checkLocalContractChecksum(repo);
    expect(row.verdict).toBe("stale");
  });

  it("verifies identity-migration.json checksum and packaging alignment in collect()", () => {
    const result = collect();
    const manifestRow = result.rows.find((r) => r.reader.includes("identity-migration.json"));
    const packagingRow = result.rows.find((r) => r.reader.includes("Packaging"));
    expect(manifestRow).toBeDefined();
    expect(manifestRow!.verdict).toBe("match");
    expect(packagingRow).toBeDefined();
    expect(packagingRow!.verdict).toBe("match");
  });
});
