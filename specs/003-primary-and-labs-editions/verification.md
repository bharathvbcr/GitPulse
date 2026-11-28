# Verification Plan: 003 - Waylode Primary (Free) & Waylode Labs Editions

## Deterministic Validation & Public-Hygiene Gates

1. **Specification Validation**:
   - `devcouncil spec validate 003 --strict --json --project-root /Users/bharath/Code/devtools/GitPulse`
2. **JSON Schema Validity & Cross-Repo Parity**:
   - `python3 -m json.tool specs/003-primary-and-labs-editions/contracts/edition-boundary.schema.json`
   - Cross-check `contracts/edition-boundary.schema.json` against `DevCouncil/specs/003-stack-boundaries-and-non-overlap/contracts/ownership-matrix.json` and Manvi `specs/001`–`002`.
3. **Public Hygiene & Contract Suite**:
   - `devmap doc-drift --json` (verify 0 findings across active docs/specs and zero broken links to private `LABS.md` / `SUBSCRIPTION_IMPLEMENTATION_PLAN.md` / `AWS_LABS_TEST_PLAN.md`)
   - `bun run vitest run scripts/brand-rename-contract.test.ts scripts/architecture-docs-contract.test.ts scripts/documented-counts-contract.test.ts scripts/archive-separation-contract.test.ts scripts/adv-l5-cursor-docs.test.ts scripts/l5-cursor-docs-claims.test.ts scripts/check-schema-parity.test.ts scripts/verdict-contract.test.ts scripts/agent-guidance.test.ts scripts/release-workflow.test.ts scripts/plugin-contract.test.ts scripts/bench-gate-adversary.test.ts`
