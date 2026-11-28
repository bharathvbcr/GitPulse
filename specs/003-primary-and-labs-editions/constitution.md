# Constitution & Invariants: 003 - Waylode Primary (Free) & Waylode Labs Editions

1. **Zero Local Paywalls**: Every capability executing locally on the developer's machine or on user-paid BYOK compute (`SSH runners`, `cloud_vms`, multi-forge clients, solo spend tracking, user provider keys/plans) MUST remain free, open source, and executable with `requires_sign_in: false`.
2. **Infrastructure-Only Monetization**: Waylode Labs (`free`, `pro`, `team`, `enterprise`) MAY gate only hosted `gitpulse-relay` sync/coordination, R2 `devmap` caches, hosted private-repo PR checks, or enterprise governance—never local DevCouncil or Manvi core behavior.
3. **Relay Auth & Device Signing**: Every `gitpulse-relay` route MUST require authentication (`requires_sign_in: true`), and sync/space routes MUST verify Ed25519 device signatures.
4. **E2EE Audit Gate**: `device_sync`, `secrets_vault`, `team_killswitch`, and `markdev-sync` MUST NOT accept real customer data until an external cryptography audit signs off.
5. **Public/Private Repository Isolation**: `labs/**` and private internal account/ruleset details MUST remain outside public `bharathvbcr/GitPulse`; public docs and specs MUST never link to private/gitignored Labs files.
