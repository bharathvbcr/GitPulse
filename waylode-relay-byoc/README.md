# waylode-relay-byoc

Auditable, open-source, zero-knowledge Bring-Your-Own-Cloud (BYOC) relay server
for Waylode enterprise self-hosting.

## Security & Edition Guarantees

- **Zero external Go dependencies**: Built strictly from the Go standard library
  so security auditors can inspect every line of code without third-party
  supply-chain risk.
- **Zero-knowledge forwarding**: Validates `GPTF` v1 `OuterFrame` envelopes and
  size limits (`control`/`approval` <= 64 KiB, `pty` <= 16 KiB) and forwards
  opaque Noise `IK` ciphertext verbatim. Never decrypts Noise payloads or stores
  repository source code.
- **Wire-compatible with `waylode-protocol`**: Enforces Ed25519 HTTP/WS request
  signing (`METHOD\nRequestURI\nts\nhex(sha256(body))`), `DeviceCertificate` v2
  verification, `SignedRevocationList` anti-rollback, strict `role`/`device.kind`
  binding, and immediate WebSocket close `4003` on device revocation.
- **No SaaS monetization code**: Excludes hosted Stripe integration, SaaS
  multi-tenant subscription management, and R2 cache storage.
- **Enterprise mTLS**: Supports custom internal CAs and mandatory client
  certificate verification (`--tls-cert`, `--tls-key`, `--tls-client-ca`)
  matching `RelayTlsOptions` and `resolve_corporate_proxy` in Waylode.

## Building & Testing from Source

```bash
cd waylode-relay-byoc
go test -v -race ./...
CGO_ENABLED=0 go build -trimpath -ldflags="-s -w" -o waylode-relay-byoc ./cmd/waylode-relay-byoc
```

## Running with mTLS

```bash
./waylode-relay-byoc serve \
  --addr :8443 \
  --data-dir /var/lib/waylode-relay \
  --paywall-mode byoc \
  --tls-cert /etc/waylode-relay/tls/tls.crt \
  --tls-key /etc/waylode-relay/tls/tls.key \
  --tls-client-ca /etc/waylode-relay/tls/ca.crt \
  --require-mtls=true
```

## Container Image

```bash
docker build -t waylode-relay-byoc:local .
```

## Deployment Manifests

- **Helm chart**: `deploy/helm/waylode-relay-byoc/`
- **Terraform module**: `deploy/terraform/`
- **mTLS PKI & MDM templates**: `deploy/mtls/`
