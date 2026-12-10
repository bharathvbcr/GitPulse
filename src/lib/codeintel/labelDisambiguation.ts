/**
 * Leaf seam for the vendored label-disambiguation algorithm.
 *
 * Kept separate from `codeMap.ts` so startup callers (`repos/paths.ts`) do not
 * pull the full code-map barrel (`codeGraphRenderer`, `graphPayload`, etc.)
 * into the initial bundle.
 */
export {
  disambiguateSuffixes,
  splitSegments,
} from "../../../src-tauri/vendored/devmap-query/assets/code-map/src/labelDisambiguation";
