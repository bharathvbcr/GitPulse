/**
 * Test-only helpers for reading markup that Svelte's server renderer, or a
 * component's own source, produces. The unit tests run in a `node`
 * environment without a DOM, so these read the string directly.
 *
 * They are not sanitizers and must never be used on untrusted input that is
 * later rendered: they only make an assertion about our own output easier to
 * state.
 */

/**
 * Remove every `<!-- ... -->` comment, left to right, each ending at the
 * first `-->` after its opening `<!--` (so `<!-->` does not close itself).
 * An opening `<!--` with no closing `-->` after it is kept, with the rest of
 * the string.
 */
export function withoutHtmlComments(markup: string): string {
  let out = "";
  let from = 0;
  for (;;) {
    const open = markup.indexOf("<!--", from);
    if (open === -1) break;
    const close = markup.indexOf("-->", open + 4);
    if (close === -1) break;
    out += markup.slice(from, open);
    from = close + 3;
  }
  return out + markup.slice(from);
}

/**
 * The text a reader sees in rendered markup: comments removed, then every
 * tag (a `<`, at least one character, and the next `>`) removed. Entities are
 * left as written.
 */
export function renderedText(markup: string): string {
  const source = withoutHtmlComments(markup);
  let out = "";
  let from = 0;
  let search = 0;
  for (;;) {
    const open = source.indexOf("<", search);
    if (open === -1) break;
    const close = source.indexOf(">", open + 1);
    if (close === -1) break;
    if (close === open + 1) {
      // `<>` is not a tag: keep it and look for the next `<`.
      search = open + 1;
      continue;
    }
    out += source.slice(from, open);
    from = close + 1;
    search = from;
  }
  return out + source.slice(from);
}
