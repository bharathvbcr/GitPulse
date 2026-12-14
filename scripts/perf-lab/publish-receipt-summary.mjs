#!/usr/bin/env node
/**
 * Formats a verified packaged benchmark receipt JSON into a Markdown summary
 * table for `docs/PERFORMANCE.md`, `docs/WHY_WAYLODE.md`, `README.md`, and
 * `Portfolio-VBCR`.
 *
 * Usage:
 *   node scripts/perf-lab/publish-receipt-summary.mjs --receipt bench-results/receipt.json
 */
import { readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

/**
 * @param {any} receipt
 * @returns {string}
 */
export function formatReceiptMarkdown(receipt) {
  const h = receipt.host ?? {};
  const s = receipt.startup ?? {};
  const hib = receipt.hibernation ?? {};
  const el = receipt.electron_baseline ?? {};
  const rssCi = el.paired_rss_ci95 ?? {};
  const soak = receipt.soak ?? null;

  const lines = [
    `### Verified macOS Runner Receipt (\`${receipt.runner_class ?? "self-hosted-macos-arm64"}\`, \`${receipt.tag ?? receipt.commit ?? "untagged"}\`)`,
    "",
    `- **Host:** ${h.hardware_model ?? "unknown"} · macOS ${h.os_version ?? "unknown"} · ${h.cpu_count ?? "?"} cores · thermal \`${h.thermal_state ?? "unknown"}\` · load1 \`${h.load_avg_1m ?? "?"}\` (\`${h.load_per_core ?? "?"}\`/core)`,
    `- **Workload:** ${receipt.workload?.trusted_repos ?? 10} trusted repositories · ${receipt.workload?.terminal_tabs ?? 4} terminal tabs`,
    `- **Receipt SHA-256:** \`${receipt.integrity?.sha256 ?? "unsigned"}\``,
    "",
    "| Metric | Measured | Threshold | Status |",
    "| --- | --- | --- | --- |",
    `| Warm startup p50 / p95 (n=${s.warm_runs ?? "?"}) | ${s.warm_p50_s} s / ${s.warm_p95_s} s | p50 <= 2.0 s | ${s.warm_p50_s <= 2.0 ? "PASS" : "FAIL"} |`,
    `| Cold startup p50 / p95 (n=${s.cold_runs ?? "?"}) | ${s.cold_p50_s} s / ${s.cold_p95_s} s | p50 <= 4.0 s | ${s.cold_p50_s <= 4.0 ? "PASS" : "FAIL"} |`,
    `| Paired RSS vs ${el.name ?? "Electron"} (${el.version ?? "pinned"}) | ${rssCi.meanWaylode?.toFixed?.(1) ?? "?"} vs ${rssCi.meanElectron?.toFixed?.(1) ?? "?"} MiB (95% CI [${rssCi.ci95Low?.toFixed?.(1) ?? "?"}, ${rssCi.ci95High?.toFixed?.(1) ?? "?"}] MiB) | Waylode < Electron (95% CI) | ${rssCi.waylodeBeatsBeyondCi95 ? "PASS" : "FAIL"} |`,
    `| Hibernation \`phys_footprint\` drop (Balanced vs Off, 10m) | ${hib.phys_footprint_drop_pct}% (${hib.off_phys_footprint_mib} -> ${hib.balanced_phys_footprint_mib} MiB) | >= 30% | ${hib.phys_footprint_drop_pct >= 30 ? "PASS" : "FAIL"} |`,
    `| Dirty \`WebContent + GPU\` | ${hib.dirty_webcontent_plus_gpu_mib} MiB | <= 150 MiB | ${hib.dirty_webcontent_plus_gpu_mib <= 150 ? "PASS" : "FAIL"} |`,
    `| Hidden CPU | ${hib.hidden_cpu_pct}% core | <= 0.5% core | ${hib.hidden_cpu_pct <= 0.5 ? "PASS" : "FAIL"} |`,
    `| Idle wakeups | ${hib.wakeups_per_s} /s | <= 5.0 /s | ${hib.wakeups_per_s <= 5.0 ? "PASS" : "FAIL"} |`,
  ];

  if (soak) {
    lines.push(
      `| 8-hour soak (${soak.hours} h, crashes=${soak.crashes}) | App + WebContent slope: ${soak.appPlusWebContentPhysFootprintSlopeMibPerHour} MiB/h | 0 crashes | ${soak.crashes === 0 ? "PASS" : "FAIL"} |`,
    );
  }

  return `${lines.join("\n")}\n`;
}

/** @param {string[]} argv */
function main(argv) {
  const idx = argv.indexOf("--receipt");
  const file = idx === -1 ? null : argv[idx + 1];
  if (!file) {
    console.error("usage: node scripts/perf-lab/publish-receipt-summary.mjs --receipt <file>");
    return 2;
  }
  const receipt = JSON.parse(readFileSync(file, "utf8"));
  process.stdout.write(formatReceiptMarkdown(receipt));
  return 0;
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  process.exitCode = main(process.argv.slice(2));
}
