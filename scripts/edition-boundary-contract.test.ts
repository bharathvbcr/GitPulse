import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  checkEditionBoundary,
  parseCapabilityTiersFromConfig,
  parseRelayCapabilitiesFromConfig,
} from "./check-edition-boundary.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

describe("edition boundary contract (Waylode Primary)", () => {
  it("passes Primary edition boundary contract verification", () => {
    const result = checkEditionBoundary({ repoRoot: REPO_ROOT, profile: "primary" });
    expect(result.errors).toEqual([]);
    expect(result.ok).toBe(true);
  });

  it("matches every RelayCapability variant and tier with edition-boundary.schema.json", () => {
    const schema = JSON.parse(
      readFileSync(
        path.join(
          REPO_ROOT,
          "specs",
          "003-primary-and-labs-editions",
          "contracts",
          "edition-boundary.schema.json",
        ),
        "utf8",
      ),
    );
    const configRs = readFileSync(path.join(REPO_ROOT, "src-tauri", "src", "remote", "config.rs"), "utf8");
    const rustCaps = parseRelayCapabilitiesFromConfig(configRs);
    const rustTiers = parseCapabilityTiersFromConfig(configRs);

    const schemaEnum: string[] = schema.properties.wire_tiers.items.properties.capabilities.items.enum;
    expect([...rustCaps].sort()).toEqual([...schemaEnum].sort());

    for (const tier of schema.examples[0].wire_tiers) {
      for (const cap of tier.capabilities) {
        expect(rustTiers.get(cap)).toBe(tier.tier_id);
      }
    }
  });
});
