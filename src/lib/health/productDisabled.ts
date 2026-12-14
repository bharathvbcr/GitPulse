/**
 * True when GitHub's own message says the security product is off or has
 * never produced a result — not a missing scope, not a transport failure.
 * Mirrors Rust `is_product_disabled_message` in `src-tauri/src/github/mod.rs`.
 * Empty or whitespace is false.
 *
 * Kept in its own pure module so `diagnostics.ts` can filter historical
 * product-disabled warnings without pulling the full GitHub alerts fetcher
 * and cache (`githubAlerts.ts`) into the startup bundle.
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
