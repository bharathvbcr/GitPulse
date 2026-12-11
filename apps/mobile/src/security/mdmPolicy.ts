import type { ManagedAppConfig } from "@waylode/crypto";

const LOOPBACK_HOSTS = new Set(["127.0.0.1", "localhost", "[::1]", "::1"]);
const SPKI_PIN_B64_RE = /^(?:sha256\/)?([A-Za-z0-9+/]{43}=)$/;

export interface MdmSecurityPolicy {
  /** Normalized `https://host[:port]` origins allowed by MDM (matches both `https://` and `wss://`). */
  readonly allowedRelayOrigins: readonly string[];
  /** Enterprise root/intermediate CA certificates in PEM format for custom TLS trust. */
  readonly enterpriseCaPem: readonly string[];
  /** Base64-encoded SHA-256 SubjectPublicKeyInfo (SPKI) TLS pins (`sha256/<b64>`). */
  readonly tlsSpkiPinsSha256: readonly string[];
  readonly oidcRequired: boolean;
  readonly oidcIssuerUrl?: string;
  readonly oidcClientId?: string;
  readonly oidcRedirectUri?: string;
  readonly oidcScopes: readonly string[];
  readonly sshCaEndpoint?: string;
  readonly updatesUrl?: string;
  readonly enterpriseSshCertOnly: boolean;
  readonly orgId?: string;
}

export type TlsPinVerifier = (
  targetUrl: string,
  policy: MdmSecurityPolicy,
) => Promise<void> | void;

function normalizeStringList(raw: readonly string[] | string | undefined): string[] {
  if (!raw) return [];
  const items = typeof raw === "string" ? raw.split(",") : [...raw];
  return items.map((item) => item.trim()).filter((item) => item.length > 0);
}

/**
 * Normalizes an origin URL (`https://` or `wss://`) to canonical `https://<host>[:<port>]`
 * so `https://relay.corp.example` and `wss://relay.corp.example` match consistently.
 */
export function normalizeRelayOrigin(rawOrigin: string): string {
  const trimmed = rawOrigin.trim();
  if (!trimmed) {
    throw new Error("SECURITY VIOLATION (MDM): Relay origin must be non-empty.");
  }
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    throw new Error(`SECURITY VIOLATION (MDM): Malformed relay origin "${rawOrigin}".`);
  }
  if (parsed.username || parsed.password) {
    throw new Error("SECURITY VIOLATION (MDM): Relay origin must not contain credentials.");
  }
  const proto = parsed.protocol.toLowerCase();
  if (proto !== "https:" && proto !== "wss:") {
    throw new Error(
      `SECURITY VIOLATION (MDM): Allowed relay origin "${rawOrigin}" must use https:// or wss://.`,
    );
  }
  if (!parsed.hostname) {
    throw new Error(`SECURITY VIOLATION (MDM): Relay origin "${rawOrigin}" is missing a hostname.`);
  }
  const host = parsed.hostname.toLowerCase();
  const port = parsed.port && parsed.port !== "443" ? `:${parsed.port}` : "";
  return `https://${host}${port}`;
}

export function normalizeSpkiPin(rawPin: string): string {
  const trimmed = rawPin.trim();
  const match = SPKI_PIN_B64_RE.exec(trimmed);
  if (!match || !match[1]) {
    throw new Error(
      `SECURITY VIOLATION (MDM): Invalid TLS SPKI SHA-256 pin "${rawPin}". Expected base64 SHA-256 digest.`,
    );
  }
  return `sha256/${match[1]}`;
}

export function validateEnterpriseCaPem(pem: string): string {
  const trimmed = pem.trim();
  if (trimmed.includes("PRIVATE KEY")) {
    throw new Error("SECURITY VIOLATION (MDM): Private keys are forbidden in enterprise_ca_pem.");
  }
  if (!trimmed.includes("-----BEGIN CERTIFICATE-----") || !trimmed.includes("-----END CERTIFICATE-----")) {
    throw new Error("SECURITY VIOLATION (MDM): enterprise_ca_pem must contain a valid PEM X.509 certificate.");
  }
  return trimmed;
}

/**
 * Parses and validates raw native MDM AppConfig into a strict `MdmSecurityPolicy`.
 */
export function parseMdmSecurityPolicy(
  raw: ManagedAppConfig | null | undefined,
): MdmSecurityPolicy | null {
  if (!raw) return null;

  const allowedRelayOrigins = normalizeStringList(raw.allowed_relay_origins).map(
    normalizeRelayOrigin,
  );
  const enterpriseCaPem = (
    typeof raw.enterprise_ca_pem === "string"
      ? [raw.enterprise_ca_pem]
      : [...(raw.enterprise_ca_pem ?? [])]
  )
    .map((p) => p.trim())
    .filter((p) => p.length > 0)
    .map(validateEnterpriseCaPem);
  const tlsSpkiPinsSha256 = normalizeStringList(raw.tls_spki_pins_sha256).map(normalizeSpkiPin);

  let oidcIssuerUrl: string | undefined;
  if (raw.oidc_issuer_url?.trim()) {
    const parsed = new URL(raw.oidc_issuer_url.trim());
    if (parsed.protocol !== "https:") {
      throw new Error("SECURITY VIOLATION (MDM): oidc_issuer_url must use https://.");
    }
    oidcIssuerUrl = parsed.toString().replace(/\/+$/, "");
  }

  let updatesUrl: string | undefined;
  if (raw.updates_url?.trim()) {
    const parsed = new URL(raw.updates_url.trim());
    if (parsed.protocol !== "https:" || parsed.username || parsed.password) {
      throw new Error("SECURITY VIOLATION (MDM): updates_url must be a valid https:// URL without credentials.");
    }
    if (/00000000-0000-0000-0000-000000000000/i.test(raw.updates_url)) {
      throw new Error("SECURITY VIOLATION (MDM): updates_url cannot use the zero-UUID placeholder.");
    }
    updatesUrl = raw.updates_url.trim();
  }

  const oidcRequired = raw.oidc_required === true || Boolean(oidcIssuerUrl && raw.oidc_client_id?.trim());
  const oidcScopes = normalizeStringList(raw.oidc_scopes);

  return {
    allowedRelayOrigins,
    enterpriseCaPem,
    tlsSpkiPinsSha256,
    oidcRequired,
    oidcIssuerUrl,
    oidcClientId: raw.oidc_client_id?.trim() || undefined,
    oidcRedirectUri: raw.oidc_redirect_uri?.trim() || undefined,
    oidcScopes: oidcScopes.length > 0 ? oidcScopes : ["openid", "profile", "email"],
    sshCaEndpoint: raw.ssh_ca_endpoint?.trim() || undefined,
    updatesUrl,
    enterpriseSshCertOnly: raw.enterprise_ssh_cert_only === true,
    orgId: raw.org_id?.trim() || undefined,
  };
}

/**
 * Enforces that `rawUrl` satisfies both transport TLS rules AND MDM `allowed_relay_origins`.
 * When `policy.allowedRelayOrigins` is non-empty, ONLY listed `https://` / `wss://` origins
 * are accepted (cleartext loopback is also rejected under managed policy).
 */
export function assertRelayOriginAllowed(
  rawUrl: string,
  policy?: MdmSecurityPolicy | null,
): URL {
  const trimmed = rawUrl.trim();
  if (!trimmed) {
    throw new Error("SECURITY VIOLATION: Relay URL must be non-empty.");
  }
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    throw new Error(`SECURITY VIOLATION: Malformed relay URL "${rawUrl}".`);
  }
  if (parsed.username || parsed.password) {
    throw new Error("SECURITY VIOLATION: Relay URL must not contain embedded credentials.");
  }

  const proto = parsed.protocol.toLowerCase();
  const hasAllowlist = Boolean(policy && policy.allowedRelayOrigins.length > 0);

  if (proto === "http:" || proto === "ws:") {
    if (hasAllowlist) {
      throw new Error(
        `SECURITY VIOLATION (MDM): Cleartext ${proto} relay URL "${rawUrl}" is forbidden under managed MDM policy.`,
      );
    }
    if (!LOOPBACK_HOSTS.has(parsed.hostname.toLowerCase())) {
      throw new Error(
        `SECURITY VIOLATION: Cleartext ${proto} relay URL is forbidden for non-loopback host "${parsed.hostname}". Use https:// or wss://.`,
      );
    }
    return parsed;
  }

  if (proto !== "https:" && proto !== "wss:") {
    throw new Error(
      `SECURITY VIOLATION: Unsupported relay URL scheme "${parsed.protocol}". Use https:// or wss://.`,
    );
  }

  if (hasAllowlist && policy) {
    const candidateOrigin = normalizeRelayOrigin(trimmed);
    if (!policy.allowedRelayOrigins.includes(candidateOrigin)) {
      throw new Error(
        `SECURITY VIOLATION (MDM): Relay origin "${candidateOrigin}" is not in MDM allowed_relay_origins.`,
      );
    }
  }

  return parsed;
}

/**
 * Verifies a server's presented SHA-256 SPKI pin against MDM `tlsSpkiPinsSha256`.
 * Fails closed on mismatch.
 */
export function verifyServerSpkiPin(
  presentedSpkiSha256: string,
  policy: MdmSecurityPolicy,
): void {
  if (policy.tlsSpkiPinsSha256.length === 0) {
    return;
  }
  const normalized = normalizeSpkiPin(presentedSpkiSha256);
  if (!policy.tlsSpkiPinsSha256.includes(normalized)) {
    throw new Error(
      `SECURITY VIOLATION (MDM TLS Pinning): Server SPKI pin "${normalized}" does not match any MDM tls_spki_pins_sha256 pin.`,
    );
  }
}

/**
 * Checks whether MDM requires custom TLS pinning (enterprise root CA or SPKI pins).
 */
export function hasTlsPinningPolicy(policy?: MdmSecurityPolicy | null): boolean {
  return Boolean(
    policy && (policy.enterpriseCaPem.length > 0 || policy.tlsSpkiPinsSha256.length > 0),
  );
}

/**
 * Runs fail-closed TLS pin verification before any relay or SSH CA network call when
 * MDM configures enterprise root CAs or SPKI pins.
 */
export async function enforceTlsPinning(
  targetUrl: string,
  policy?: MdmSecurityPolicy | null,
  verifyTlsPin?: TlsPinVerifier,
): Promise<void> {
  if (!policy || !hasTlsPinningPolicy(policy)) {
    return;
  }
  if (!verifyTlsPin) {
    throw new Error(
      "SECURITY VIOLATION (MDM TLS Pinning): Enterprise CA or SPKI pins are configured by MDM, but no TLS pin verifier is attached to the transport.",
    );
  }
  await verifyTlsPin(targetUrl, policy);
}
