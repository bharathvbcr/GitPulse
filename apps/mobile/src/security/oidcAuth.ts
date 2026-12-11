import type { MdmSecurityPolicy } from "./mdmPolicy";

export interface OidcPkceChallenge {
  readonly codeVerifier: string;
  readonly codeChallenge: string;
  readonly codeChallengeMethod: "S256";
  readonly state: string;
  readonly nonce: string;
}

export interface OidcSession {
  readonly issuer: string;
  readonly subject: string;
  readonly email?: string;
  readonly accessToken: string;
  readonly idToken: string;
  /** Unix timestamp in seconds when the access token expires. */
  readonly expiresAtSec: number;
  readonly scopes: readonly string[];
}

function base64UrlEncode(bytes: Uint8Array): string {
  const g = globalThis as unknown as {
    Buffer?: { from(b: Uint8Array): { toString(enc: string): string } };
    btoa?: (s: string) => string;
  };
  let b64: string;
  if (g.Buffer) {
    b64 = g.Buffer.from(bytes).toString("base64");
  } else if (g.btoa) {
    let binary = "";
    for (let i = 0; i < bytes.length; i += 1) {
      binary += String.fromCharCode(bytes[i]!);
    }
    b64 = g.btoa(binary);
  } else {
    throw new Error("Base64 encoder unavailable in current runtime.");
  }
  return b64.replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

function randomBytes(length: number): Uint8Array {
  const buf = new Uint8Array(length);
  const webCrypto = globalThis.crypto;
  if (!webCrypto || typeof webCrypto.getRandomValues !== "function") {
    throw new Error("CSPRNG (crypto.getRandomValues) unavailable for OIDC PKCE.");
  }
  webCrypto.getRandomValues(buf);
  return buf;
}

async function sha256(input: string): Promise<Uint8Array> {
  const data = new TextEncoder().encode(input);
  const subtle = globalThis.crypto?.subtle;
  if (!subtle) {
    throw new Error("WebCrypto subtle.digest unavailable for OIDC PKCE S256.");
  }
  const digest = await subtle.digest("SHA-256", data);
  return new Uint8Array(digest);
}

/**
 * Generates an RFC 7636 PKCE `S256` challenge pair + CSRF state + OIDC nonce.
 */
export async function createOidcPkceChallenge(): Promise<OidcPkceChallenge> {
  const codeVerifier = base64UrlEncode(randomBytes(32));
  const codeChallenge = base64UrlEncode(await sha256(codeVerifier));
  const state = base64UrlEncode(randomBytes(24));
  const nonce = base64UrlEncode(randomBytes(24));
  return {
    codeVerifier,
    codeChallenge,
    codeChallengeMethod: "S256",
    state,
    nonce,
  };
}

/**
 * Builds the corporate IdP OIDC authorization URL enforcing PKCE `S256`.
 */
export function buildOidcAuthorizeUrl(
  policy: MdmSecurityPolicy,
  challenge: OidcPkceChallenge,
  authorizationEndpoint?: string,
): string {
  if (!policy.oidcIssuerUrl || !policy.oidcClientId || !policy.oidcRedirectUri) {
    throw new Error(
      "SECURITY VIOLATION (OIDC): MDM policy is missing oidc_issuer_url, oidc_client_id, or oidc_redirect_uri.",
    );
  }
  const endpoint = authorizationEndpoint?.trim() || `${policy.oidcIssuerUrl}/authorize`;
  const url = new URL(endpoint);
  if (url.protocol !== "https:") {
    throw new Error("SECURITY VIOLATION (OIDC): Authorization endpoint must use https://.");
  }
  url.searchParams.set("response_type", "code");
  url.searchParams.set("client_id", policy.oidcClientId);
  url.searchParams.set("redirect_uri", policy.oidcRedirectUri);
  url.searchParams.set("scope", policy.oidcScopes.join(" "));
  url.searchParams.set("code_challenge", challenge.codeChallenge);
  url.searchParams.set("code_challenge_method", "S256");
  url.searchParams.set("state", challenge.state);
  url.searchParams.set("nonce", challenge.nonce);
  return url.toString();
}

/**
 * Fail-closed OIDC session gate. When MDM sets `oidcRequired: true`, every relay
 * and SSH CA request MUST present a non-expired OIDC session from the configured issuer.
 */
export function assertOidcSessionValid(
  policy: MdmSecurityPolicy | null | undefined,
  session: OidcSession | null | undefined,
  nowSec = Math.floor(Date.now() / 1000),
): void {
  if (!policy?.oidcRequired) {
    return;
  }
  if (!session) {
    throw new Error(
      "SECURITY VIOLATION (OIDC): Corporate OIDC PKCE login is required by MDM policy before contacting the relay.",
    );
  }
  if (!session.accessToken.trim() || !session.idToken.trim()) {
    throw new Error("SECURITY VIOLATION (OIDC): OIDC session is missing accessToken or idToken.");
  }
  if (!session.subject.trim()) {
    throw new Error("SECURITY VIOLATION (OIDC): OIDC session is missing subject claim.");
  }
  if (session.expiresAtSec <= nowSec) {
    throw new Error(
      "SECURITY VIOLATION (OIDC): Corporate OIDC session has expired. Re-authenticate with your IdP.",
    );
  }
  if (policy.oidcIssuerUrl) {
    const expected = policy.oidcIssuerUrl.replace(/\/+$/, "");
    const actual = session.issuer.trim().replace(/\/+$/, "");
    if (actual !== expected) {
      throw new Error(
        `SECURITY VIOLATION (OIDC): Session issuer "${actual}" does not match MDM oidc_issuer_url "${expected}".`,
      );
    }
  }
}

export function buildOidcAuthHeaders(session: OidcSession | null | undefined): Record<string, string> {
  if (!session?.accessToken?.trim()) {
    return {};
  }
  return {
    Authorization: `Bearer ${session.accessToken.trim()}`,
  };
}
