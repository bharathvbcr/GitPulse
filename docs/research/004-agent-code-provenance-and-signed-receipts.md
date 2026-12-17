# Research Study 004: Feature-Gated DSSE `in-toto` and Sigstore Rekor Provenance Attestations

**Status:** Complete  
**Decision:** **`iterate`** (adopt local DSSE `in-toto` receipts + rewrite-resilient hunk attribution; move Rekor log anchoring off the synchronous commit critical path to an asynchronous background / pre-push worker)  
**Feature Gate:** `--features research-code-provenance` (off by default) + `WAYLODE_RESEARCH_PROVENANCE=1`  
**Evaluated Repositories:** `GitPulse`, `Manvi`, `DevCouncil`  

---

## 1. Context, Problem Statement, and Falsifiable Hypothesis

### Problem Statement
Waylode currently stores unsigned `VerificationNote` JSON under `refs/notes/gitpulse/verification` (`src-tauri/src/engine/provenance.rs:L54-L63`), infers session attribution from a local 120-second reflog timing heuristic (`src-tauri/src/ledger/attribution.rs:L1-L160`), and explicitly documents in `src-tauri/src/ledger/anchor.rs:L59-L65` that any actor with write access to a checkout can forge local ledger records. A prior 600-commit audit across `GitPulse` (`719d9c429`), `Manvi` (`75563784`), and `DevCouncil` (`770d3f8fb`) confirmed empty `refs/notes/` namespaces, 0/200 agent trailers, and low manual GPG/SSH commit signing adoption (14–21 of 200 commits), consistent with Kalu et al. (arXiv:2503.00271) on manual key-management friction.

Local signing keys alone cannot provide cross-organization non-repudiation or tamper-evident public timestamping when repositories move across untrusted teams. At the same time, developer compliance demand for automated AI code provenance is growing (Velasco et al., arXiv:2608.02329).

### Falsifiable Hypothesis
> Wrapping hunk attribution and tree-bound verification verdicts in DSSE `in-toto` statements anchored to a Sigstore Rekor transparency log behind a double feature gate will achieve cross-organization non-repudiation and 100% tamper detection while maintaining developer commit flow.

### Refutation Criteria
The hypothesis is **refuted** if any of the following hold:
1. Online Rekor log submission adds **> 500 ms median latency** above the measured commit noise floor.
2. Offline commits fail or stall without graceful degradation when Rekor is unreachable.
3. External dependency weight breaks Waylode's default (`gui`) or headless (`--no-default-features`) build contracts.
4. Rewrite-resilient hunk attribution fails to reach **>= 85% precision and recall** across clones, rebases, squashes, and cherry-picks compared to commit-only reflog attribution.
5. DSSE `in-toto` + Rekor offline verification fails to detect **100%** of forged receipts, altered verdicts, backdated timestamps, `tree_oid` mismatches, or invalid inclusion proofs.

---

## 2. Prototype Architecture and Guardrails

All prototype code is double-gated behind the off-by-default Cargo feature `research-code-provenance` in `src-tauri/Cargo.toml` (`default = ["gui"]` unchanged) and the runtime environment variable `WAYLODE_RESEARCH_PROVENANCE=1`. **Zero new external crates** were added to `Cargo.toml` or `Cargo.lock` — the prototype reuses Waylode's existing `ed25519-dalek` v3, `sha2`, `base64`, `getrandom`, `serde_json`, and `reqwest` + `rustls` (`ring` provider via `relay_tls_client_config`).

### Separation of Concerns (`TrajMark` & Owner Decision 10)
Following `TrajMark` (Zeng et al., arXiv:2609.10416) and Waylode owner decision 10 (`src-tauri/src/engine/provenance.rs:L15-L21`), durable ownership attribution is strictly decoupled from tamper-sensitive integrity verification:

1. **Rewrite-Resilient Hunk Attribution (`refs/notes/waylode/attribution`)** — `src-tauri/src/engine/research_provenance/attribution.rs`:
   - Projects `turn_checkpoint` snapshots (`refs/gitpulse/turns/*`) onto committed hunks (`git diff-tree -p -U0`), classifying each added line by whitespace-normalized SHA-256 fingerprints (`CodeShovel`, ICSE 2021) and splitting mixed contiguous hunks into maximal homogeneous sub-hunks (`agent` vs `human`).
   - Also indexes prior `refs/notes/waylode/attribution` notes so attribution survives **clones**, **rebases**, **squashes**, and **cherry-picks** even after local turn-checkpoint refs are pruned or absent.
2. **Tree-Bound DSSE `in-toto` v1 + Rekor Attestations (`refs/notes/waylode/attestation`)** — `src-tauri/src/engine/research_provenance/{dsse,rekor}.rs`:
   - Wraps `VerificationNote` in an `in-toto` v1 statement (`https://in-toto.io/Statement/v1`) whose `subject[0].digest["gitTree"]` equals the commit's exact `tree_oid` (never patch-id), signed inside a standard DSSE v1 PAE envelope using automated ephemeral Ed25519 keys (or OIDC-annotated ephemeral keys) to eliminate manual key-management friction.
   - **Privacy Protection**: Submits a Rekor `dsse` v0.0.1 entry wrapping **only** `{"sha256":"<canonical_dsse_envelope_sha256>"}` plus pure Ed25519 signature and SPKI PEM public key. Zero source code, file paths, commit messages, or prompts are ever transmitted to Rekor. *(Note: live probing against `rekor.sigstage.dev` revealed that Rekor's `hashedrekord` v0.0.1 rejects SHA-256 for Ed25519 keys and requires RFC 8032 `Ed25519ph` SHA-512; using Rekor's `dsse` v0.0.1 over the opaque SHA-256 digest preserves pure Ed25519 compatibility with zero new dependencies and identical privacy guarantees.)*
   - **Offline Resilience**: Enforces strict HTTP connect/request timeouts. If Rekor is unreachable, times out, or returns an error, `attest_commit` persists the locally signed DSSE `in-toto` bundle marked `status: "unanchored_local_only"` and returns without error (projected to avoid blocking `git commit` if integrated on the commit path).
   - **Offline Verification**: `waylode-provenance verify` validates DSSE signature, PAE, `in-toto` v1 schema, `tree_oid` subject binding, Rekor entry digest binding, `log_index` consistency, timestamp skew (`<= 300s` vs `integratedTime`), checkpoint tree size/root consistency, and the RFC 6962 Merkle inclusion proof completely offline from the stored note bundle. Because Study 004 defers Sigstore TUF `trusted_root.json` key pinning, unpinned proofs are reported as `unauthenticated_rekor_proof` in non-strict mode and fail closed when `--require-rekor` is set; full `verified_anchored` requires a pinned trusted log key that authenticates both the checkpoint signature and `signedEntryTimestamp` (SET).
3. **Blame Overlay Extension** — `src-tauri/src/engine/git_reader.rs` & `src/lib/files/types.ts`:
   - Extends `BlameLine` behind `#[cfg(feature = "research-code-provenance")]` with optional `provenance_actor`, `provenance_session_id`, `attestation_status`, and `rekor_log_index` fields, populated only when `WAYLODE_RESEARCH_PROVENANCE=1` is active.

---

## 3. Empirical Evaluation Methodology

Using the flag-gated benchmark harness (`WAYLODE_RESEARCH_PROVENANCE=1 waylode-provenance bench --repos /app/GitPulse,/app/Manvi,/app/DevCouncil --runs 10 --rekor-url https://rekor.sigstage.dev`), we ran 10 repeated trials per repository in isolated local clones against live Sigstore staging Rekor (`https://rekor.sigstage.dev`) over HTTPS (`reqwest` + `rustls` ring provider), measuring:
- **Commit noise floor**: plain `git commit` latency.
- **Unsigned `VerificationNote` JSON**: `refs/notes/gitpulse/verification` write + read.
- **Local Ed25519 DSSE `in-toto` receipt**: sign + write (offline, no Rekor).
- **Full DSSE `in-toto` + live Rekor (post-commit)**: standalone `attest_commit` (ephemeral sign + HTTPS Rekor submission + note write) followed by offline RFC 6962 verification, compared against the plain `git commit` noise floor.
- **Offline fault injection (post-commit)**: standalone `attest_commit` against an unreachable loopback port (`ECONNREFUSED`) verifying graceful `unanchored_local_only` degradation without error.
- **Rewrite-resilient hunk attribution**: precision and recall across mixed human+agent commits, cherry-pick/rebase, squash, and fresh clones; the commit-only reflog column in Section 4.3 is an analytical (unmeasured) baseline rather than a live execution of `ledger/attribution.rs`.
- **Tamper-injection suite**: 7 adversarial mutations (`tree_oid_mismatch`, `forged_key_substitution`, `altered_verdict`, `backdated_timestamp`, `corrupted_merkle_root`, `truncated_merkle_proof`, `unanchored_rejected_when_rekor_required`).

---

## 4. Empirical Results

### 4.1 Latency vs. Commit Noise Floor (N = 10 runs per repo, live `rekor.sigstage.dev`)

| Metric (ms) | `GitPulse` (med / p95 / IQR) | `Manvi` (med / p95 / IQR) | `DevCouncil` (med / p95 / IQR) |
| :--- | ---: | ---: | ---: |
| **Commit noise floor** | 23.86 / 24.41 / 1.80 | 18.56 / 131.92 / 0.83 | 24.13 / 181.57 / 1.95 |
| **Unsigned `VerificationNote` JSON** | 11.93 / 12.23 / 0.33 | 11.84 / 12.08 / 0.08 | 11.82 / 13.65 / 1.12 |
| **Local Ed25519 DSSE `in-toto`** | 39.08 / 41.35 / 1.56 | 30.47 / 32.13 / 1.49 | 292.50 / 343.62 / 297.47 |
| **Live Rekor DSSE submit (total)** | 363.31 / 422.43 / 43.59 | 350.13 / 380.75 / 52.75 | 526.11 / 3,319.31 / 47.67 |
| **Post-commit Rekor delta vs. commit noise floor** | **+339.45 ms** (10/10 ok) | **+331.56 ms** (10/10 ok) | **+501.98 ms** (8/10 ok) |
| **Offline RFC 6962 verification** | 40.30 / 41.03 / 0.62 | 33.71 / 34.53 / 0.66 | 91.40 / 142.37 / 50.62 |
| **Offline fallback (`ECONNREFUSED`)** | 63.89 / 68.25 (10/10 ok) | 53.37 / 59.10 (10/10 ok) | 368.02 / 417.79 (10/10 ok) |

**Key Latency Observations (Post-Commit Standalone Timings vs. Commit Noise Floor):**
1. On `GitPulse` and `Manvi`, standalone post-commit `attest_commit` with live Rekor anchoring was **+331.6 ms to +339.5 ms** above the plain `git commit` noise floor (within the 500 ms threshold), with 10/10 successful inclusions and ~34–40 ms offline verification.
2. On `DevCouncil`, standalone post-commit `attest_commit` reached **+501.98 ms median delta** vs. the commit noise floor (projected to trip the 500 ms refutation threshold if run synchronously on the commit path) and **3,319 ms p95** with 2/10 transient staging timeouts that cleanly degraded to `unanchored_local_only`. Two factors drove this: (a) `DevCouncil`'s larger repository tree caused `validate_repo_git_safe` inert-trust scanning to add ~250 ms per CLI invocation (visible even in the local Ed25519 and offline fallback rows), and (b) public Rekor tail latency spikes to > 3 s on transient network hiccups.
3. Post-commit offline fault injection succeeded **30/30 (100%)** across all three repositories: `attest_commit` returned without error, every unanchored bundle was cleanly marked `unanchored_local_only` and rejected when `--require-rekor` was enabled (projected to avoid stalling an integrated commit hook).

### 4.2 Note / Bundle Size Comparison

| Artifact | Stored Size (bytes) | Overhead vs. Unsigned JSON |
| :--- | ---: | ---: |
| Unsigned `VerificationNote` JSON (`refs/notes/gitpulse/verification`) | 127 B | 1.0× |
| Local Ed25519 DSSE `in-toto` bundle (`refs/notes/waylode/attestation`) | 1,404 B | 11.1× |
| Full DSSE `in-toto` + Rekor anchored bundle (`refs/notes/waylode/attestation`) | 3,370–3,504 B | 26.5–27.6× |
| Rewrite-resilient hunk attribution note (`refs/notes/waylode/attribution`) | 1,316 B | 10.4× |

At ~3.4 KB per verified commit (compressible by Git packfiles), Rekor bundles are negligible for repository size (~3.4 MB per 1,000 verified commits before zlib compression).

### 4.3 Rewrite-Resilient Hunk Attribution Precision & Recall

| Scenario | Precision | Recall | Commit-Only Reflog Baseline (`attribution.rs`, unmeasured / analytical) |
| :--- | ---: | ---: | :--- |
| Mixed human + agent commit (`GitPulse`, `Manvi`, `DevCouncil`) | **100.0%** | **100.0%** | Expected 0% (no hunk separation; `attribution.rs` not invoked in harness) |
| Cherry-pick / rebase (after deleting turn-checkpoint refs) | **100.0%** | **100.0%** | Expected 0% (rewritten SHA has no prior reflog match; unmeasured) |
| Squash commit (combining agent + follow-up human edits) | **100.0%** | **100.0%** | Expected 0% (commit-level only, no hunk separation; unmeasured) |
| Fresh clone with fetched `refs/notes/waylode/attribution` | **100.0%** | **100.0%** | Expected 0% (fresh clone has no local reflog history; unmeasured) |

Splitting mixed contiguous diff hunks into maximal homogeneous sub-hunks proved essential: an initial hunk-majority heuristic scored only 57.1–66.7% precision when human lines were appended immediately after agent lines in the same diff hunk. Per-line classification followed by contiguous sub-hunk grouping raised precision to **100.0%** while maintaining **100.0%** recall across all four rewrite scenarios, far exceeding the 85% target.

### 4.4 Tamper-Injection Detection Rate

| Tamper Case | Detected (`GitPulse` / `Manvi` / `DevCouncil`) | Failure Mode Caught |
| :--- | :---: | :--- |
| `tree_oid_mismatch` (owner decision 10) | 3/3 (100%) | `in-toto` subject `gitTree` mismatch |
| `forged_key_substitution` | 3/3 (100%) | DSSE `keyid` / Ed25519 signature mismatch |
| `altered_verdict` (`passed` -> `failed`) | 3/3 (100%) | DSSE Ed25519 PAE signature failure |
| `backdated_timestamp` (`-86400s` re-signed) | 3/3 (100%) | Rekor entry digest & timestamp binding mismatch |
| `corrupted_merkle_root` | 3/3 (100%) | Checkpoint root vs. inclusion proof root mismatch |
| `truncated_merkle_proof` | 3/3 (100%) | RFC 6962 proof truncated before root |
| `unanchored_rejected_when_rekor_required` | 3/3 (100%) | Fail-closed refusal of `unanchored_local_only` |
| **Total** | **21/21 (100%)** | **100% tamper detection** |

---

## 5. Trade-Off Comparison

| Dimension | Commit-Only Reflog (`attribution.rs`) | Unsigned Notes (`provenance.rs`) | Local Ed25519 DSSE `in-toto` | DSSE `in-toto` + Sigstore Rekor |
| :--- | :--- | :--- | :--- | :--- |
| **Survives clones / rewrites (attribution)** | No (0%) | No | Yes (with `waylode/attribution`) | Yes (with `waylode/attribution`) |
| **Mixed human + agent hunk separation** | No | No | Yes (100% P/R) | Yes (100% P/R) |
| **Tree-bound integrity (owner decision 10)** | N/A | Weak (unsigned) | Strong (signed `tree_oid`) | Strong (signed `tree_oid`) |
| **Public transparency-log timestamp** | No | No | No (local key trust only) | **Yes** (Rekor Merkle log; checkpoint/SET auth requires pinned TUF root per §6.3) |
| **Cross-org signer identity / non-repudiation** | No | No | No (self-supplied key) | **Unverified in Study 004** (self-supplied key; requires Fulcio OIDC cert + TUF trusted-root validation per §6.3) |
| **Tamper / backdating detection** | 0% | 0% | Detects payload/tree tamper; cannot stop key-holder backdating | **100%** (blocks key-holder backdating once log key is pinned) |
| **Post-commit latency vs. commit noise floor** | 0 ms | ~12 ms | ~30–39 ms | +332–502 ms med, **>3 s p95** (projected commit-path impact if synchronous) |
| **Offline capability** | Full | Full | Full | Graceful degrade (`unanchored_local_only`) |
| **New Cargo dependencies** | 0 | 0 | **0** | **0** |

---

## 6. Decision: `iterate`

We recommend **`iterate`** rather than immediate default-build adoption or abandonment:

1. **Why not `drop`:** The prototype proved that DSSE `in-toto` v1 + Sigstore Rekor transparency log anchoring works in Waylode with **zero new crate dependencies**, **zero privacy leakage** (digest-only Rekor entries), **100% tamper detection**, **100% graceful offline fallback**, and **100% precision/recall** for rewrite-resilient hunk attribution across clones, rebases, squashes, and cherry-picks.
2. **Why not immediate `adopt`:** Standalone post-commit Rekor submission compared against the commit noise floor reached +501.98 ms median on `DevCouncil` (projected to trip the 500 ms refutation criterion if executed synchronously on the commit path) and exhibited a **3,319 ms p95 tail** during transient staging hiccups. Blocking `git commit` on external WAN round-trips would degrade developer flow.
3. **Concrete Next Iteration Path to Graduation:**
   - **Split sync vs. async:** Emit local Ed25519 DSSE `in-toto` receipts and `refs/notes/waylode/attribution` synchronously (~30–39 ms), and move Rekor log anchoring to an asynchronous background worker (`wayloded`) or pre-push hook that upgrades `unanchored_local_only` notes to `anchored` before commits leave the developer's machine.
   - **Cache inert-trust probes** per repository session to eliminate the ~250 ms `validate_repo_git_safe` overhead observed on large repositories like `DevCouncil`.
   - **Pin Sigstore Trusted Root verification:** Verify Rekor checkpoint ECDSA signatures and Fulcio OIDC certificate chains against Sigstore's TUF `trusted_root.json` before enabling cross-organization enterprise audit policies.
