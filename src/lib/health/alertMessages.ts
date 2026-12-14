/**
 * Pure message classifier for GitHub security-product-disabled errors.
 *
 * Extracted from `githubAlerts.ts` so `diagnostics.ts` can classify startup
 * log entries without pulling the GitHub alerts loader and formatters into
 * the initial bundle.
 */
export function isProductDisabledMessage(message: string): boolean {
  const text = message.trim().toLowerCase();
  if (!text) {
    return false;
  }
  return (
    text.includes("code scanning is not enabled") ||
    text.includes("code scanning is disabled") ||
    text.includes("advanced security must be enabled") ||
    text.includes("dependabot alerts are disabled") ||
    text.includes("dependabot alerts are not enabled") ||
    text.includes("dependabot is not enabled") ||
    text.includes("dependabot is not currently enabled") ||
    text.includes("no analysis found")
  );
}
