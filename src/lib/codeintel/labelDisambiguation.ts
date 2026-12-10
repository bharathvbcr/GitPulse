/**
 * Pure leaf seam for shortest-unique-path-suffix disambiguation from the
 * vendored code-map package.
 *
 * Startup path utilities (`src/lib/repos/paths.ts`) import from here instead
 * of the `codeMap.ts` barrel so Rollup keeps graph layout, language tables,
 * and canvas renderer modules out of startup-preloaded chunks.
 */
export {
  disambiguateSuffixes,
  splitSegments,
} from "../../../src-tauri/vendored/devmap-query/assets/code-map/src/labelDisambiguation";
