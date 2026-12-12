import { invoke } from "../ipc/invoke";

export type Tier = "free" | "pro" | "team" | "enterprise";
export type RemoteTier = Tier;

export type RemoteApprovalPolicy = "allow" | "step_up" | "deny";

export interface OrgPolicyBundle {
  org_id: string;
  tier: Tier;
  relay_url?: string;
  remote_approval: RemoteApprovalPolicy;
  allow_pty_input: boolean;
  issued_at: number;
  expires_at: number;
  key_id: string;
  sig_ed25519_b64: string;
}

export type KeychainStatus =
  | { status: "unlocked"; access_group: string }
  | { status: "keychain_locked"; reason: string }
  | { status: "unavailable"; reason: string };

export interface RemoteControlConfig {
  version: number;
  tier: Tier;
  remote_control_enabled: boolean;
  relay_url?: string;
  pty_input_entitled: boolean;
  keychain_access_group: string;
  org_policy_bundle?: OrgPolicyBundle;
  workspace_roots: string[];
  allow_insecure_loopback: boolean;
}

export interface PairedDeviceDto {
  device_id: string;
  label: string;
  connected: boolean;
  revoked: boolean;
  last_seen_ms: number | null;
}

export interface PtyConsentDto {
  token_id: string;
  session_id: string;
  mobile_device_id: string;
  granted_at: number;
  expires_at: number;
}

export interface RemoteControlStatusDto {
  platform_supported: boolean;
  platform_notice: string | null;
  keychain_status: KeychainStatus;
  keychain_provisioned: boolean;
  config: RemoteControlConfig;
  gate_allowed: boolean;
  gate_reason: string | null;
  tunnel_state: "running" | "stopped" | "blocked" | string;
  host_device_id: string | null;
  paired_devices: PairedDeviceDto[];
  active_pty_consents: PtyConsentDto[];
  pty_input_entitled: boolean;
}

export interface KeychainProvisionResultDto {
  host_device_id: string;
  host_x25519_pub_b64: string;
  identity_pub_b64: string;
  status: RemoteControlStatusDto;
}

export interface PairingQrPayloadDto {
  v: number;
  host_id: string;
  relay_url: string;
  host_x25519_pub_b64: string;
  pairing_token: string;
  safety_code: string;
  expires_at_ms: number;
}

export interface PairingQrResultDto {
  payload: PairingQrPayloadDto;
  payload_json: string;
  safety_code: string;
  expires_at_ms: number;
}

export interface RevokeDeviceResultDto {
  device_id: string;
  session_evicted: boolean;
  revoked_consents: number;
  status: RemoteControlStatusDto;
}

export const MAX_PTY_CONSENT_TTL_SECS = 15 * 60;

export function getRemoteControlStatus(): Promise<RemoteControlStatusDto> {
  return invoke<RemoteControlStatusDto>("cmd_remote_status");
}

export function saveRemoteControlConfig(
  config: RemoteControlConfig,
): Promise<RemoteControlStatusDto> {
  return invoke<RemoteControlStatusDto>("cmd_remote_save_config", { config });
}

export function provisionRemoteKeychain(
  rotate = false,
): Promise<KeychainProvisionResultDto> {
  return invoke<KeychainProvisionResultDto>("cmd_remote_provision_keychain", {
    rotate,
  });
}

export function generatePairingQr(): Promise<PairingQrResultDto> {
  return invoke<PairingQrResultDto>("cmd_remote_generate_pairing_qr");
}

export function revokePairedDevice(
  deviceId: string,
): Promise<RevokeDeviceResultDto> {
  return invoke<RevokeDeviceResultDto>("cmd_remote_revoke_device", {
    deviceId,
  });
}

export function grantPtyConsent(
  sessionId: string,
  mobileDeviceId: string,
  ttlSecs: number,
): Promise<PtyConsentDto> {
  const clamped = Math.max(1, Math.min(MAX_PTY_CONSENT_TTL_SECS, Math.floor(ttlSecs)));
  return invoke<PtyConsentDto>("cmd_remote_grant_pty_consent", {
    sessionId,
    mobileDeviceId,
    ttlSecs: clamped,
  });
}

export function revokePtyConsent(tokenId: string): Promise<boolean> {
  return invoke<boolean>("cmd_remote_revoke_pty_consent", { tokenId });
}

// ---------------------------------------------------------------------------
// Standards-compliant ISO/IEC 18004 Byte-mode QR Code encoder (EC Level L,
// Versions 1–15, up to 520 UTF-8 bytes) with zero external dependencies.
// ---------------------------------------------------------------------------

interface QrVersionSpec {
  version: number;
  dataCodewords: number;
  ecPerBlock: number;
  blocks: readonly (readonly [number, number])[];
  align: readonly number[];
}

// ISO/IEC 18004 Table 9 (EC Level L) & Table E.1 (alignment centers).
const QR_SPECS_L: readonly QrVersionSpec[] = [
  { version: 1, dataCodewords: 19, ecPerBlock: 7, blocks: [[1, 19]], align: [] },
  { version: 2, dataCodewords: 34, ecPerBlock: 10, blocks: [[1, 34]], align: [6, 18] },
  { version: 3, dataCodewords: 55, ecPerBlock: 15, blocks: [[1, 55]], align: [6, 22] },
  { version: 4, dataCodewords: 80, ecPerBlock: 20, blocks: [[1, 80]], align: [6, 26] },
  { version: 5, dataCodewords: 108, ecPerBlock: 26, blocks: [[1, 108]], align: [6, 30] },
  { version: 6, dataCodewords: 136, ecPerBlock: 18, blocks: [[2, 68]], align: [6, 34] },
  { version: 7, dataCodewords: 156, ecPerBlock: 20, blocks: [[2, 78]], align: [6, 22, 38] },
  { version: 8, dataCodewords: 194, ecPerBlock: 24, blocks: [[2, 97]], align: [6, 24, 42] },
  { version: 9, dataCodewords: 232, ecPerBlock: 30, blocks: [[2, 116]], align: [6, 26, 46] },
  { version: 10, dataCodewords: 274, ecPerBlock: 18, blocks: [[2, 68], [2, 69]], align: [6, 28, 50] },
  { version: 11, dataCodewords: 324, ecPerBlock: 20, blocks: [[4, 81]], align: [6, 30, 54] },
  { version: 12, dataCodewords: 370, ecPerBlock: 24, blocks: [[2, 92], [2, 93]], align: [6, 32, 58] },
  { version: 13, dataCodewords: 428, ecPerBlock: 26, blocks: [[4, 107]], align: [6, 34, 62] },
  { version: 14, dataCodewords: 461, ecPerBlock: 30, blocks: [[3, 115], [1, 116]], align: [6, 26, 46, 66] },
  { version: 15, dataCodewords: 523, ecPerBlock: 22, blocks: [[5, 87], [1, 88]], align: [6, 26, 48, 70] },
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
  for (let i = 255; i < 512; i++) GF_EXP[i] = GF_EXP[i - 255];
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

function rsRemainder(data: Uint8Array, ecLen: number): Uint8Array {
  const gen = rsGeneratorPoly(ecLen);
  const rem = new Uint8Array(ecLen);
  for (let i = 0; i < data.length; i++) {
    const factor = data[i] ^ rem[0];
    rem.copyWithin(0, 1);
    rem[ecLen - 1] = 0;
    if (factor !== 0) {
      for (let j = 0; j < ecLen; j++) {
        rem[j] ^= gfMul(gen[j + 1], factor);
      }
    }
  }
  return rem;
}

function computeFormatBitsL(mask: number): number {
  const data = (0b01 << 3) | mask;
  let rem = data << 10;
  const poly = 0b10100110111;
  for (let i = 14; i >= 10; i--) {
    if ((rem >>> i) & 1) rem ^= poly << (i - 10);
  }
  return ((data << 10) | rem) ^ 0b101010000010010;
}

function computeVersionBits(version: number): number {
  let rem = version << 12;
  const poly = 0b1111100100101;
  for (let i = 17; i >= 12; i--) {
    if ((rem >>> i) & 1) rem ^= poly << (i - 12);
  }
  return (version << 12) | rem;
}

function maskBit(mask: number, r: number, c: number): boolean {
  switch (mask) {
    case 0: return (r + c) % 2 === 0;
    case 1: return r % 2 === 0;
    case 2: return c % 3 === 0;
    case 3: return (r + c) % 3 === 0;
    case 4: return (Math.floor(r / 2) + Math.floor(c / 3)) % 2 === 0;
    case 5: return ((r * c) % 2) + ((r * c) % 3) === 0;
    case 6: return (((r * c) % 2) + ((r * c) % 3)) % 2 === 0;
    default: return (((r + c) % 2) + ((r * c) % 3)) % 2 === 0;
  }
}

function evaluatePenalty(grid: boolean[][]): number {
  const n = grid.length;
  let penalty = 0;
  for (let r = 0; r < n; r++) {
    let runLen = 1;
    for (let c = 1; c < n; c++) {
      if (grid[r][c] === grid[r][c - 1]) {
        runLen++;
      } else {
        if (runLen >= 5) penalty += 3 + (runLen - 5);
        runLen = 1;
      }
    }
    if (runLen >= 5) penalty += 3 + (runLen - 5);
  }
  for (let c = 0; c < n; c++) {
    let runLen = 1;
    for (let r = 1; r < n; r++) {
      if (grid[r][c] === grid[r - 1][c]) {
        runLen++;
      } else {
        if (runLen >= 5) penalty += 3 + (runLen - 5);
        runLen = 1;
      }
    }
    if (runLen >= 5) penalty += 3 + (runLen - 5);
  }
  for (let r = 0; r < n - 1; r++) {
    for (let c = 0; c < n - 1; c++) {
      const v = grid[r][c];
      if (v === grid[r][c + 1] && v === grid[r + 1][c] && v === grid[r + 1][c + 1]) {
        penalty += 3;
      }
    }
  }
  let dark = 0;
  for (let r = 0; r < n; r++) {
    for (let c = 0; c < n; c++) if (grid[r][c]) dark++;
  }
  const pct = (dark * 100) / (n * n);
  penalty += Math.floor(Math.abs(pct - 50) / 5) * 10;
  return penalty;
}

/**
 * Encodes `payload` into a standards-compliant ISO/IEC 18004 Byte-mode QR Code
 * matrix (Error Correction Level L, Versions 1–15) for zero-dependency SVG
 * rendering inside the mobile pairing sheet.
 */
export function buildPairingMatrix(payload: string): boolean[][] {
  const bytes = new TextEncoder().encode(payload);
  const spec = QR_SPECS_L.find((s) => {
    const countBits = s.version <= 9 ? 8 : 16;
    const totalBits = 4 + countBits + bytes.length * 8;
    return Math.ceil(totalBits / 8) <= s.dataCodewords;
  });
  if (!spec) {
    throw new Error(`Pairing payload too large for QR encoding (${bytes.length} bytes)`);
  }

  const bits: number[] = [];
  const pushBits = (val: number, len: number) => {
    for (let i = len - 1; i >= 0; i--) bits.push((val >>> i) & 1);
  };
  pushBits(0b0100, 4);
  pushBits(bytes.length, spec.version <= 9 ? 8 : 16);
  for (const b of bytes) pushBits(b, 8);

  const capBits = spec.dataCodewords * 8;
  pushBits(0, Math.min(4, capBits - bits.length));
  while (bits.length % 8 !== 0) bits.push(0);

  const dataBytes = new Uint8Array(spec.dataCodewords);
  for (let i = 0; i < bits.length / 8; i++) {
    let v = 0;
    for (let b = 0; b < 8; b++) v = (v << 1) | bits[i * 8 + b];
    dataBytes[i] = v;
  }
  const padBytes = [0xec, 0x11];
  let padIdx = 0;
  for (let i = bits.length / 8; i < spec.dataCodewords; i++) {
    dataBytes[i] = padBytes[padIdx++ % 2];
  }

  const dataBlocks: Uint8Array[] = [];
  const ecBlocks: Uint8Array[] = [];
  let offset = 0;
  for (const [count, len] of spec.blocks) {
    for (let i = 0; i < count; i++) {
      const blk = dataBytes.subarray(offset, offset + len);
      offset += len;
      dataBlocks.push(blk);
      ecBlocks.push(rsRemainder(blk, spec.ecPerBlock));
    }
  }

  const codewords: number[] = [];
  const maxDataLen = Math.max(...dataBlocks.map((b) => b.length));
  for (let i = 0; i < maxDataLen; i++) {
    for (const blk of dataBlocks) {
      if (i < blk.length) codewords.push(blk[i]);
    }
  }
  for (let i = 0; i < spec.ecPerBlock; i++) {
    for (const ec of ecBlocks) codewords.push(ec[i]);
  }

  const size = 17 + 4 * spec.version;
  const base: boolean[][] = Array.from({ length: size }, () => Array(size).fill(false));
  const isFunc: boolean[][] = Array.from({ length: size }, () => Array(size).fill(false));

  const setFunc = (r: number, c: number, dark: boolean) => {
    if (r < 0 || r >= size || c < 0 || c >= size) return;
    isFunc[r][c] = true;
    base[r][c] = dark;
  };

  const placeFinder = (top: number, left: number) => {
    for (let r = -1; r <= 7; r++) {
      for (let c = -1; c <= 7; c++) {
        if (r === -1 || r === 7 || c === -1 || c === 7) {
          setFunc(top + r, left + c, false);
        } else {
          const outer = r === 0 || r === 6 || c === 0 || c === 6;
          const inner = r >= 2 && r <= 4 && c >= 2 && c <= 4;
          setFunc(top + r, left + c, outer || inner);
        }
      }
    }
  };
  placeFinder(0, 0);
  placeFinder(0, size - 7);
  placeFinder(size - 7, 0);

  for (let i = 8; i < size - 8; i++) {
    setFunc(6, i, i % 2 === 0);
    setFunc(i, 6, i % 2 === 0);
  }

  for (const rCenter of spec.align) {
    for (const cCenter of spec.align) {
      const overlapsFinder =
        (rCenter <= 8 && cCenter <= 8) ||
        (rCenter <= 8 && cCenter >= size - 9) ||
        (rCenter >= size - 9 && cCenter <= 8);
      if (overlapsFinder) continue;
      for (let dr = -2; dr <= 2; dr++) {
        for (let dc = -2; dc <= 2; dc++) {
          const dist = Math.max(Math.abs(dr), Math.abs(dc));
          setFunc(rCenter + dr, cCenter + dc, dist !== 1);
        }
      }
    }
  }

  setFunc(size - 8, 8, true);
  for (let i = 0; i < 9; i++) {
    if (i !== 6) {
      isFunc[8][i] = true;
      isFunc[i][8] = true;
    }
  }
  for (let i = 0; i < 8; i++) {
    isFunc[8][size - 1 - i] = true;
    isFunc[size - 1 - i][8] = true;
  }

  if (spec.version >= 7) {
    const vBits = computeVersionBits(spec.version);
    for (let i = 0; i < 18; i++) {
      const bit = ((vBits >>> i) & 1) === 1;
      const r = Math.floor(i / 3);
      const c = size - 11 + (i % 3);
      setFunc(r, c, bit);
      setFunc(c, r, bit);
    }
  }

  let cwBitIdx = 0;
  const totalCwBits = codewords.length * 8;
  let upward = true;
  for (let right = size - 1; right >= 1; right -= 2) {
    if (right === 6) right = 5;
    for (let step = 0; step < size; step++) {
      const r = upward ? size - 1 - step : step;
      for (let dx = 0; dx < 2; dx++) {
        const c = right - dx;
        if (!isFunc[r][c]) {
          let bit = false;
          if (cwBitIdx < totalCwBits) {
            bit = ((codewords[cwBitIdx >>> 3] >>> (7 - (cwBitIdx & 7))) & 1) === 1;
            cwBitIdx++;
          }
          base[r][c] = bit;
        }
      }
    }
    upward = !upward;
  }

  let bestGrid = base;
  let bestPenalty = Number.POSITIVE_INFINITY;
  for (let mask = 0; mask < 8; mask++) {
    const candidate = base.map((row, r) =>
      row.map((val, c) => (isFunc[r][c] ? val : val !== maskBit(mask, r, c))),
    );
    const fmt = computeFormatBitsL(mask);
    for (let i = 0; i <= 5; i++) candidate[8][i] = ((fmt >>> i) & 1) === 1;
    candidate[8][7] = ((fmt >>> 6) & 1) === 1;
    candidate[8][8] = ((fmt >>> 7) & 1) === 1;
    candidate[7][8] = ((fmt >>> 8) & 1) === 1;
    for (let i = 9; i < 15; i++) candidate[14 - i][8] = ((fmt >>> i) & 1) === 1;
    for (let i = 0; i < 8; i++) candidate[size - 1 - i][8] = ((fmt >>> i) & 1) === 1;
    for (let i = 8; i < 15; i++) candidate[8][size - 15 + i] = ((fmt >>> i) & 1) === 1;

    const penalty = evaluatePenalty(candidate);
    if (penalty < bestPenalty) {
      bestPenalty = penalty;
      bestGrid = candidate;
    }
  }

  return bestGrid;
}
