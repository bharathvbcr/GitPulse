/**
 * Comment-aware Rust source scanner used by `scripts/crash-windows.ts`.
 *
 * Line comments (including doc comments) to end of line and nested block
 * comments to their close are replaced by a single space with newlines kept.
 * String and char literals are copied through untouched so `//` inside a
 * string is not treated as a comment.
 *
 * @param {string} text
 * @returns {string}
 */
export function withoutComments(text) {
  let out = "";
  let i = 0;
  while (i < text.length) {
    const two = text.slice(i, i + 2);
    if (two === "//") {
      while (i < text.length && text[i] !== "\n") i++;
      out += " ";
    } else if (two === "/*") {
      let depth = 0;
      do {
        const pair = text.slice(i, i + 2);
        if (pair === "/*") { depth++; i += 2; }
        else if (pair === "*/") { depth--; i += 2; }
        else { if (text[i] === "\n") out += "\n"; i++; }
      } while (depth > 0 && i < text.length);
      out += " ";
    } else if (text[i] === "r" && /^r(#*)"/.test(text.slice(i, i + 40)) && !/[A-Za-z0-9_]/.test(text[i - 1] ?? "")) {
      const hashes = /^r(#*)"/.exec(text.slice(i, i + 40))?.[1] ?? "";
      const close = text.indexOf(`"${hashes}`, i + 2 + hashes.length);
      const end = close === -1 ? text.length : close + 1 + hashes.length;
      out += text.slice(i, end);
      i = end;
    } else if (text[i] === '"') {
      let end = i + 1;
      while (end < text.length && text[end] !== '"') end += text[end] === "\\" ? 2 : 1;
      out += text.slice(i, end + 1);
      i = end + 1;
    } else if (text[i] === "'" && /^'(?:\\.[^']*|[^\\'])'/.test(text.slice(i, i + 12))) {
      const literal = /^'(?:\\.[^']*|[^\\'])'/.exec(text.slice(i, i + 12))?.[0] ?? "'";
      out += literal;
      i += literal.length;
    } else {
      out += text[i++];
    }
  }
  return out;
}
