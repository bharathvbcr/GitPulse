# Security Policy

Do **not** report a security vulnerability in a public issue, pull request, or
discussion. Report it privately through GitHub's private vulnerability
reporting:

**[Open a private Security Advisory](https://github.com/bharathvbcr/GitPulse/security/advisories/new)**

This is the primary reporting channel. Waylode does not publish a security email
address. Include the version (or commit), the platform, what you expected, what
happened, and the smallest steps that reproduce the issue.

## Fallback maintainer contact

If you cannot use GitHub's private Security Advisory form, contact the
maintainer, [@bharathvbcr](https://github.com/bharathvbcr), through the contact
options listed on their GitHub profile. Do **not** include vulnerability details
in that initial message; ask for a private channel instead.

## Supported versions

Security fixes are made against the **latest published release** (the newest tag
on the [Releases page](https://github.com/bharathvbcr/GitPulse/releases), beta
or stable) and against `main`. Older releases are not patched; the fix is to
update to the latest release.

## Response targets

Waylode is maintained by one person, so these are targets rather than
guarantees:

- **Acknowledgement:** within 5 business days of your report.
- **Assessment:** within 14 days of acknowledgement (accepted, needs more
  information, or not a vulnerability, with the reason).
- **Fix and disclosure:** for a confirmed issue, the maintainer will coordinate
  a fix and disclosure date and publish the advisory (with a CVE where
  applicable) when a patched release is available. Please allow a reasonable
  window (by default up to 90 days from the report) before public disclosure.

## Full security model

For Waylode's full threat model, isolation boundaries, trust model, and
dependency advisory status, see [docs/SECURITY.md](docs/SECURITY.md).
