/**
 * Canonical product and surface tokens for Waylode.
 *
 * Every user-facing string that names the app, its conversational agent view,
 * or its policy / system-steward layer reads from this module so product names
 * cannot drift across features.
 */

export const BRAND = {
  /** The desktop Git client and workspace. */
  app: "Waylode",
  /** Conversational agent threads view. */
  maviChat: "Mavi Chat",
  /** Local commit gates and system steward. */
  manviPolicy: "Manvi Policy",
  /** Companion code-intelligence suite. */
  devCouncil: "DevCouncil",
  /** Code-map CLI. */
  devMap: "DevMap",
} as const;

export type BrandTokenKey = keyof typeof BRAND;

export const CATALOG_LOCALE = {
  code: "en",
  label: "English (US)",
} as const;
