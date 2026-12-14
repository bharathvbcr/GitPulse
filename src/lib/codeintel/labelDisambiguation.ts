/**
 * Leaf seam for `disambiguateSuffixes` from the vendored code-map package.
 *
 * Kept separate from `./codeMap` so startup path utilities (`repos/paths.ts`)
 * do not pull the full code-graph renderer, layout, and globe modules into
 * the initial bundle.
 */
export {
  disambiguateSuffixes,
} from "../../../src-tauri/vendored/devmap-query/assets/code-map/src/labelDisambiguation";
