# Ecosystem Open-Source Legal, Privacy & Contribution Checklist

This document summarizes the unified licensing, privacy, telemetry, and
contribution posture across the public ecosystem repositories (**Waylode**
(`GitPulse`), `DevCouncil`, `Manvi`, `Jarvis`, `gusset`, and `MarkDev`) and
how it separates cleanly from hosted/source-available services such as
`gitpulse-relay`.

## 1. Dual License (`MIT OR Apache-2.0`)

Every public ecosystem repository is dual-licensed under **MIT OR Apache-2.0**
(disjunctive `OR` — downstream users choose either license):

- `LICENSE-MIT` — Canonical OSI/SPDX MIT License (`Copyright (c) 2026 Bharath Chandra Vaddaram`).
- `LICENSE-APACHE` — Canonical Apache License, Version 2.0 (201 lines, unmodified).
- `NOTICE` — Apache-2.0 §4(d) attribution and third-party notices file.
- `DCO.txt` — Verbatim Developer Certificate of Origin Version 1.1 text.
- Package manifests declare SPDX `"MIT OR Apache-2.0"` (`Cargo.toml`, `package.json`,
  and plugin manifests).

### GitHub Licensee Detection Note

GitHub uses [Licensee](https://github.com/licensee/licensee) to populate the
repository sidebar license link and API `license` field:

- Keeping only the unmodified `LICENSE-MIT` and `LICENSE-APACHE` files at
  repository root (without a custom root `LICENSE` summary file) allows GitHub
  Licensee to detect an OSI-approved SPDX license cleanly instead of reporting
  `NOASSERTION` / `Other`.
- Never add a custom root `LICENSE` summary file, merge both license texts into
  one file, or alter the body of `LICENSE-MIT` / `LICENSE-APACHE`; keep both
  canonical files verbatim at repository root.
- Always declare `MIT OR Apache-2.0` explicitly in `Cargo.toml`, `package.json`,
  `README.md`, and `TRADEMARKS.md` (linking directly to `LICENSE-MIT` and
  `LICENSE-APACHE`) so Cargo, npm, SBOM scanners, and human auditors parse the
  disjunctive choice unambiguously.

## 2. Contribution Model: Apache-2.0 §5 + DCO 1.1 (Not a Heavyweight CLA)

We intentionally choose **Apache-2.0 §5 inbound=outbound + DCO 1.1** over a
heavyweight Contributor License Agreement (CLA):

| Mechanism | Purpose | Friction |
| --- | --- | --- |
| **Apache-2.0 §5 (extended to dual `MIT OR Apache-2.0`)** | Ensures every submitted PR grants copyright and patent rights under both `MIT` and `Apache-2.0` without extra paperwork. | Zero |
| **DCO 1.1 (`git commit -s` / `Signed-off-by:`)** | Creates an auditable per-commit provenance record that the contributor authored or has rights to submit the change. | Very low |
| **Heavyweight CLA / Copyright Assignment** | Only required if relicensing community contributions under a proprietary license inside the same repo. | High (detracts casual and corporate contributors) |

### Enforcing DCO 1.1 on GitHub

To enforce `Signed-off-by:` automatically on pull requests without blocking
contributors with legal forms:

1. Install the [DCO GitHub App](https://github.com/apps/dco) on the public
   repositories (or add a lightweight workflow step checking every commit in
   `github.event.pull_request` for a `Signed-off-by:` trailer).
2. Keep the remediation commands in `CONTRIBUTING.md` (`git commit --amend -s`
   and `git rebase --signoff main`).

## 3. Open-Core, Privacy, Cryptography & Trademark Boundaries

- **Code vs. Brand:** Permissive code licenses (`MIT OR Apache-2.0`) do not
  grant trademark rights. Keep [TRADEMARKS.md](../TRADEMARKS.md) explicit about
  both the **Waylode** and historical **`GitPulse`** names and logos.
- **Public OSS vs. Hosted Relay:** Hosted/commercial relay services (such as
  `gitpulse-relay`, licensed under `FCL-1.0-MIT`) live in separate repositories
  with their own `LICENSE`, `SECURITY.md`, `PRIVACY.md`, and `NOTICE` files.
  Never mix FCL/proprietary files into the public `MIT OR Apache-2.0`
  repositories.
- **Privacy & Telemetry Disclosures:** Maintain root [PRIVACY.md](../PRIVACY.md)
  and [TELEMETRY.md](../TELEMETRY.md) accurately scoped to each branch/product
  (`Waylode Primary` on `main` vs. opt-in `Waylode Labs` features).
- **Cryptographic Software Notice:** Waylode uses standard open-source
  cryptographic primitives (Noise `IK`, ChaCha20-Poly1305, Ed25519, X25519,
  P-256, HKDF-SHA256, TLS 1.2+) solely for end-to-end encryption and
  authentication of user-controlled developer sessions. Keep distribution and
  export-classification notes updated before commercial app-store releases, and
  do not claim an external third-party cryptographic audit has completed until a
  signed third-party report is published.
- **Vendored & Pinned Sub-Workspaces:** Third-party vendored crates
  (`src-tauri/framework/`, `src-tauri/vendored/`) retain their upstream licenses
  documented in [NOTICE](../NOTICE). Cross-repo mirrored manifests (such as
  `Manvi/crates/Cargo.toml`, checked by `crate_pins_test.go` against a pinned
  DevCouncil commit) update their `license` field in the same change that bumps
  the upstream pin.
