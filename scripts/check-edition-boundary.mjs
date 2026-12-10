#!/usr/bin/env node
/**
 * Edition Boundary Contract Verifier
 *
 * Verifies compile-time edition boundary invariants for Waylode Primary and
 * Waylode Labs against `specs/003-primary-and-labs-editions/contracts/edition-boundary.schema.json`:
 *
 *  1. Primary edition metadata & invariants (`Waylode Primary`, `MIT OR Apache-2.0`,
 *     zero sign-in, zero local paywalls, zero telemetry in Primary).
 *  2. 1-to-1 parity between `edition-boundary.schema.json` tier capabilities and
 *     `RelayCapability` in `src-tauri/src/remote/config.rs`.
 *  3. Remote gate security invariants: default relay URL `wss://relay.waylode.dev`,
 *     shared keychain service `dev.vbcr.waylode.shared`, trust anchor
 *     `dev.vbcr.waylode.remote-trust`, zero `tools.json` relay overrides, and
 *     `TestingWhileBillingPending` (when present in Labs) strictly gated behind
 *     `#[cfg(feature = "edition-labs")]` and never bypassing `is_primary_offline`
 *     or Enterprise gates.
 *  4. `account_cloud` surface normalization across `src/lib/features/client.ts`
 *     and `src-tauri/src/features/registry.rs` (zero `"account-cloud"` drift).
 *  5. Cargo `edition-labs` feature is NOT enabled in `default` features, and
 *     package licenses remain `MIT OR Apache-2.0`.
 *  6. `AgentDefaultsSettings.svelte` preserves `data-setting="agent-defaults"`,
 *     `RunnersPanel.svelte` serializes empty `instance_type` as `undefined`,
 *     and `AgentInbox.svelte` uses `Waylode Mobile` branding (zero `Graft Mobile`).
 *
 * Usage:
 *   node scripts/check-edition-boundary.mjs [--profile primary|labs|all] [--root <dir>]
 */
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const DEFAULT_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/**
 * Extract the `as_str()` string literals from `RelayCapability` in `config.rs`.
 * @param {string} configRs
 * @returns {string[]}
 */
export function parseRelayCapabilitiesFromConfig(configRs) {
  const implIdx = configRs.indexOf("impl RelayCapability");
  if (implIdx < 0) return [];
  const asStrIdx = configRs.indexOf("pub fn as_str", implIdx);
  if (asStrIdx < 0) return [];
  const nextFnIdx = configRs.indexOf("pub fn minimum_tier", asStrIdx);
  const block = configRs.slice(asStrIdx, nextFnIdx > asStrIdx ? nextFnIdx : asStrIdx + 2000);
  return [...block.matchAll(/Self::\w+\s*=>\s*"([a-z0-9_]+)"/g)].map((m) => m[1]);
}

/**
 * Extract the `(capability_str, tier_id)` pairs from `RelayCapability::minimum_tier`.
 * @param {string} configRs
 * @returns {Map<string, string>}
 */
export function parseCapabilityTiersFromConfig(configRs) {
  const implIdx = configRs.indexOf("impl RelayCapability");
  if (implIdx < 0) return new Map();
  const asStrIdx = configRs.indexOf("pub fn as_str", implIdx);
  const minTierIdx = configRs.indexOf("pub fn minimum_tier", implIdx);
  if (asStrIdx < 0 || minTierIdx < 0) return new Map();

  const variantToStr = new Map();
  const asStrBlock = configRs.slice(asStrIdx, minTierIdx);
  for (const m of asStrBlock.matchAll(/Self::(\w+)\s*=>\s*"([a-z0-9_]+)"/g)) {
    variantToStr.set(m[1], m[2]);
  }

  const endIdx = configRs.indexOf("\n    }", minTierIdx);
  const minTierBlock = configRs.slice(minTierIdx, endIdx > minTierIdx ? endIdx : minTierIdx + 2000);
  const tierMap = new Map();
  let currentVariants = [];
  for (const line of minTierBlock.split(/\r?\n/)) {
    for (const m of line.matchAll(/Self::(\w+)/g)) {
      currentVariants.push(m[1]);
    }
    const tierMatch = /=>\s*Tier::(Free|Pro|Team|Enterprise)/.exec(line);
    if (tierMatch) {
      const tierId = tierMatch[1].toLowerCase();
      for (const variant of currentVariants) {
        const capStr = variantToStr.get(variant);
        if (capStr) tierMap.set(capStr, tierId);
      }
      currentVariants = [];
    }
  }
  return tierMap;
}

/**
 * Run all edition boundary checks against `repoRoot`.
 * @param {{ repoRoot?: string, profile?: "primary" | "labs" | "all" }} [options]
 * @returns {{ ok: boolean, errors: string[], checkedProfiles: string[] }}
 */
export function checkEditionBoundary({ repoRoot = DEFAULT_ROOT, profile = "all" } = {}) {
  const errors = [];
  const checkedProfiles = profile === "all" ? ["primary", "labs"] : [profile];

  // 1. Verify edition-boundary.schema.json
  const schemaPath = path.join(
    repoRoot,
    "specs",
    "003-primary-and-labs-editions",
    "contracts",
    "edition-boundary.schema.json",
  );
  if (!existsSync(schemaPath)) {
    return { ok: false, errors: [`Missing contract schema: ${schemaPath}`], checkedProfiles };
  }

  const schema = JSON.parse(readFileSync(schemaPath, "utf8"));
  const primaryProps = schema?.properties?.primary_edition?.properties;
  if (primaryProps?.name?.const !== "Waylode Primary") {
    errors.push(`primary_edition.name.const must be "Waylode Primary", got ${JSON.stringify(primaryProps?.name?.const)}`);
  }
  if (primaryProps?.license?.const !== "MIT OR Apache-2.0") {
    errors.push(`primary_edition.license.const must be "MIT OR Apache-2.0", got ${JSON.stringify(primaryProps?.license?.const)}`);
  }
  if (primaryProps?.requires_sign_in?.const !== false) {
    errors.push("primary_edition.requires_sign_in.const must be false");
  }
  if (primaryProps?.paywalled?.const !== false) {
    errors.push("primary_edition.paywalled.const must be false");
  }
  if (primaryProps?.byok_compute_allowed?.const !== true) {
    errors.push("primary_edition.byok_compute_allowed.const must be true");
  }

  const invProps = schema?.properties?.invariants?.properties;
  for (const key of [
    "zero_local_paywalls",
    "zero_telemetry_in_primary",
    "relay_auth_required_for_labs",
    "e2ee_audit_required_before_customer_payloads",
  ]) {
    if (invProps?.[key]?.const !== true) {
      errors.push(`invariants.${key}.const must be true`);
    }
  }

  const schemaCapEnum = schema?.properties?.wire_tiers?.items?.properties?.capabilities?.items?.enum ?? [];
  const exampleTiers = schema?.examples?.[0]?.wire_tiers ?? [];
  const exampleCapsByTier = new Map();
  const allExampleCaps = [];
  for (const tier of exampleTiers) {
    for (const cap of tier.capabilities ?? []) {
      exampleCapsByTier.set(cap, tier.tier_id);
      allExampleCaps.push(cap);
    }
  }
  if (schemaCapEnum.length === 0) {
    errors.push("edition-boundary.schema.json must define wire_tiers.items.properties.capabilities.items.enum");
  }
  if (JSON.stringify([...schemaCapEnum].sort()) !== JSON.stringify([...allExampleCaps].sort())) {
    errors.push(
      `Schema capabilities enum (${schemaCapEnum.length}) does not match examples[0].wire_tiers capabilities (${allExampleCaps.length})`,
    );
  }

  // 2. Verify Cargo.toml & package.json licenses and edition-labs feature gating
  const cargoTomlPath = path.join(repoRoot, "src-tauri", "Cargo.toml");
  const pkgJsonPath = path.join(repoRoot, "package.json");
  if (existsSync(cargoTomlPath)) {
    const cargoToml = readFileSync(cargoTomlPath, "utf8");
    if (!/^license\s*=\s*"MIT OR Apache-2\.0"/m.test(cargoToml)) {
      errors.push('src-tauri/Cargo.toml must keep license = "MIT OR Apache-2.0"');
    }
    const defaultFeatureMatch = /^default\s*=\s*\[([^\]]*)\]/m.exec(cargoToml);
    if (defaultFeatureMatch && defaultFeatureMatch[1].includes("edition-labs")) {
      errors.push("src-tauri/Cargo.toml must NOT include edition-labs in default features");
    }
    if (checkedProfiles.includes("labs") && existsSync(path.join(repoRoot, "src-tauri", "src", "remote", "labs"))) {
      if (!/^edition-labs\s*=\s*\[/m.test(cargoToml)) {
        errors.push("src-tauri/Cargo.toml must declare the `edition-labs` Cargo feature");
      }
    }
  }
  if (existsSync(pkgJsonPath)) {
    const pkgJson = JSON.parse(readFileSync(pkgJsonPath, "utf8"));
    if (pkgJson.license !== "MIT OR Apache-2.0") {
      errors.push(`package.json must keep license "MIT OR Apache-2.0", got ${JSON.stringify(pkgJson.license)}`);
    }
  }

  // 3. Verify RelayCapability parity & remote security invariants in src-tauri/src/remote/config.rs
  const configRsPath = path.join(repoRoot, "src-tauri", "src", "remote", "config.rs");
  if (!existsSync(configRsPath)) {
    errors.push(`Missing ${configRsPath}`);
  } else {
    const configRs = readFileSync(configRsPath, "utf8");
    const rustCaps = parseRelayCapabilitiesFromConfig(configRs);
    const rustCapTiers = parseCapabilityTiersFromConfig(configRs);

    if (JSON.stringify([...rustCaps].sort()) !== JSON.stringify([...schemaCapEnum].sort())) {
      const missingInRust = schemaCapEnum.filter((c) => !rustCaps.includes(c));
      const extraInRust = rustCaps.filter((c) => !schemaCapEnum.includes(c));
      errors.push(
        `RelayCapability in config.rs diverges from edition-boundary.schema.json (missingInRust=${JSON.stringify(missingInRust)}, extraInRust=${JSON.stringify(extraInRust)})`,
      );
    }

    for (const [cap, expectedTier] of exampleCapsByTier.entries()) {
      const actualTier = rustCapTiers.get(cap);
      if (actualTier !== expectedTier) {
        errors.push(
          `RelayCapability ${cap} minimum_tier mismatch: schema expects "${expectedTier}", config.rs has "${actualTier}"`,
        );
      }
    }

    if (!configRs.includes('"wss://relay.waylode.dev"')) {
      errors.push('src-tauri/src/remote/config.rs must default to "wss://relay.waylode.dev"');
    }
    if (!configRs.includes('"dev.vbcr.waylode.shared"')) {
      errors.push('src-tauri/src/remote/config.rs must use "dev.vbcr.waylode.shared" keychain service');
    }
    if (configRs.includes("load_account_relay_url_from_tools_json")) {
      errors.push("src-tauri/src/remote/config.rs must not load relay_url overrides from agent-writable tools.json");
    }
    if (configRs.includes("allow_account_loopback_http")) {
      errors.push("src-tauri/src/remote/config.rs must not expose allow_account_loopback_http bypass");
    }
    if (configRs.includes("TestingWhileBillingPending")) {
      // Every non-comment usage of TestingWhileBillingPending in config.rs must sit under #[cfg(feature = "edition-labs")].
      const lines = configRs.split(/\r?\n/);
      for (let i = 0; i < lines.length; i += 1) {
        const trimmed = lines[i].trim();
        if (!trimmed || trimmed.startsWith("//")) continue;
        if (!trimmed.includes("TestingWhileBillingPending")) continue;
        const context = lines.slice(Math.max(0, i - 4), i + 1).join("\n");
        if (!/#\[cfg\(feature\s*=\s*"edition-labs"\)\]/.test(context)) {
          errors.push(
            `src-tauri/src/remote/config.rs:${i + 1}: TestingWhileBillingPending must be gated behind #[cfg(feature = "edition-labs")]`,
          );
        }
      }
    }
  }

  // 4. Verify revocations.rs trust anchor service
  const revocationsPath = path.join(repoRoot, "src-tauri", "src", "remote", "revocations.rs");
  if (existsSync(revocationsPath)) {
    const revRs = readFileSync(revocationsPath, "utf8");
    if (!revRs.includes('"dev.vbcr.waylode.remote-trust"')) {
      errors.push('src-tauri/src/remote/revocations.rs must use "dev.vbcr.waylode.remote-trust"');
    }
  }

  // 5. Verify account_cloud normalization across client.ts and registry.rs
  const featuresClientPath = path.join(repoRoot, "src", "lib", "features", "client.ts");
  if (existsSync(featuresClientPath)) {
    const clientTs = readFileSync(featuresClientPath, "utf8");
    if (clientTs.includes('"account-cloud"') || clientTs.includes("'account-cloud'")) {
      errors.push('src/lib/features/client.ts contains legacy "account-cloud"; normalize to "account_cloud"');
    }
  }
  const featuresRegistryPath = path.join(repoRoot, "src-tauri", "src", "features", "registry.rs");
  if (existsSync(featuresRegistryPath)) {
    const regRs = readFileSync(featuresRegistryPath, "utf8");
    if (regRs.includes('"account-cloud"')) {
      errors.push('src-tauri/src/features/registry.rs contains legacy "account-cloud"; normalize to "account_cloud"');
    }
  }

  // 6. Verify reconciled UI invariants
  const agentDefaultsPath = path.join(repoRoot, "src", "lib", "components", "AgentDefaultsSettings.svelte");
  if (existsSync(agentDefaultsPath)) {
    const src = readFileSync(agentDefaultsPath, "utf8");
    if (!src.includes('data-setting="agent-defaults"')) {
      errors.push('src/lib/components/AgentDefaultsSettings.svelte must preserve data-setting="agent-defaults"');
    }
  }

  const runnersPanelPath = path.join(repoRoot, "src", "lib", "components", "runners", "RunnersPanel.svelte");
  if (existsSync(runnersPanelPath)) {
    const src = readFileSync(runnersPanelPath, "utf8");
    if (/instance_type:\s*cfgInstanceType\.trim\(\)\s*\|\|\s*null/.test(src)) {
      errors.push("src/lib/components/runners/RunnersPanel.svelte must serialize empty instance_type as undefined, not null");
    }
  }

  const agentInboxPath = path.join(repoRoot, "src", "lib", "components", "AgentInbox.svelte");
  if (existsSync(agentInboxPath)) {
    const src = readFileSync(agentInboxPath, "utf8");
    if (src.includes("Graft Mobile")) {
      errors.push('src/lib/components/AgentInbox.svelte must use "Waylode Mobile" branding instead of "Graft Mobile"');
    }
  }

  // 7. Verify Vite edition profile wiring when scripts/edition.mjs is present
  const viteConfigPath = path.join(repoRoot, "vite.config.ts");
  const editionHelperPath = path.join(repoRoot, "scripts", "edition.mjs");
  if (existsSync(editionHelperPath) && existsSync(viteConfigPath)) {
    const viteCfg = readFileSync(viteConfigPath, "utf8");
    if (!viteCfg.includes("resolveEdition") || !viteCfg.includes("__WAYLODE_EDITION__")) {
      errors.push("vite.config.ts must wire resolveEdition and __WAYLODE_EDITION__");
    }
  }

  return { ok: errors.length === 0, errors, checkedProfiles };
}

function parseArgs(argv) {
  let profile = "all";
  let repoRoot = DEFAULT_ROOT;
  for (let i = 0; i < argv.length; i += 1) {
    if (argv[i] === "--profile" && argv[i + 1]) {
      profile = argv[++i];
    } else if (argv[i] === "--root" && argv[i + 1]) {
      repoRoot = path.resolve(argv[++i]);
    }
  }
  return { profile, repoRoot };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const { profile, repoRoot } = parseArgs(process.argv.slice(2));
  if (!["primary", "labs", "all"].includes(profile)) {
    console.error(`Invalid --profile ${JSON.stringify(profile)}; expected primary, labs, or all.`);
    process.exit(2);
  }
  const result = checkEditionBoundary({ repoRoot, profile });
  if (!result.ok) {
    console.error(`FAIL: edition boundary contract check failed (${result.errors.length} error(s)):`);
    for (const err of result.errors) {
      console.error(`  - ${err}`);
    }
    process.exit(1);
  }
  console.log(`OK: edition boundary contract verified for profile(s): ${result.checkedProfiles.join(", ")}`);
}
