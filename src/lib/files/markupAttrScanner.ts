export interface ParsedMarkupAttr {
  readonly name: string;
  readonly rawName: string;
  readonly value: string;
  /** Entity-decoded value without whitespace trimming (for XML-strict namespace URI checks). */
  readonly rawValue: string;
  /** Start of attribute name inside the markup string. */
  readonly nameStart: number;
  /** Start of attribute value token (including quotes, if any), or -1 if boolean attr. */
  readonly valueStart: number;
  /** Exclusive end of attribute value token (including closing quote), or name end. */
  readonly valueEnd: number;
}

export function isAsciiSpace(code: number): boolean {
  return code === 0x20 || code === 0x09 || code === 0x0a || code === 0x0d || code === 0x0c;
}

export function isAttrNameStop(code: number): boolean {
  return (
    isAsciiSpace(code) ||
    code === 61 || // =
    code === 62 || // >
    code === 47 || // /
    code === 34 || // "
    code === 39 // '
  );
}

/**
 * Finds the closing `>` of an opening tag starting at `from`, skipping over
 * double- and single-quoted attribute values so `alt="a > b"` never terminates
 * the tag prematurely.
 */
export function findTagEnd(source: string, from: number): number {
  let quote = 0;
  for (let i = from; i < source.length; i++) {
    const code = source.charCodeAt(i);
    if (quote !== 0) {
      if (code === quote) quote = 0;
      continue;
    }
    if (code === 34 || code === 39) {
      quote = code;
    } else if (code === 62) {
      return i;
    }
  }
  return -1;
}

/**
 * Parses attributes between `start` (right after tag name) and `end` (index of `>`).
 * Exact attribute names are extracted from whitespace/separator boundaries so
 * `data-src` is never confused with `src`.
 */
export function parseTagAttributes(
  source: string,
  start: number,
  end: number,
  decodeEntities: (raw: string) => string = (raw) => raw,
): ParsedMarkupAttr[] {
  const attrs: ParsedMarkupAttr[] = [];
  let i = start;
  while (i < end) {
    while (i < end && (isAsciiSpace(source.charCodeAt(i)) || source.charCodeAt(i) === 47)) i++;
    if (i >= end) break;
    const nameStart = i;
    while (i < end && !isAttrNameStop(source.charCodeAt(i))) i++;
    if (i === nameStart) {
      i++;
      continue;
    }
    const rawName = source.slice(nameStart, i);
    const name = rawName.toLowerCase();
    let j = i;
    while (j < end && isAsciiSpace(source.charCodeAt(j))) j++;
    if (j < end && source.charCodeAt(j) === 61) {
      j++;
      while (j < end && isAsciiSpace(source.charCodeAt(j))) j++;
      if (j < end && (source.charCodeAt(j) === 34 || source.charCodeAt(j) === 39)) {
        const quote = source.charCodeAt(j);
        const valueStart = j;
        j++;
        const innerStart = j;
        while (j < end && source.charCodeAt(j) !== quote) j++;
        const innerEnd = j;
        if (j < end && source.charCodeAt(j) === quote) j++;
        const rawValue = decodeEntities(source.slice(innerStart, innerEnd));
        attrs.push({
          name,
          rawName,
          value: rawValue.trim(),
          rawValue,
          nameStart,
          valueStart,
          valueEnd: j,
        });
        i = j;
      } else {
        const valueStart = j;
        while (j < end && !isAsciiSpace(source.charCodeAt(j))) j++;
        // Strip trailing `/` on unquoted self-closing attribute like `<img src=a.png/>`.
        let valueEnd = j;
        if (valueEnd === end && valueEnd > valueStart && source.charCodeAt(valueEnd - 1) === 47) {
          valueEnd -= 1;
        }
        const rawValue = decodeEntities(source.slice(valueStart, valueEnd));
        attrs.push({
          name,
          rawName,
          value: rawValue.trim(),
          rawValue,
          nameStart,
          valueStart,
          valueEnd,
        });
        i = j;
      }
    } else {
      attrs.push({
        name,
        rawName,
        value: "",
        rawValue: "",
        nameStart,
        valueStart: -1,
        valueEnd: i,
      });
      i = j;
    }
  }
  return attrs;
}

export function getAttr(
  attrs: readonly ParsedMarkupAttr[],
  name: string,
): ParsedMarkupAttr | undefined {
  return attrs.find((attr) => attr.name === name);
}
