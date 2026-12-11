import type { Result as AxeResult } from "axe-core";

export const AXE_LABEL_RULES = ["label", "select-name", "aria-input-field-name"] as const;

export interface AxeLabelSummary {
  ok: boolean;
  violations: Array<{
    id: string;
    help: string;
    nodes: string[];
  }>;
  summary: string;
}

type AxeGlobal = {
  run: (
    context: Document | Element,
    options: { runOnly: { type: "rule"; values: string[] } },
  ) => Promise<{ violations: AxeResult[] }>;
};

async function loadAxe(): Promise<AxeGlobal> {
  const existing = (globalThis as { axe?: AxeGlobal }).axe;
  if (existing && typeof existing.run === "function") return existing;
  const mod = await import("axe-core");
  return (mod.default ?? mod) as unknown as AxeGlobal;
}

/**
 * Runs axe-core's form-control label rules (`label`, `select-name`,
 * `aria-input-field-name`) against the given root (defaults to `document`).
 */
export async function runAxeLabelAudit(root: Document | Element = document): Promise<AxeLabelSummary> {
  const axe = await loadAxe();
  const report = await axe.run(root, {
    runOnly: { type: "rule", values: [...AXE_LABEL_RULES] },
  });
  const violations = report.violations.map((v) => ({
    id: v.id,
    help: v.help,
    nodes: v.nodes.map((n) => `${n.target.join(" ")} (${n.html.slice(0, 120)})`),
  }));
  const summary = violations.length === 0
    ? "0 violations"
    : violations.map((v) => `${v.id}: ${v.nodes.join("; ")}`).join(" | ");
  return { ok: violations.length === 0, violations, summary };
}
