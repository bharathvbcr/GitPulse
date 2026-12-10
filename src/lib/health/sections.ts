/**
 * The Health view's section catalog.
 *
 * Two things used to be decided independently and could disagree: the order
 * the panel rendered its sections in, and (once there was a jump nav) the
 * order the nav listed them in. They are one decision, so they are one list.
 *
 * The order here is the fix for the panel's information architecture. It
 * previously ran cap-notice → Issues → Packages → Vulnerabilities → …, which
 * put an inventory of package manifests above the findings and pushed the one
 * high-severity vulnerability off the first screen. Findings come first now
 * and inventory last.
 *
 * The panel does not iterate this list — each section's content is different
 * enough that driving it from a table would cost more indirection than it
 * saves. It declares the order, and two guards enforce that the markup agrees:
 * `HealthPanel.test.ts` checks the source's section order against this list,
 * and the browser harness checks the rendered `top` coordinates. A divergence
 * fails both, so the declared order cannot quietly stop being the real one.
 */

import type { HealthTone } from "./summary";

export type HealthDomainId = "security" | "dependencies" | "code-map" | "agent-host";

export interface HealthDomainSpec {
  id: HealthDomainId;
  label: string;
}

/**
 * Domain groups for the Health navigation rail, in display order.
 *
 * `summary` (the top verdict banner) and `plan` (the conditional remediation
 * plan banner) sit outside the four navigable domains.
 */
export const HEALTH_DOMAINS: readonly HealthDomainSpec[] = Object.freeze([
  { id: "security", label: "Security" },
  { id: "dependencies", label: "Dependencies" },
  { id: "code-map", label: "Code map" },
  { id: "agent-host", label: "Agent & host" },
]);

export interface HealthSectionSpec {
  /** DOM id of the section, and the target of its rail item. */
  id: string;
  /** Short form, for the rail item where horizontal room is scarce. */
  label: string;
  /**
   * Full form, for the section's own `<h3>`. Separate from `label` because
   * "Outdated" is the right rail label and "Outdated npm packages" is the right
   * heading — the scope qualifier matters once you are reading the table, and
   * costs a line wrap in a narrow rail.
   */
  heading: string;
  /**
   * What this section answers, for the section's accessible description.
   * Short: it is read out before the section's contents.
   */
  summary: string;
  /**
   * Domain group in the Health navigation rail. Absent on top-level banners
   * (`summary` and `plan`) that sit outside the rail.
   */
  domain?: HealthDomainId;
}

// Width: the panel has no content measure of its own. It sits in `PageBody`
// (`gp-page`), so every section and notice fills the pane and the right edge is
// the pane's, at every width (DESIGN_LANGUAGE section 7a). It used to export two
// `max-w-*` constants; they are retired, and healthComponents.test.ts pins that.

// Rows a list shows before "Show all" is `LIST_PREVIEW_ROWS` in
// `ui/previewList.ts`: one number for the whole app, not one per page.

/**
 * Rendered order, findings first.
 *
 * `plan` is the MANVI remediation plan. It sits above the findings because it
 * only exists after the reader asked for it, and it is what they are waiting
 * on when it does.
 */
export const HEALTH_SECTIONS: readonly HealthSectionSpec[] = Object.freeze([
  {
    id: "summary",
    label: "Summary",
    heading: "Summary",
    summary: "The verdict for this scan, and what it couldn't establish.",
  },
  {
    id: "plan",
    label: "Plan",
    heading: "Manvi remediation plan",
    summary: "The remediation plan generated for this report, and its steps.",
  },
  {
    id: "vulnerabilities",
    label: "Vulnerabilities",
    heading: "Vulnerabilities",
    summary: "Known advisories against this repository's dependencies.",
    domain: "security",
  },
  {
    id: "dependabot",
    label: "Dependabot",
    heading: "GitHub Dependabot",
    summary: "Open Dependabot alerts fetched from GitHub.",
    domain: "security",
  },
  {
    id: "code-scanning",
    label: "Code scanning",
    heading: "GitHub Code Scanning",
    summary: "Open GitHub code scanning alerts.",
    domain: "security",
  },
  {
    // Secrets had a page of its own under Insights. It is a finding about
    // this repository like the advisories around it, and as a page it had no
    // way to hand its findings to a coding agent; here it shares Health's.
    id: "secrets",
    label: "Secrets",
    heading: "Working-tree secrets",
    summary:
      "Secrets matched in the working tree, located against Git. No secret values are shown.",
    domain: "security",
  },
  {
    id: "issues",
    label: "Issues",
    heading: "Issues",
    summary: "Repository configuration findings from the local scan.",
    domain: "dependencies",
  },
  {
    id: "outdated",
    label: "Outdated",
    heading: "Outdated npm packages",
    summary: "npm packages behind their latest published release.",
    domain: "dependencies",
  },
  {
    id: "packages",
    label: "Packages",
    heading: "Packages",
    summary: "Package manifests and the other ecosystems detected here.",
    domain: "dependencies",
  },
  {
    id: "code-graph",
    label: "Code map",
    heading: "Code map",
    summary: "Whether this repository has an indexed code map, and its size.",
    domain: "code-map",
  },
  {
    id: "dead-code",
    label: "Dead code",
    heading: "Dead-code candidates",
    summary: "Symbols the code map found no reference to.",
    domain: "code-map",
  },
  {
    id: "terminal-incidents",
    label: "Terminal incidents",
    heading: "Terminal incidents",
    summary: "Terminal sessions that were killed together from outside Waylode, and who sent the signal.",
    domain: "agent-host",
  },
  {
    id: "host-load",
    label: "Host load",
    heading: "Host load",
    summary:
      "This machine's memory pressure, the agent sessions running on it, and what is using memory — for every repository, not just this one.",
    domain: "agent-host",
  },
]);

/** Section ids in rendered order. */
export const HEALTH_SECTION_IDS: readonly string[] = Object.freeze(
  HEALTH_SECTIONS.map((section) => section.id),
);

/** Navigable sections shown in the domain rail, in catalog order. */
export const HEALTH_NAV_SECTIONS: readonly HealthSectionSpec[] = Object.freeze(
  HEALTH_SECTIONS.filter((section) => section.domain !== undefined),
);

export interface HealthDomainGroup {
  domain: HealthDomainSpec;
  sections: readonly HealthSectionSpec[];
}

/** Sections grouped by domain in catalog order, for the navigation rail and narrow selector. */
export function healthSectionsByDomain(): readonly HealthDomainGroup[] {
  return HEALTH_DOMAINS.map((domain) => ({
    domain,
    sections: HEALTH_NAV_SECTIONS.filter((section) => section.domain === domain.id),
  }));
}

/**
 * Default active section: the first navigable section with `critical` or `warn`
 * tone, falling back to `vulnerabilities` when the repository is clear.
 */
export function defaultHealthSection(
  tones: ReadonlyMap<string, HealthTone | null | undefined>,
): string {
  for (const section of HEALTH_NAV_SECTIONS) {
    const tone = tones.get(section.id);
    if (tone === "critical" || tone === "warn") {
      return section.id;
    }
  }
  return "vulnerabilities";
}

/** DOM id of a section's region, used by both the section and its jump chip. */
export function healthSectionDomId(id: string): string {
  return `health-section-${id}`;
}

/** DOM id of a section's heading, for `aria-labelledby`. */
export function healthSectionHeadingId(id: string): string {
  return `health-heading-${id}`;
}

/** Catalog lookup. Returns null for an id the catalog does not carry. */
export function healthSection(id: string): HealthSectionSpec | null {
  return HEALTH_SECTIONS.find((section) => section.id === id) ?? null;
}
