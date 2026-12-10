/**
 * Lightweight leaf seam for DevCouncil's path-label disambiguation helper.
 *
 * Kept outside `codeMap.ts` so eager startup code (`repos/paths.ts`) can use
 * `disambiguateSuffixes` without pulling the DevMap canvas renderer, globe
 * projection, and area-tree modules into the startup bundle.
 */
export * from "../../../src-tauri/vendored/devmap-query/assets/code-map/src/labelDisambiguation";
