#!/usr/bin/env node
/**
 * Staged secret scanner for the Lefthook `pre-commit` hook.
 *
 * Uses `gitleaks protect --staged --no-banner` when `gitleaks` is installed on
 * PATH. Otherwise falls back to a fast built-in staged-diff scanner so every
 * contributor environment has secret-leak protection out of the box.
 *
 * Lines containing `gitleaks:allow` are intentionally skipped to match
 * gitleaks' inline suppression convention.
 */
import { spawnSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";

/**
 * High-confidence secret patterns checked by the fallback scanner.
 * Each rule matches concrete token formats rather than generic entropy so
 * false positives stay near zero on ordinary code and tests.
 *
 * @type {readonly { id: string; description: string; pattern: RegExp }[]}
 */
export const SECRET_RULES = [
  {
    id: "private-key",
    description: "Private key header",
    pattern: /-----BEGIN (?:RSA |EC |DSA |OPENSSH |PGP |ENCRYPTED )?PRIVATE KEY-----/,
  },
  {
    id: "aws-access-key-id",
    description: "AWS access key ID",
    pattern: /\b(?:AKIA|ASIA)[0-9A-Z]{16}\b/,
  },
  {
    id: "github-token",
    description: "GitHub personal access or OAuth token",
    pattern: /\bgh[pousr]_[A-Za-z0-9_]{36,}\b/,
  },
  {
    id: "github-fine-grained-pat",
    description: "GitHub fine-grained personal access token",
    pattern: /\bgithub_pat_[A-Za-z0-9_]{22,}\b/,
  },
  {
    id: "slack-token",
    description: "Slack API token",
    pattern: /\bxox[baprs]-[0-9A-Za-z-]{10,}\b/,
  },
  {
    id: "stripe-live-key",
    description: "Stripe live secret key",
    pattern: /\bsk_live_[0-9A-Za-z]{24,}\b/,
  },
  {
    id: "anthropic-api-key",
    description: "Anthropic API key",
    pattern: /\bsk-ant-[A-Za-z0-9_-]{20,}\b/,
  },
  {
    id: "google-api-key",
    description: "Google API key",
    pattern: /\bAIza[0-9A-Za-z_-]{35}\b/,
  },
  {
    id: "npm-access-token",
    description: "npm access token",
    pattern: /\bnpm_[0-9A-Za-z]{36}\b/,
  },
];

/**
 * Scans unified diff text (`git diff --cached -U0 --no-color`) for added lines
 * matching `SECRET_RULES`.
 *
 * @param {string} diffText
 * @returns {{ file: string; line: number; rule: string; description: string }[]}
 */
export function scanUnifiedDiff(diffText) {
  /** @type {{ file: string; line: number; rule: string; description: string }[]} */
  const findings = [];
  let currentFile = "";
  let currentLine = 0;

  for (const rawLine of diffText.split(/\r?\n/)) {
    if (rawLine.startsWith("+++ b/")) {
      currentFile = rawLine.slice("+++ b/".length);
      continue;
    }
    if (rawLine.startsWith("+++ /dev/null")) {
      currentFile = "";
      continue;
    }
    if (rawLine.startsWith("@@ ")) {
      const match = /\+(\d+)(?:,\d+)?\s+@@/.exec(rawLine);
      currentLine = match ? Number.parseInt(match[1], 10) : 0;
      continue;
    }
    if (!currentFile) continue;

    if (rawLine.startsWith("+") && !rawLine.startsWith("+++")) {
      const content = rawLine.slice(1);
      if (!content.includes("gitleaks:allow")) {
        for (const rule of SECRET_RULES) {
          if (rule.pattern.test(content)) {
            findings.push({
              file: currentFile,
              line: currentLine,
              rule: rule.id,
              description: rule.description,
            });
          }
        }
      }
      currentLine += 1;
    }
  }

  return findings;
}

/**
 * Returns true if `gitleaks` is installed and executable on PATH.
 *
 * @param {NodeJS.ProcessEnv} [env]
 * @returns {boolean}
 */
export function hasGitleaks(env = process.env) {
  const probe = spawnSync("gitleaks", ["version"], {
    env,
    stdio: "ignore",
  });
  return !probe.error && probe.status === 0;
}

/**
 * Runs the staged secret scan in `cwd`.
 *
 * @param {{ cwd?: string; env?: NodeJS.ProcessEnv; skipGitleaks?: boolean }} [options]
 * @returns {number}
 */
export function runStagedSecretScan(options = {}) {
  const cwd = options.cwd ?? process.cwd();
  const env = options.env ?? process.env;
  const skipGitleaks = options.skipGitleaks ?? false;

  if (!skipGitleaks && hasGitleaks(env)) {
    const result = spawnSync("gitleaks", ["protect", "--staged", "--no-banner"], {
      cwd,
      env,
      stdio: "inherit",
    });
    if (result.error) {
      console.error(`secrets: failed to execute gitleaks: ${result.error.message}`);
      return 1;
    }
    return result.status ?? 1;
  }

  const diff = spawnSync("git", ["diff", "--cached", "-U0", "--no-color", "--diff-filter=ACMR"], {
    cwd,
    env,
    encoding: "utf8",
    maxBuffer: 32 * 1024 * 1024,
  });
  if (diff.error || diff.status !== 0) {
    console.error(`secrets: failed to read staged diff: ${diff.stderr || diff.error?.message}`);
    return 1;
  }

  const findings = scanUnifiedDiff(diff.stdout);
  if (findings.length === 0) {
    return 0;
  }

  console.error(`secrets: found ${findings.length} potential secret(s) in staged changes:`);
  for (const finding of findings) {
    console.error(`  ${finding.file}:${finding.line} [${finding.rule}] ${finding.description}`);
  }
  console.error("Remove the secret before committing, or annotate an intentional test fixture line with `gitleaks:allow`.");
  return 1;
}

const isDirectExecution =
  process.argv[1] !== undefined && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);

if (isDirectExecution) {
  process.exit(runStagedSecretScan());
}
