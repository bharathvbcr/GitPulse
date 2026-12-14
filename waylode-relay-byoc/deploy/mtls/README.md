# Enterprise mTLS & MDM Configuration Templates

These templates pair `waylode-relay-byoc` with Waylode's `RelayTlsOptions`,
`resolve_corporate_proxy`, and `ManagedRelayPolicy` (`relay-policy.json`).

## Quick Start

1. Generate an internal CA, server certificate, and endpoint client certificate:
   ```bash
   ./generate-certs.sh ./certs relay.internal.example.com
   ```
2. Start `waylode-relay-byoc` with mTLS enabled:
   ```bash
   waylode-relay-byoc serve \
     --addr :8443 \
     --data-dir /var/lib/waylode-relay \
     --tls-cert ./certs/tls.crt \
     --tls-key ./certs/tls.key \
     --tls-client-ca ./certs/ca.crt \
     --require-mtls=true
   ```
3. Distribute `ca.crt`, `client.crt`, `client.key`, and `relay-policy.example.json`
   as root-owned, non-writable files via MDM:
   - Linux: `/etc/waylode/relay-policy.json`
   - macOS: `/Library/Application Support/Waylode/managed/relay-policy.json`
   - Or via environment variables (`WAYLODE_RELAY_CA_CERT`, `WAYLODE_RELAY_CLIENT_CERT`,
     `WAYLODE_RELAY_CLIENT_KEY`, `WAYLODE_HTTPS_PROXY`).
