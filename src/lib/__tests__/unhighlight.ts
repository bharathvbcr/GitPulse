// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { withoutComments } from "./markupText";

/**
 * Rendered markup with the syntax colouring taken out, so a test can look for
 * a line of code as it reads rather than as the spans it was drawn in.
 */
export function unhighlight(html: string): string {
  return withoutComments(html).replace(/<span class="text-(?:syntax-|faint italic)[^"]*">([^<]*)<\/span>/g, "$1");
}
