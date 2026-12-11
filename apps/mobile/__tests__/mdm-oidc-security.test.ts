import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";
import {
  buildMobileAppConfig,
  validateMobileAppConfig,
  resolveEffectiveUpdatesUrl,
  WAYLODE_DEFAULT_UPDATES_URL,
} from "../app.config";
import {
  parseMdmSecurityPolicy,
  assertRelayOriginAllowed,
  enforceTlsPinning,
  type MdmSecurityPolicy,
} from "../src/security/mdmPolicy";
import {
  createOidcPkceChallenge,
  buildOidcAuthorizeUrl,
  assertOidcSessionValid,
  type OidcSession,
} from "../src/security/oidcAuth";
import {
  assertSecureRelayUrl,
  createNoiseRelayTransport,
} from "../src/client/noiseRelayTransport";

describe("Zero-Trust Mobile Governance (OTA Signing, MDM, OIDC PKCE, TLS Pinning)", () => {
  it("provisions an offline X.509 OTA code-signing certificate (public cert only) and rejects placeholder updates.url", () => {
    const certPath = resolve(__dirname, "../certificates/code-signing-certificate.pem");
    expect(existsSync(certPath)).toBe(true);
    const pem = readFileSync(certPath, "utf8");
    expect(pem).toContain("-----BEGIN CERTIFICATE-----");
    expect(pem).not.toContain("PRIVATE KEY");

    const defaultCfg = buildMobileAppConfig();
    expect(defaultCfg.updates.url).toBe(WAYLODE_DEFAULT_UPDATES_URL);
    expect(() => validateMobileAppConfig(defaultCfg)).not.toThrow();

    // Zero-UUID placeholder must be rejected
    const badPlaceholder = {
      ...defaultCfg,
      updates: {
        ...defaultCfg.updates,
        url: "https://u.expo.dev/00000000-0000-0000-0000-000000000000",
      },
    };
    expect(() => validateMobileAppConfig(badPlaceholder)).toThrow(/placeholder/i);

    // MDM self-hosted override works
    const mdmUrl = "https://ota.corp.example/waylode/manifest";
    expect(resolveEffectiveUpdatesUrl(defaultCfg.updates.url, mdmUrl)).toBe(mdmUrl);
    const mdmCfg = buildMobileAppConfig(undefined, { mdmUpdatesUrl: mdmUrl });
    expect(mdmCfg.updates.url).toBe(mdmUrl);
    expect(() => validateMobileAppConfig(mdmCfg)).not.toThrow();
  });

  it("enforces MDM allowed_relay_origins and blocks rogue relay URLs", () => {
    const policy = parseMdmSecurityPolicy({
      allowed_relay_origins: ["https://relay.corp.example", "wss://relay.corp.example:8443"],
      oidc_required: false,
    });
    expect(policy).not.toBeNull();

    expect(() =>
      assertRelayOriginAllowed("wss://relay.corp.example/v1/tunnel/ws", policy),
    ).not.toThrow();
    expect(() =>
      assertSecureRelayUrl("wss://relay.corp.example/v1/tunnel/ws", policy),
    ).not.toThrow();

    expect(() =>
      assertSecureRelayUrl("wss://rogue-relay.attacker.example/v1/tunnel/ws", policy),
    ).toThrow(/allowed_relay_origins/i);
  });

  it("enforces enterprise SPKI TLS pinning when configured via MDM", async () => {
    const policy = parseMdmSecurityPolicy({
      allowed_relay_origins: ["https://relay.corp.example"],
      tls_spki_pins_sha256: ["sha256/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="],
      oidc_required: false,
    }) as MdmSecurityPolicy;

    // Missing verifier fails closed when pins are configured
    await expect(
      enforceTlsPinning("wss://relay.corp.example/v1/tunnel/ws", policy),
    ).rejects.toThrow(/TLS pinning/i);

    // Passing verifier succeeds
    await expect(
      enforceTlsPinning("wss://relay.corp.example/v1/tunnel/ws", policy, () => {}),
    ).resolves.toBeUndefined();

    // Failing verifier throws
    await expect(
      enforceTlsPinning("wss://relay.corp.example/v1/tunnel/ws", policy, () => {
        throw new Error("TLS SPKI pin mismatch");
      }),
    ).rejects.toThrow(/TLS SPKI pin mismatch/i);
  });

  it("enforces mandatory OIDC PKCE login before opening relay transport", async () => {
    const policy = parseMdmSecurityPolicy({
      allowed_relay_origins: ["https://relay.corp.example"],
      oidc_issuer_url: "https://idp.corp.example",
      oidc_client_id: "waylode-mobile",
      oidc_redirect_uri: "waylode://oidc/callback",
      oidc_required: true,
    }) as MdmSecurityPolicy;

    expect(() => assertOidcSessionValid(policy, null)).toThrow(/OIDC/i);

    // Complete PKCE S256 challenge & authorize URL generation
    const pkce = await createOidcPkceChallenge();
    expect(pkce.codeChallengeMethod).toBe("S256");
    expect(pkce.codeVerifier.length).toBeGreaterThanOrEqual(43);

    const authUrl = buildOidcAuthorizeUrl(policy, pkce);
    expect(authUrl).toContain("code_challenge_method=S256");
    expect(authUrl).toContain("client_id=waylode-mobile");

    const nowSec = Math.floor(Date.now() / 1000);
    const validSession: OidcSession = {
      issuer: "https://idp.corp.example",
      subject: "alice@corp.example",
      accessToken: "access-jwt",
      idToken: "id-jwt",
      expiresAtSec: nowSec + 3600,
      scopes: ["openid", "email"],
    };
    expect(() => assertOidcSessionValid(policy, validSession, nowSec)).not.toThrow();

    // Transport rejects missing OIDC session fail-closed on openTunnel/fetchRevocations
    const transportWithoutOidc = createNoiseRelayTransport({
      relayBaseUrl: "https://relay.corp.example",
      getDeviceId: () => "dev-1",
      getPairedHost: () => null,
      getHostEpoch: () => 1,
      mdmPolicy: policy,
      getOidcSession: () => null,
    });
    await expect(transportWithoutOidc.fetchJson!("GET", "/v1/revocations")).rejects.toThrow(
      /OIDC/i,
    );
  });
});
