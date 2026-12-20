// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * One spelling for every workbench error code, whichever spelling the
 * producer used.
 *
 * Manvi's Go-owned `manvi serve` work.* and assist.* ops are moving their
 * store refusals from dc-store's lowercase codes (`busy`, `not_found`, ...)
 * to the uppercase serve constants (`E_BUSY`, `E_NOT_FOUND`, ...): Manvi's
 * `canonicalWorkbenchError` in `manvi/serve/workbench.go` (Manvi PR #479).
 * Waylode's own host (`src-tauri/src/workbench.rs`) answers with the
 * lowercase codes, and a Manvi refusal reaches the webview verbatim through
 * `worker_error`'s `Refused` arm, so for as long as both Manvi builds are in
 * the field both spellings arrive at the same call sites.
 *
 * Every `WorkbenchError` passes its code through `canonicalWorkbenchCode`
 * when it is built, so a call site compares against one spelling (the
 * lowercase one Waylode's host also uses) and never ORs the two. A code that
 * is not in the table, including `E_INTERNAL` and Waylode's own
 * `protocol_error` / `transport_error`, is kept exactly as it came.
 */

/** Manvi's uppercase serve code, by the lowercase code Waylode branches on. */
export const SERVE_ERROR_CODE_RENAMES: ReadonlyArray<readonly [legacy: string, serve: string]> = [
  ["invalid_input", "E_BAD_REQUEST"],
  ["busy", "E_BUSY"],
  ["closed", "E_CLOSED"],
  ["not_found", "E_NOT_FOUND"],
  ["request_conflict", "E_REQUEST_CONFLICT"],
  ["revision_conflict", "E_REVISION_CONFLICT"],
  ["unavailable", "E_UNAVAILABLE"],
  ["unreadable_remainder", "E_UNREADABLE_REMAINDER"],
  ["budget_exceeded", "E_BUDGET_EXCEEDED"],
  ["budget_refused", "E_BUDGET_REFUSED"],
  ["store_error", "E_STORE_ERROR"],
];

const LEGACY_BY_SERVE: ReadonlyMap<string, string> = new Map(
  SERVE_ERROR_CODE_RENAMES.map(([legacy, serve]) => [serve, legacy]),
);

/** The spelling Waylode branches on: a renamed serve code becomes its lowercase original; any other code is returned unchanged. */
export function canonicalWorkbenchCode(code: string): string {
  return LEGACY_BY_SERVE.get(code) ?? code;
}
