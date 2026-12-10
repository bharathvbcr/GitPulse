#!/usr/bin/env node
/**
 * Canonical privacy data-flow manifest validator, digest calculator, and
 * cross-repository disclosure generator/checker.
 *
 * Usage:
 *   node scripts/sync-privacy-manifest.mjs           # Write generated sections
 *   node scripts/sync-privacy-manifest.mjs --check   # Verify zero drift (exit 1 on drift)
 */

import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);

export const MANIFEST_REL_PATH =
  "specs/003-primary-and-labs-editions/contracts/privacy-data-flows.json";
export const SCHEMA_REL_PATH =
  "specs/003-primary-and-labs-editions/contracts/privacy-data-flows.schema.json";
export const EDITION_SCHEMA_REL_PATH =
  "specs/003-primary-and-labs-editions/contracts/edition-boundary.schema.json";
export const PORTFOLIO_DATA_REL_PATH = "src/data/privacyDisclosures.js";

const REQUIRED_METERED_CAPABILITIES = [
  "metered_bedrock_inference",
  "hosted_sandboxed_vms",
  "labs_credit_bounty_ledger",
];

/**
 * Deterministic canonical JSON serialization (recursively sorted object keys,
 * compact formatting). Matches Rust's BTreeMap + compact JSON serializer byte-for-byte.
 */
export function canonicalizeJson(value) {
  if (value === null || typeof value !== "object") {
    return JSON.stringify(value);
  }
  if (Array.isArray(value)) {
    return `[${value.map((item) => canonicalizeJson(item)).join(",")}]`;
  }
  const keys = Object.keys(value).sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
  const entries = keys.map((key) => `${JSON.stringify(key)}:${canonicalizeJson(value[key])}`);
  return `{${entries.join(",")}}`;
}

/**
 * Computes the canonical SHA-256 digest of the metered-compute manifest section.
 * Any change to `manifest_version`, `metered_compute_policy`, or any `labs_metered`
 * flow changes this digest and forces fresh user consent in the Labs runtime.
 */
export function computeMeteredManifestDigest(manifest) {
  const meteredFlows = (manifest.flows ?? [])
    .filter((flow) => flow.edition_tier === "labs_metered")
    .slice()
    .sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
  const payload = {
    manifest_version: manifest.manifest_version,
    metered_compute_policy: manifest.metered_compute_policy,
    metered_flows: meteredFlows,
  };
  const canonical = canonicalizeJson(payload);
  const hex = createHash("sha256").update(canonical, "utf8").digest("hex");
  return `sha256:${hex}`;
}

/**
 * Validates `privacy-data-flows.json` against the Draft 2020-12 schema constraints
 * without requiring third-party runtime packages.
 */
export function validateManifest(manifest, schema) {
  const errors = [];
  if (!manifest || typeof manifest !== "object" || Array.isArray(manifest)) {
    return ["manifest root must be a JSON object"];
  }
  if (!schema || schema.$schema !== "https://json-schema.org/draft/2020-12/schema") {
    errors.push("schema must declare Draft 2020-12 ($schema)");
  }

  const rootRequired = schema.required ?? [];
  const rootAllowed = new Set(Object.keys(schema.properties ?? {}));
  for (const req of rootRequired) {
    if (!(req in manifest)) {
      errors.push(`missing required root property '${req}'`);
    }
  }
  for (const key of Object.keys(manifest)) {
    if (!rootAllowed.has(key)) {
      errors.push(`unexpected root property '${key}'`);
    }
  }

  if (manifest.schema_version !== 1) {
    errors.push(`schema_version must be 1 (got ${JSON.stringify(manifest.schema_version)})`);
  }
  if (
    typeof manifest.manifest_version !== "string" ||
    !/^[0-9]{4}-[0-9]{2}-[0-9]{2}\.[0-9]+$/.test(manifest.manifest_version)
  ) {
    errors.push(
      `manifest_version must match YYYY-MM-DD.N (got ${JSON.stringify(manifest.manifest_version)})`,
    );
  }

  const policy = manifest.metered_compute_policy;
  if (!policy || typeof policy !== "object" || Array.isArray(policy)) {
    errors.push("metered_compute_policy must be an object");
  } else {
    if (policy.e2ee !== false) errors.push("metered_compute_policy.e2ee must be false");
    if (policy.harness_lock !== "manvi") {
      errors.push("metered_compute_policy.harness_lock must be 'manvi'");
    }
    if (policy.hard_spend_caps_required !== true) {
      errors.push("metered_compute_policy.hard_spend_caps_required must be true");
    }
    if (policy.explicit_digest_consent_required !== true) {
      errors.push("metered_compute_policy.explicit_digest_consent_required must be true");
    }
    if (!Number.isInteger(policy.cohort_size_limit) || policy.cohort_size_limit < 1) {
      errors.push("metered_compute_policy.cohort_size_limit must be an integer >= 1");
    }
    const grants = policy.default_grants_usd;
    if (
      !grants ||
      typeof grants !== "object" ||
      typeof grants.metered_bedrock_inference !== "number" ||
      typeof grants.hosted_sandboxed_vms !== "number"
    ) {
      errors.push(
        "metered_compute_policy.default_grants_usd must specify numeric metered_bedrock_inference and hosted_sandboxed_vms",
      );
    }
  }

  if (!Array.isArray(manifest.flows) || manifest.flows.length === 0) {
    errors.push("flows must be a non-empty array");
    return errors;
  }

  const flowSchema = schema.properties?.flows?.items ?? {};
  const flowRequired = flowSchema.required ?? [];
  const flowProps = flowSchema.properties ?? {};
  const flowAllowed = new Set(Object.keys(flowProps));
  const editionTiers = new Set(flowProps.edition_tier?.enum ?? []);
  const transportClasses = new Set(flowProps.transport_security_class?.enum ?? []);
  const optInReqs = new Set(flowProps.opt_in_requirement?.enum ?? []);
  const validSurfaces = new Set(flowProps.surfaces?.items?.enum ?? []);

  const seenIds = new Set();
  const seenMeteredCaps = new Set();

  for (let i = 0; i < manifest.flows.length; i += 1) {
    const flow = manifest.flows[i];
    const prefix = `flows[${i}] (${flow?.id ?? "unknown"})`;
    if (!flow || typeof flow !== "object" || Array.isArray(flow)) {
      errors.push(`${prefix} must be an object`);
      continue;
    }
    for (const req of flowRequired) {
      if (!(req in flow)) {
        errors.push(`${prefix}: missing required property '${req}'`);
      }
    }
    for (const key of Object.keys(flow)) {
      if (!flowAllowed.has(key)) {
        errors.push(`${prefix}: unexpected property '${key}'`);
      }
    }
    if (typeof flow.id !== "string" || !/^[a-z][a-z0-9_]*$/.test(flow.id)) {
      errors.push(`${prefix}: id must match ^[a-z][a-z0-9_]*$`);
    } else if (seenIds.has(flow.id)) {
      errors.push(`${prefix}: duplicate flow id '${flow.id}'`);
    } else {
      seenIds.add(flow.id);
    }
    if (!editionTiers.has(flow.edition_tier)) {
      errors.push(`${prefix}: invalid edition_tier '${flow.edition_tier}'`);
    }
    if (!transportClasses.has(flow.transport_security_class)) {
      errors.push(`${prefix}: invalid transport_security_class '${flow.transport_security_class}'`);
    }
    if (!optInReqs.has(flow.opt_in_requirement)) {
      errors.push(`${prefix}: invalid opt_in_requirement '${flow.opt_in_requirement}'`);
    }
    if (typeof flow.e2ee !== "boolean") {
      errors.push(`${prefix}: e2ee must be a boolean`);
    }
    if (flow.capability_id !== null && typeof flow.capability_id !== "string") {
      errors.push(`${prefix}: capability_id must be string or null`);
    }
    if (!Array.isArray(flow.surfaces) || flow.surfaces.length === 0) {
      errors.push(`${prefix}: surfaces must be a non-empty array`);
    } else {
      const seenSurfaces = new Set();
      for (const s of flow.surfaces) {
        if (!validSurfaces.has(s)) {
          errors.push(`${prefix}: invalid surface '${s}'`);
        }
        if (seenSurfaces.has(s)) {
          errors.push(`${prefix}: duplicate surface '${s}'`);
        }
        seenSurfaces.add(s);
      }
    }

    if (flow.edition_tier === "labs_metered") {
      if (flow.e2ee !== false) {
        errors.push(`${prefix}: labs_metered flow MUST declare e2ee: false`);
      }
      if (flow.transport_security_class !== "tls_metered_no_e2ee") {
        errors.push(`${prefix}: labs_metered flow MUST use transport_security_class 'tls_metered_no_e2ee'`);
      }
      if (flow.opt_in_requirement !== "labs_metered_digest_consent") {
        errors.push(`${prefix}: labs_metered flow MUST require 'labs_metered_digest_consent'`);
      }
      if (flow.hard_spend_cap_required !== true) {
        errors.push(`${prefix}: labs_metered flow MUST declare hard_spend_cap_required: true`);
      }
      if (flow.harness_lock !== "manvi") {
        errors.push(`${prefix}: labs_metered flow MUST declare harness_lock: 'manvi'`);
      }
      if (typeof flow.capability_id === "string") {
        seenMeteredCaps.add(flow.capability_id);
      }
    }
  }

  for (const cap of REQUIRED_METERED_CAPABILITIES) {
    if (!seenMeteredCaps.has(cap)) {
      errors.push(`missing required labs_metered capability '${cap}' in manifest`);
    }
  }

  return errors;
}

function escapeCell(text) {
  return String(text).replace(/\|/g, "\\|").replace(/\r?\n/g, " ");
}

function formatPrimaryNetworkTable(manifest) {
  const primaryFlows = manifest.flows.filter(
    (f) =>
      (f.edition_tier === "primary_local" || f.edition_tier === "primary_byok") &&
      f.surfaces.includes("privacy"),
  );
  const lines = [
    "| Feature / Path | Default State | Destination | Subprocessor | Data Leaving Your Device | Retention | Safeguards |",
    "| --- | --- | --- | --- | --- | --- | --- |",
  ];
  for (const f of primaryFlows) {
    lines.push(
      `| **${escapeCell(f.name)}** | ${escapeCell(f.default_state)} | ${escapeCell(f.destination)} | ${escapeCell(f.subprocessor)} | ${escapeCell(f.data_leaving_device)} | ${escapeCell(f.retention_window)} | ${escapeCell(f.safeguards)} |`,
    );
  }
  return lines.join("\n");
}

function formatPrimaryTelemetryTable(manifest) {
  const primaryTelemetryFlows = manifest.flows.filter(
    (f) =>
      (f.edition_tier === "primary_local" || f.edition_tier === "primary_byok") &&
      f.surfaces.includes("telemetry"),
  );
  const lines = [
    "| Path | Default | Subprocessor | Data Leaving Device | Retention | Safeguards |",
    "| --- | --- | --- | --- | --- | --- |",
  ];
  for (const f of primaryTelemetryFlows) {
    lines.push(
      `| **${escapeCell(f.name)}** | ${escapeCell(f.default_state)} | ${escapeCell(f.subprocessor)} | ${escapeCell(f.data_leaving_device)} | ${escapeCell(f.retention_window)} | ${escapeCell(f.safeguards)} |`,
    );
  }
  return lines.join("\n");
}

function formatLabsE2eeTable(manifest) {
  const e2eeFlows = manifest.flows.filter(
    (f) => f.edition_tier === "labs_e2ee_relay" && f.surfaces.includes("privacy"),
  );
  const lines = [
    "| Data Type | Transport / E2EE | Subprocessor | What Leaves Your Device | Retention | Safeguards |",
    "| --- | --- | --- | --- | --- | --- |",
  ];
  for (const f of e2eeFlows) {
    const transport = f.e2ee ? `E2EE (\`${f.transport_security_class}\`)` : `TLS (\`${f.transport_security_class}\`)`;
    lines.push(
      `| **${escapeCell(f.name)}** | ${transport} | ${escapeCell(f.subprocessor)} | ${escapeCell(f.data_leaving_device)} | ${escapeCell(f.retention_window)} | ${escapeCell(f.safeguards)} |`,
    );
  }
  return lines.join("\n");
}

function formatLabsMeteredTable(manifest, digest) {
  const meteredFlows = manifest.flows.filter((f) => f.edition_tier === "labs_metered");
  const policy = manifest.metered_compute_policy;
  const lines = [
    `> **Manifest version:** \`${manifest.manifest_version}\` · **Metered consent digest:** \`${digest}\` · **E2EE:** \`false\` · **Harness lock:** \`${policy.harness_lock}\` · **Cohort grants:** $${policy.default_grants_usd.metered_bedrock_inference} Bedrock / $${policy.default_grants_usd.hosted_sandboxed_vms} Sandboxed VMs (hard spend caps enforced).`,
    "",
    "| Capability | E2EE | Subprocessor | Data Leaving Your Device | Retention | Consent & Spend Cap Gate |",
    "| --- | --- | --- | --- | --- | --- |",
  ];
  for (const f of meteredFlows) {
    lines.push(
      `| **${escapeCell(f.name)}** | \`${f.e2ee}\` | ${escapeCell(f.subprocessor)} | ${escapeCell(f.data_leaving_device)} | ${escapeCell(f.retention_window)} | ${escapeCell(f.safeguards)} |`,
    );
  }
  return lines.join("\n");
}

function formatLabsTelemetryTable(manifest, digest) {
  const labsTelemetryFlows = manifest.flows.filter(
    (f) =>
      (f.edition_tier === "labs_e2ee_relay" || f.edition_tier === "labs_metered") &&
      f.surfaces.includes("telemetry"),
  );
  const lines = [
    `> **Manifest version:** \`${manifest.manifest_version}\` · **Metered consent digest:** \`${digest}\``,
    "",
    "| Feature | Default | E2EE | Subprocessor | Data Sent When Explicitly Enabled | Retention & Controls |",
    "| --- | --- | --- | --- | --- | --- |",
  ];
  for (const f of labsTelemetryFlows) {
    lines.push(
      `| **${escapeCell(f.name)}** | ${escapeCell(f.default_state)} | \`${f.e2ee}\` | ${escapeCell(f.subprocessor)} | ${escapeCell(f.data_leaving_device)} | ${escapeCell(f.retention_window)} — ${escapeCell(f.safeguards)} |`,
    );
  }
  return lines.join("\n");
}

function formatPortfolioModule(manifest, digest) {
  const primaryFlows = manifest.flows
    .filter(
      (f) =>
        (f.edition_tier === "primary_local" || f.edition_tier === "primary_byok") &&
        f.surfaces.includes("portfolio"),
    )
    .map((f) => ({
      id: f.id,
      name: f.name.replace(/\*\*/g, "").replace(/`/g, ""),
      defaultState: f.default_state.replace(/\*\*/g, "").replace(/`/g, ""),
      destination: f.destination.replace(/`/g, ""),
      subprocessor: f.subprocessor.replace(/`/g, ""),
      dataLeavingDevice: f.data_leaving_device.replace(/`/g, ""),
      retentionWindow: f.retention_window.replace(/`/g, ""),
    }));

  const labsPreviewItems = manifest.flows
    .filter((f) => f.surfaces.includes("portfolio") && f.portfolio_tier_badge && f.portfolio_summary)
    .map((f) => ({
      id: f.id,
      tier: f.portfolio_tier_badge,
      title: f.name.replace(/\s*\(`[^`]+`\)/g, "").replace(/\*\*/g, "").replace(/`/g, ""),
      summary: f.portfolio_summary,
      e2ee: f.e2ee,
      subprocessor: f.subprocessor.replace(/`/g, ""),
      metered: f.edition_tier === "labs_metered",
    }));

  const meteredFlows = manifest.flows
    .filter((f) => f.edition_tier === "labs_metered")
    .map((f) => ({
      id: f.id,
      capabilityId: f.capability_id,
      name: f.name.replace(/\s*\(`[^`]+`\)/g, ""),
      e2ee: f.e2ee,
      subprocessor: f.subprocessor.replace(/`/g, ""),
      retentionWindow: f.retention_window,
      harnessLock: f.harness_lock,
      hardSpendCapRequired: f.hard_spend_cap_required,
    }));

  const primarySummary =
    "Waylode Primary requires no account, adds no analytics dependency, and includes no metered compute calls. Repository state, task boards, and code maps stay local on your machine; network traffic occurs only for Git remotes, GitHub operations, opt-in release checks, user-configured BYOK AI providers, and explicit user-initiated crash reports.";

  return `// AUTO-GENERATED from GitPulse/specs/003-primary-and-labs-editions/contracts/privacy-data-flows.json
// Do not edit manually. Run \`node scripts/sync-privacy-manifest.mjs\` in GitPulse to update.

export const PRIVACY_MANIFEST_VERSION = ${JSON.stringify(manifest.manifest_version)};
export const METERED_COMPUTE_DIGEST = ${JSON.stringify(digest)};
export const METERED_COMPUTE_POLICY = ${JSON.stringify(manifest.metered_compute_policy, null, 2)};
export const PRIMARY_PRIVACY_SUMMARY = ${JSON.stringify(primarySummary)};

export const PRIMARY_NETWORK_FLOWS = ${JSON.stringify(primaryFlows, null, 2)};

export const LABS_PREVIEW_ITEMS = ${JSON.stringify(labsPreviewItems, null, 2)};

export const METERED_COMPUTE_FLOWS = ${JSON.stringify(meteredFlows, null, 2)};
`;
}

function replaceMarkedSection(content, markerName, renderedBody, filePath) {
  const startTag = `<!-- privacy-manifest:${markerName}:start -->`;
  const endTag = `<!-- privacy-manifest:${markerName}:end -->`;
  const startIdx = content.indexOf(startTag);
  const endIdx = content.indexOf(endTag);
  if (startIdx === -1 || endIdx === -1 || endIdx < startIdx) {
    throw new Error(
      `Missing or malformed marker pair '${startTag}' .. '${endTag}' in ${filePath}`,
    );
  }
  const before = content.slice(0, startIdx + startTag.length);
  const after = content.slice(endIdx);
  return `${before}\n${renderedBody}\n${after}`;
}

function applyFileUpdate(filePath, expectedContent, checkOnly, diffs) {
  const currentContent = existsSync(filePath) ? readFileSync(filePath, "utf8") : null;
  if (currentContent === expectedContent) {
    return;
  }
  if (checkOnly) {
    diffs.push(filePath);
  } else {
    mkdirSync(path.dirname(filePath), { recursive: true });
    writeFileSync(filePath, expectedContent, "utf8");
  }
}

export function syncPrivacyManifest(options = {}) {
  const checkOnly = Boolean(options.checkOnly);
  const currentRepoRoot = path.resolve(options.currentRepoRoot ?? path.resolve(__dirname, ".."));

  // Detect whether currentRepoRoot is GitPulse (Primary) or GitPulse-labs
  const isCurrentLabs = existsSync(path.join(currentRepoRoot, "src-tauri/src/features/registry.rs"));
  const primaryRoot = options.primaryRoot
    ? path.resolve(options.primaryRoot)
    : isCurrentLabs
      ? path.resolve(currentRepoRoot, "../GitPulse")
      : currentRepoRoot;
  const labsRoot = options.labsRoot
    ? path.resolve(options.labsRoot)
    : isCurrentLabs
      ? currentRepoRoot
      : path.resolve(currentRepoRoot, "../GitPulse-labs");
  const portfolioRoot = options.portfolioRoot
    ? path.resolve(options.portfolioRoot)
    : path.resolve(currentRepoRoot, "../Portfolio-VBCR");

  const sourceRoot = existsSync(path.join(primaryRoot, MANIFEST_REL_PATH))
    ? primaryRoot
    : currentRepoRoot;
  const manifestPath = path.resolve(options.manifestPath ?? path.join(sourceRoot, MANIFEST_REL_PATH));
  const schemaPath = path.resolve(options.schemaPath ?? path.join(sourceRoot, SCHEMA_REL_PATH));

  const manifestRaw = readFileSync(manifestPath, "utf8");
  const schemaRaw = readFileSync(schemaPath, "utf8");
  const manifest = JSON.parse(manifestRaw);
  const schema = JSON.parse(schemaRaw);

  const validationErrors = validateManifest(manifest, schema);
  if (validationErrors.length > 0) {
    throw new Error(`Manifest validation failed:\n- ${validationErrors.join("\n- ")}`);
  }

  const digest = computeMeteredManifestDigest(manifest);
  const diffs = [];
  const checkedTargets = [];

  const primaryNetworkTable = formatPrimaryNetworkTable(manifest);
  const primaryTelemetryTable = formatPrimaryTelemetryTable(manifest);
  const labsE2eeTable = formatLabsE2eeTable(manifest);
  const labsMeteredTable = formatLabsMeteredTable(manifest, digest);
  const labsTelemetryTable = formatLabsTelemetryTable(manifest, digest);

  // 1. Primary repo (GitPulse)
  if (existsSync(path.join(primaryRoot, "PRIVACY.md")) && !existsSync(path.join(primaryRoot, "src-tauri/src/features/registry.rs"))) {
    const primaryPrivacyPath = path.join(primaryRoot, "PRIVACY.md");
    const primaryTelemetryPath = path.join(primaryRoot, "TELEMETRY.md");
    const primaryLabsDocPath = path.join(primaryRoot, "docs/LABS.md");

    applyFileUpdate(
      primaryPrivacyPath,
      replaceMarkedSection(
        readFileSync(primaryPrivacyPath, "utf8"),
        "primary-network-egress",
        primaryNetworkTable,
        primaryPrivacyPath,
      ),
      checkOnly,
      diffs,
    );
    applyFileUpdate(
      primaryTelemetryPath,
      replaceMarkedSection(
        readFileSync(primaryTelemetryPath, "utf8"),
        "primary-telemetry-summary",
        primaryTelemetryTable,
        primaryTelemetryPath,
      ),
      checkOnly,
      diffs,
    );
    applyFileUpdate(
      primaryLabsDocPath,
      replaceMarkedSection(
        readFileSync(primaryLabsDocPath, "utf8"),
        "labs-metered-summary",
        labsMeteredTable,
        primaryLabsDocPath,
      ),
      checkOnly,
      diffs,
    );
    checkedTargets.push("GitPulse");
  }

  // 2. Labs repo (GitPulse-labs)
  if (existsSync(path.join(labsRoot, "PRIVACY.md")) && existsSync(path.join(labsRoot, "src-tauri/src/features/registry.rs"))) {
    // Mirror canonical manifest & schemas if primaryRoot is distinct and present
    if (primaryRoot !== labsRoot && existsSync(path.join(primaryRoot, MANIFEST_REL_PATH))) {
      applyFileUpdate(path.join(labsRoot, MANIFEST_REL_PATH), manifestRaw, checkOnly, diffs);
      applyFileUpdate(path.join(labsRoot, SCHEMA_REL_PATH), schemaRaw, checkOnly, diffs);
      const editionSchemaPath = path.join(primaryRoot, EDITION_SCHEMA_REL_PATH);
      if (existsSync(editionSchemaPath)) {
        applyFileUpdate(
          path.join(labsRoot, EDITION_SCHEMA_REL_PATH),
          readFileSync(editionSchemaPath, "utf8"),
          checkOnly,
          diffs,
        );
      }
    }

    const labsPrivacyPath = path.join(labsRoot, "PRIVACY.md");
    const labsTelemetryPath = path.join(labsRoot, "TELEMETRY.md");
    const labsDocsPath = path.join(labsRoot, "docs/LABS.md");

    let labsPrivacy = readFileSync(labsPrivacyPath, "utf8");
    labsPrivacy = replaceMarkedSection(
      labsPrivacy,
      "primary-network-egress",
      primaryNetworkTable,
      labsPrivacyPath,
    );
    labsPrivacy = replaceMarkedSection(
      labsPrivacy,
      "labs-e2ee-payloads",
      labsE2eeTable,
      labsPrivacyPath,
    );
    labsPrivacy = replaceMarkedSection(
      labsPrivacy,
      "labs-metered-compute",
      labsMeteredTable,
      labsPrivacyPath,
    );
    applyFileUpdate(labsPrivacyPath, labsPrivacy, checkOnly, diffs);

    applyFileUpdate(
      labsTelemetryPath,
      replaceMarkedSection(
        readFileSync(labsTelemetryPath, "utf8"),
        "labs-opt-in-telemetry",
        labsTelemetryTable,
        labsTelemetryPath,
      ),
      checkOnly,
      diffs,
    );

    applyFileUpdate(
      labsDocsPath,
      replaceMarkedSection(
        readFileSync(labsDocsPath, "utf8"),
        "labs-metered-summary",
        labsMeteredTable,
        labsDocsPath,
      ),
      checkOnly,
      diffs,
    );
    checkedTargets.push("GitPulse-labs");
  }

  // 3. Portfolio-VBCR
  if (existsSync(path.join(portfolioRoot, "src/pages/GitPulse.jsx"))) {
    const portfolioDataPath = path.join(portfolioRoot, PORTFOLIO_DATA_REL_PATH);
    applyFileUpdate(portfolioDataPath, formatPortfolioModule(manifest, digest), checkOnly, diffs);
    checkedTargets.push("Portfolio-VBCR");
  }

  return {
    manifestVersion: manifest.manifest_version,
    digest,
    checkedTargets,
    diffs,
  };
}

function parseCliArgs(argv) {
  const opts = { checkOnly: false };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--check") {
      opts.checkOnly = true;
    } else if (arg === "--primary-root") {
      opts.primaryRoot = argv[++i];
    } else if (arg === "--labs-root") {
      opts.labsRoot = argv[++i];
    } else if (arg === "--portfolio-root") {
      opts.portfolioRoot = argv[++i];
    } else if (arg === "--manifest") {
      opts.manifestPath = argv[++i];
    } else if (arg === "--schema") {
      opts.schemaPath = argv[++i];
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }
  return opts;
}

if (process.argv[1] && path.resolve(process.argv[1]) === __filename) {
  try {
    const opts = parseCliArgs(process.argv.slice(2));
    const result = syncPrivacyManifest(opts);
    if (opts.checkOnly) {
      if (result.diffs.length > 0) {
        console.error("Privacy manifest drift detected in:");
        for (const file of result.diffs) {
          console.error(`  - ${file}`);
        }
        console.error("Run `node scripts/sync-privacy-manifest.mjs` to synchronize.");
        process.exit(1);
      }
      console.log(
        `Privacy manifest OK (${result.manifestVersion}, ${result.digest}) across: ${result.checkedTargets.join(", ")}`,
      );
    } else {
      console.log(
        `Synced privacy manifest (${result.manifestVersion}, ${result.digest}) across: ${result.checkedTargets.join(", ")}`,
      );
    }
  } catch (err) {
    console.error(err instanceof Error ? err.message : String(err));
    process.exit(1);
  }
}
