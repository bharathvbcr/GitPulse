/**
 * Minimal zero-dependency QR Code encoder (ISO/IEC 18004, Byte mode, ECC Level L,
 * Versions 1–15 — up to 520 UTF-8 bytes) returning an SVG path data string.
 *
 * Used to render `PairingQrPayload` JSON locally without third-party dependencies
 * or sending pairing tokens to any external service.
 */

interface VersionSpec {
  version: number;
  totalCodewords: number;
  ecPerBlock: number;
  blocks: readonly [count: number, dataCodewords: number][];
  alignment: readonly number[];
}

// ISO/IEC 18004 Table 9 (ECC Level L) for Versions 1..15.
const VERSION_SPECS: readonly VersionSpec[] = [
  { version: 1, totalCodewords: 26, ecPerBlock: 7, blocks: [[1, 19]], alignment: [] },
  { version: 2, totalCodewords: 44, ecPerBlock: 10, blocks: [[1, 34]], alignment: [6, 18] },
  { version: 3, totalCodewords: 70, ecPerBlock: 15, blocks: [[1, 55]], alignment: [6, 22] },
  { version: 4, totalCodewords: 100, ecPerBlock: 20, blocks: [[1, 80]], alignment: [6, 26] },
  { version: 5, totalCodewords: 134, ecPerBlock: 26, blocks: [[1, 108]], alignment: [6, 30] },
  { version: 6, totalCodewords: 172, ecPerBlock: 18, blocks: [[2, 68]], alignment: [6, 34] },
  { version: 7, totalCodewords: 196, ecPerBlock: 20, blocks: [[2, 78]], alignment: [6, 22, 38] },
  { version: 8, totalCodewords: 242, ecPerBlock: 24, blocks: [[2, 97]], alignment: [6, 24, 42] },
  { version: 9, totalCodewords: 292, ecPerBlock: 30, blocks: [[2, 116]], alignment: [6, 26, 46] },
  { version: 10, totalCodewords: 346, ecPerBlock: 18, blocks: [[2, 68], [2, 69]], alignment: [6, 28, 50] },
  { version: 11, totalCodewords: 404, ecPerBlock: 20, blocks: [[4, 81]], alignment: [6, 30, 54] },
  { version: 12, totalCodewords: 466, ecPerBlock: 24, blocks: [[2, 92], [2, 93]], alignment: [6, 32, 58] },
  { version: 13, totalCodewords: 532, ecPerBlock: 26, blocks: [[4, 107]], alignment: [6, 34, 62] },
  { version: 14, totalCodewords: 581, ecPerBlock: 30, blocks: [[3, 115], [1, 116]], alignment: [6, 26, 46, 66] },
  { version: 15, totalCodewords: 655, ecPerBlock: 22, blocks: [[5, 87], [1, 88]], alignment: [6, 26, 48, 70] },
];

const GF_EXP = new Uint8Array(512);
const GF_LOG = new Uint8Array(256);
(() => {
  let x = 1;
  for (let i = 0; i < 255; i++) {
    GF_EXP[i] = x;
    GF_LOG[x] = i;
    x <<= 1;
    if (x & 0x100) x ^= 0x11d;
  }
  for (let i = 255; i < 512; i++) {
    GF_EXP[i] = GF_EXP[i - 255];
  }
})();

function gfMul(a: number, b: number): number {
  if (a === 0 || b === 0) return 0;
  return GF_EXP[GF_LOG[a] + GF_LOG[b]];
}

function rsGeneratorPoly(degree: number): Uint8Array {
  let poly = new Uint8Array([1]);
  for (let i = 0; i < degree; i++) {
    const next = new Uint8Array(poly.length + 1);
    const factor = GF_EXP[i];
    for (let j = 0; j < poly.length; j++) {
      next[j] ^= poly[j];
      next[j + 1] ^= gfMul(poly[j], factor);
    }
    poly = next;
  }
  return poly;
}

function rsComputeEc(data: Uint8Array, ecCount: number): Uint8Array {
  const gen = rsGeneratorPoly(ecCount);
  const rem = new Uint8Array(ecCount);
  for (let i = 0; i < data.length; i++) {
    const factor = data[i] ^ rem[0];
    rem.copyWithin(0, 1);
    rem[ecCount - 1] = 0;
    if (factor !== 0) {
      for (let j = 0; j < ecCount; j++) {
        rem[j] ^= gfMul(gen[j + 1], factor);
      }
    }
  }
  return rem;
}

function selectSpec(byteLen: number): VersionSpec {
  for (const spec of VERSION_SPECS) {
    const dataCap = spec.blocks.reduce((sum, [c, d]) => sum + c * d, 0);
    const countBits = spec.version <= 9 ? 8 : 16;
    const totalBits = 4 + countBits + byteLen * 8;
    if (Math.ceil(totalBits / 8) <= dataCap) {
      return spec;
    }
  }
  throw new Error(`QR payload too large (${byteLen} bytes > 520 bytes max)`);
}

function encodeDataCodewords(bytes: Uint8Array, spec: VersionSpec): Uint8Array {
  const dataCap = spec.blocks.reduce((sum, [c, d]) => sum + c * d, 0);
  const bits: number[] = [];
  const pushBits = (val: number, len: number) => {
    for (let i = len - 1; i >= 0; i--) bits.push((val >>> i) & 1);
  };
  // Byte mode indicator = 0100
  pushBits(0b0100, 4);
  pushBits(bytes.length, spec.version <= 9 ? 8 : 16);
  for (const b of bytes) pushBits(b, 8);
  // Terminator up to 4 zero bits
  const capBits = dataCap * 8;
  const term = Math.min(4, capBits - bits.length);
  for (let i = 0; i < term; i++) bits.push(0);
  while (bits.length % 8 !== 0) bits.push(0);

  const out = new Uint8Array(dataCap);
  let idx = 0;
  for (let i = 0; i < bits.length; i += 8) {
    let byte = 0;
    for (let b = 0; b < 8; b++) byte = (byte << 1) | bits[i + b];
    out[idx++] = byte;
  }
  const pads = [0xec, 0x11];
  let padIdx = 0;
  while (idx < dataCap) {
    out[idx++] = pads[padIdx++ & 1];
  }
  return out;
}

function interleaveBlocks(data: Uint8Array, spec: VersionSpec): Uint8Array {
  const dataBlocks: Uint8Array[] = [];
  const ecBlocks: Uint8Array[] = [];
  let offset = 0;
  for (const [count, dc] of spec.blocks) {
    for (let i = 0; i < count; i++) {
      const slice = data.subarray(offset, offset + dc);
      dataBlocks.push(slice);
      ecBlocks.push(rsComputeEc(slice, spec.ecPerBlock));
      offset += dc;
    }
  }
  const out: number[] = [];
  const maxDataLen = Math.max(...dataBlocks.map((b) => b.length));
  for (let i = 0; i < maxDataLen; i++) {
    for (const blk of dataBlocks) {
      if (i < blk.length) out.push(blk[i]);
    }
  }
  for (let i = 0; i < spec.ecPerBlock; i++) {
    for (const blk of ecBlocks) {
      out.push(blk[i]);
    }
  }
  return new Uint8Array(out);
}

function formatBits(mask: number): number {
  // ECC Level L = 01
  const data = (0b01 << 3) | mask;
  let rem = data << 10;
  for (let i = 14; i >= 10; i--) {
    if ((rem >>> i) & 1) rem ^= 0x537 << (i - 10);
  }
  return ((data << 10) | rem) ^ 0x5412;
}

function versionBits(version: number): number {
  let rem = version << 12;
  for (let i = 17; i >= 12; i--) {
    if ((rem >>> i) & 1) rem ^= 0x1f25 << (i - 12);
  }
  return (version << 12) | rem;
}

export interface QrMatrix {
  readonly size: number;
  readonly modules: Uint8Array;
  readonly svgPath: string;
}

export function encodeQrMatrix(text: string): QrMatrix {
  const bytes = new TextEncoder().encode(text);
  const spec = selectSpec(bytes.length);
  const codewords = interleaveBlocks(encodeDataCodewords(bytes, spec), spec);
  const size = spec.version * 4 + 17;

  // 0 = unset, 1 = light (function), 2 = dark (function)
  const reserved = new Uint8Array(size * size);
  const modules = new Uint8Array(size * size);

  const setFn = (r: number, c: number, dark: boolean) => {
    if (r < 0 || c < 0 || r >= size || c >= size) return;
    reserved[r * size + c] = 1;
    modules[r * size + c] = dark ? 1 : 0;
  };

  // Finder patterns + separators
  const drawFinder = (r0: number, c0: number) => {
    for (let dr = -1; dr <= 7; dr++) {
      for (let dc = -1; dc <= 7; dc++) {
        const r = r0 + dr;
        const c = c0 + dc;
        if (r < 0 || c < 0 || r >= size || c >= size) continue;
        const inOuter = dr >= 0 && dr <= 6 && dc >= 0 && dc <= 6;
        const dark =
          inOuter &&
          (dr === 0 ||
            dr === 6 ||
            dc === 0 ||
            dc === 6 ||
            (dr >= 2 && dr <= 4 && dc >= 2 && dc <= 4));
        setFn(r, c, dark);
      }
    }
  };
  drawFinder(0, 0);
  drawFinder(0, size - 7);
  drawFinder(size - 7, 0);

  // Timing patterns
  for (let i = 8; i < size - 8; i++) {
    setFn(6, i, i % 2 === 0);
    setFn(i, 6, i % 2 === 0);
  }

  // Alignment patterns
  const centers = spec.alignment;
  for (let i = 0; i < centers.length; i++) {
    for (let j = 0; j < centers.length; j++) {
      const cr = centers[i];
      const cc = centers[j];
      if (
        (i === 0 && j === 0) ||
        (i === 0 && j === centers.length - 1) ||
        (i === centers.length - 1 && j === 0)
      ) {
        continue;
      }
      for (let dr = -2; dr <= 2; dr++) {
        for (let dc = -2; dc <= 2; dc++) {
          const dist = Math.max(Math.abs(dr), Math.abs(dc));
          setFn(cr + dr, cc + dc, dist === 0 || dist === 2);
        }
      }
    }
  }

  // Dark module
  setFn(4 * spec.version + 9, 8, true);

  // Reserve format info areas
  for (let i = 0; i <= 8; i++) {
    if (i !== 6) {
      reserved[8 * size + i] = 1;
      reserved[i * size + 8] = 1;
    }
  }
  for (let i = 0; i < 8; i++) {
    reserved[8 * size + (size - 1 - i)] = 1;
  }
  for (let i = 0; i < 7; i++) {
    reserved[(size - 1 - i) * size + 8] = 1;
  }

  // Version info for Version >= 7
  if (spec.version >= 7) {
    const vbits = versionBits(spec.version);
    for (let i = 0; i < 18; i++) {
      const dark = ((vbits >>> i) & 1) === 1;
      const a = Math.floor(i / 3);
      const b = size - 11 + (i % 3);
      setFn(a, b, dark);
      setFn(b, a, dark);
    }
  }

  // Place data bits (mask 0: (r + c) % 2 === 0)
  const mask = 0;
  let bitIdx = 0;
  const totalBits = codewords.length * 8;
  let upward = true;
  for (let right = size - 1; right >= 1; right -= 2) {
    if (right === 6) right = 5;
    for (let step = 0; step < size; step++) {
      const r = upward ? size - 1 - step : step;
      for (let dx = 0; dx < 2; dx++) {
        const c = right - dx;
        if (reserved[r * size + c]) continue;
        let bit = 0;
        if (bitIdx < totalBits) {
          bit = (codewords[bitIdx >>> 3] >>> (7 - (bitIdx & 7))) & 1;
          bitIdx++;
        }
        const invert = (r + c) % 2 === 0 ? 1 : 0;
        modules[r * size + c] = bit ^ invert;
      }
    }
    upward = !upward;
  }

  // Write format info for mask 0
  const fmt = formatBits(mask);
  for (let i = 0; i <= 5; i++) {
    const dark = ((fmt >>> i) & 1) === 1;
    modules[8 * size + i] = dark ? 1 : 0;
  }
  modules[8 * size + 7] = ((fmt >>> 6) & 1) ? 1 : 0;
  modules[8 * size + 8] = ((fmt >>> 7) & 1) ? 1 : 0;
  modules[7 * size + 8] = ((fmt >>> 8) & 1) ? 1 : 0;
  for (let i = 9; i < 15; i++) {
    modules[(14 - i) * size + 8] = ((fmt >>> i) & 1) ? 1 : 0;
  }
  for (let i = 0; i < 8; i++) {
    modules[(size - 1 - i) * size + 8] = ((fmt >>> i) & 1) ? 1 : 0;
  }
  for (let i = 8; i < 15; i++) {
    modules[8 * size + (size - 15 + i)] = ((fmt >>> i) & 1) ? 1 : 0;
  }

  // Build compact SVG path (1 unit per module, quiet zone = 4 modules handled by viewBox)
  let svgPath = "";
  for (let r = 0; r < size; r++) {
    let c = 0;
    while (c < size) {
      if (modules[r * size + c]) {
        const start = c;
        while (c < size && modules[r * size + c]) c++;
        svgPath += `M${start} ${r}h${c - start}v1h-${c - start}z`;
      } else {
        c++;
      }
    }
  }

  return { size, modules, svgPath };
}
