/**
 * Thin seam for `disambiguateSuffixes` from DevCouncil's vendored code-map
 * package. Kept separate from `codeMap.ts` so startup callers like
 * `repos/paths.ts` do not pull the canvas renderer and graph layout into the
 * initial bundle.
 */
export { disambiguateSuffixes } from "../../../src-tauri/vendored/devmap-query/assets/code-map/src/labelDisambiguation";
