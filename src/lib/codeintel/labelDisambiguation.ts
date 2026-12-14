/**
 * Standalone seam for DevCouncil's pure `labelDisambiguation` helper
 * (`src-tauri/vendored/devmap-query/assets/code-map/src/labelDisambiguation`).
 *
 * Kept separate from `codeMap.ts` so startup modules such as `repos/paths.ts`
 * can disambiguate repository labels without pulling the code-map renderer,
 * layout engine, and globe projection into the initial bundle.
 */
export {
  disambiguateSuffixes,
  splitSegments,
} from "../../../src-tauri/vendored/devmap-query/assets/code-map/src/labelDisambiguation";
