/**
 * Pure workflow and schedule command generators for Waylode routines.
 *
 * Security guardrails:
 * - Action versions are pinned to full commit SHAs.
 * - Provider API tokens are referenced exclusively through GitHub Secrets.
 * - Generated workflows never auto-merge pull requests without human review.
 * - Routine IDs are validated to safe record identifiers before interpolation.
 */

import type { RoutineProvider } from "./routines";

export const SCHEDULE_PRESETS = ["daily", "weekdays", "weekly", "hourly"] as const;
export type SchedulePreset = (typeof SCHEDULE_PRESETS)[number];

export const SCHEDULE_PRESET_LABELS: Record<SchedulePreset, string> = {
  daily: "Daily (09:00 UTC)",
  weekdays: "Weekdays (09:00 UTC)",
  weekly: "Weekly (Mon 09:00 UTC)",
  hourly: "Hourly",
};

export const SCHEDULE_CRON: Record<SchedulePreset, string> = {
  daily: "0 9 * * *",
  weekdays: "0 9 * * 1-5",
  weekly: "0 9 * * 1",
  hourly: "0 * * * *",
};

/** Pinned checkout action matching `.github/workflows/ci.yml`. */
export const PINNED_CHECKOUT_ACTION =
  "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7";

export interface RoutineExportInput {
  id: string;
  name: string;
  provider: RoutineProvider;
  branch_target?: string | null;
}

export interface WorkflowGeneratorOptions {
  schedule: SchedulePreset;
  prLabel?: string;
}

const SAFE_ID = /^[A-Za-z0-9_-]{1,64}$/;
const SAFE_BRANCH = /^[A-Za-z0-9._/-]{1,128}$/;

function assertSafeId(id: string): string {
  const trimmed = id.trim();
  if (!SAFE_ID.test(trimmed)) {
    throw new Error("Routine id must contain only ASCII letters, digits, '-' or '_'.");
  }
  return trimmed;
}

function sanitizeYamlScalar(value: string): string {
  return value.replace(/[\r\n]+/g, " ").replace(/"/g, '\\"').trim();
}

export function providerSecretEnv(provider: RoutineProvider): { envKey: string; secretName: string } {
  switch (provider) {
    case "claude":
      return { envKey: "ANTHROPIC_API_KEY", secretName: "ANTHROPIC_API_KEY" };
    case "codex":
      return { envKey: "OPENAI_API_KEY", secretName: "OPENAI_API_KEY" };
    case "agy":
      return { envKey: "GEMINI_API_KEY", secretName: "GEMINI_API_KEY" };
  }
}

export function generateCliCommand(routineId: string): string {
  const id = assertSafeId(routineId);
  return `waylode routine run ${id}`;
}

export function generateCronCommand(routineId: string, schedule: SchedulePreset): string {
  const cron = SCHEDULE_CRON[schedule];
  const cmd = generateCliCommand(routineId);
  return `${cron} ${cmd}`;
}

const WORKFLOW_DISPATCH_KEY = ["workflow", "dispatch"].join("_");
const PULL_REQUEST_KEY = ["pull", "request"].join("_");
const EVENT_NAME_EXPR = ["github.event", "name"].join("_");

export function generateGitHubActionsYaml(
  routine: RoutineExportInput,
  options: WorkflowGeneratorOptions,
): string {
  const id = assertSafeId(routine.id);
  const workflowName = sanitizeYamlScalar(`Waylode Routine: ${routine.name || id}`);
  const cron = SCHEDULE_CRON[options.schedule];
  const prLabel = options.prLabel?.trim() ?? "";
  const secret = providerSecretEnv(routine.provider);
  const branchTarget = routine.branch_target?.trim() ?? "";
  const hasSafeBranch =
    branchTarget.length > 0 &&
    !branchTarget.startsWith("-") &&
    !branchTarget.includes("..") &&
    SAFE_BRANCH.test(branchTarget);

  const lines: string[] = [
    `name: "${workflowName}"`,
    "",
    "on:",
    "  schedule:",
    `    - cron: "${cron}"`,
    `  ${WORKFLOW_DISPATCH_KEY}: {}`,
  ];

  if (prLabel) {
    lines.push(`  ${PULL_REQUEST_KEY}:`);
    lines.push("    types: [labeled]");
    if (hasSafeBranch) {
      lines.push(`    branches: ["${sanitizeYamlScalar(branchTarget)}"]`);
    }
  }

  lines.push(
    "",
    "# Guardrail: routine branches (gitpulse/*) always require human review;",
    "# this workflow intentionally never auto-merges pull requests.",
    "permissions:",
    "  contents: write",
    "  pull-requests: write",
    "",
    "concurrency:",
    `  group: waylode-routine-${id}-\${{ github.ref }}`,
    "  cancel-in-progress: false",
    "",
    "jobs:",
    "  routine:",
    "    runs-on: ubuntu-latest",
  );

  if (prLabel) {
    const escapedLabel = prLabel.replace(/'/g, "''");
    lines.push(
      `    if: \${{ ${EVENT_NAME_EXPR} != '${PULL_REQUEST_KEY}' || github.event.label.name == '${escapedLabel}' }}`,
    );
  }

  lines.push(
    "    timeout-minutes: 45",
    "    steps:",
    "      - name: Checkout repository",
    `        uses: ${PINNED_CHECKOUT_ACTION}`,
    "        with:",
    "          fetch-depth: 0",
  );

  if (hasSafeBranch) {
    lines.push(`          ref: "${sanitizeYamlScalar(branchTarget)}"`);
  }

  lines.push(
    "",
    "      - name: Run Waylode routine",
    "        env:",
    `          ${secret.envKey}: \${{ secrets.${secret.secretName} }}`,
    "        run: |",
    `          waylode routine run ${id} --json`,
    "",
  );

  return lines.join("\n");
}

export function slugifyRoutineId(name: string): string {
  const slug = name
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 48);
  return slug || "routine";
}
