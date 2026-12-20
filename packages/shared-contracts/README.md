# @bharathvbcr/shared-contracts

Versioned shared contract bundle for **DevCouncil**, **Manvi**, and **Waylode (GitPulse)**.

## Contents

- `serve.ops.schema.json` — Canonical `manvi serve` NDJSON wire schema.
- `schema-versions/v1.json` — Canonical DevCouncil storage and format schema versions.
- `devmap-tools.json` — Shared DevMap MCP tool names published by `devmap-serve` and served by Waylode.
- `manifest.json` — Deterministic SHA-256 checksums for every contract file and the canonical bundle `digest`.

## Canonical Bundle Digest

`manifest.json` computes `digest` as the lowercase hex SHA-256 of:

```text
package=@bharathvbcr/shared-contracts
version=<semver>
<sha256>  devmap-tools.json
<sha256>  schema-versions/v1.json
<sha256>  serve.ops.schema.json
```

Each repository vendors this immutable package at `packages/shared-contracts/` so air-gapped local builds, `ci:local`, and hosted CI verify conformance without cloning sibling repositories.
