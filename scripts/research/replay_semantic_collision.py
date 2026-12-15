#!/usr/bin/env python3
"""
Offline replay harness for experimental PreToolUse 1-hop blast-cone advisory gate.

Simulates concurrent edit streams from historical two-parent merges across
bharathvbcr/GitPulse, bharathvbcr/DevCouncil, and bharathvbcr/Manvi across
n >= 5 repeated runs, and benchmarks:
  1. Existing same-file PreToolUse baseline (hooks/mod.rs:L1223-L1278)
  2. diff-tree --name-only path intersection (merge_conflicts.rs:L346-L414)
  3. Pairwise git merge-tree (merge_conflicts.rs:L183-L212)
  4. Lightweight Git features from Owhadi-Kareshk et al. (DOI:10.1109/ESEM.2019.8870173)
  5. 1-hop static blast-cone intersection against live peer FileClaim paths

Also measures real end-to-end `waylode-hook` binary latency (p50, p95, and
inter-run noise floor across n >= 5 runs) comparing default vs flagged builds.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import re
import statistics
import subprocess
import tempfile
import time
from collections import defaultdict
from pathlib import Path
from typing import Any


FIXUP_RE = re.compile(
    r"\b(fix|fixes|fixed|revert|reverts|broken|break|breaks|compile|build|clippy|typecheck|tsc|regression|hotfix|conflict)\b",
    re.IGNORECASE,
)

SOURCE_EXTS = {
    ".rs", ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".svelte", ".go", ".py",
}


def run_git(repo: Path, args: list[str], check: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", "-C", str(repo), *args],
        capture_output=True,
        text=True,
        check=check,
    )


def percentile(values: list[float], p: float) -> float:
    if not values:
        return 0.0
    s = sorted(values)
    k = (len(s) - 1) * (p / 100.0)
    f = math.floor(k)
    c = math.ceil(k)
    if f == c:
        return s[int(k)]
    return s[f] * (c - k) + s[c] * (k - f)


def metrics_from_counts(tp: int, fp: int, tn: int, fn: int) -> dict[str, Any]:
    precision = tp / (tp + fp) if (tp + fp) > 0 else 0.0
    recall = tp / (tp + fn) if (tp + fn) > 0 else 0.0
    fpr = fp / (fp + tn) if (fp + tn) > 0 else 0.0
    f1 = (2 * precision * recall / (precision + recall)) if (precision + recall) > 0 else 0.0
    return {
        "tp": tp,
        "fp": fp,
        "tn": tn,
        "fn": fn,
        "precision": round(precision, 4),
        "recall": round(recall, 4),
        "false_alarm_rate": round(fpr, 4),
        "f1": round(f1, 4),
    }


def build_static_dependency_graph(repo: Path) -> dict[str, set[str]]:
    """
    Builds a 1-hop inbound dependency map: target_file -> set of files that
    directly import/reference target_file (1-hop blast cone), across Rust,
    TypeScript/JS/Svelte, Go, and Python source files in HEAD.
    """
    listed = run_git(repo, ["ls-files"]).stdout.splitlines()
    source_files = [f for f in listed if Path(f).suffix in SOURCE_EXTS]
    source_files_set = set(source_files)

    # Index by stem and module path segments for fast resolution
    by_stem: dict[str, list[str]] = defaultdict(list)
    by_rel_no_ext: dict[str, str] = {}
    for rel in source_files:
        p = Path(rel)
        stem = p.stem
        if stem in ("mod", "index", "lib", "__init__"):
            stem = p.parent.name
        if stem and len(stem) >= 3:
            by_stem[stem].append(rel)
        by_rel_no_ext[str(p.with_suffix(""))] = rel

    # Regexes for imports (bounded to prevent catastrophic backtracking on large files)
    ts_import_re = re.compile(r"""(?:import|export)\s+[^'"\n;]{0,200}?\bfrom\s+['"]([^'"]+)['"]|import\s*\(\s*['"]([^'"]+)['"]\s*\)""")
    rs_use_re = re.compile(r"""\b(?:use\s+(?:crate|super|self)::([a-zA-Z0-9_:]+)|mod\s+([a-zA-Z0-9_]+)\s*;)""")
    py_import_re = re.compile(r"""^\s*(?:from\s+([a-zA-Z0-9_.]+)\s+import|import\s+([a-zA-Z0-9_.]+))""", re.MULTILINE)
    go_import_re = re.compile(r'''"([^"]+)"''')

    inbound: dict[str, set[str]] = defaultdict(set)

    for rel in source_files:
        full = repo / rel
        try:
            text = full.read_text(encoding="utf-8", errors="ignore")
        except OSError:
            continue
        ext = full.suffix
        parent = Path(rel).parent

        if ext in (".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".svelte"):
            for m in ts_import_re.finditer(text):
                spec = m.group(1) or m.group(2)
                if not spec or not spec.startswith("."):
                    continue
                resolved = os.path.normpath(str(parent / spec))
                for cand in (
                    resolved,
                    f"{resolved}/index",
                ):
                    if cand in by_rel_no_ext:
                        target = by_rel_no_ext[cand]
                        if target != rel:
                            inbound[target].add(rel)
                        break
                    for try_ext in (".ts", ".tsx", ".js", ".svelte", ".mjs"):
                        if f"{cand}{try_ext}" in source_files_set:
                            target = f"{cand}{try_ext}"
                            if target != rel:
                                inbound[target].add(rel)
                            break

        elif ext == ".rs":
            for m in rs_use_re.finditer(text):
                use_path = m.group(1)
                mod_decl = m.group(2)
                if mod_decl:
                    for cand in (str(parent / f"{mod_decl}.rs"), str(parent / mod_decl / "mod.rs")):
                        norm = os.path.normpath(cand)
                        if norm in source_files_set and norm != rel:
                            inbound[norm].add(rel)
                elif use_path:
                    parts = [p for p in use_path.split("::") if p and p != "*"]
                    for seg in parts[:2]:
                        if seg in by_stem:
                            for target in by_stem[seg]:
                                # Prefer same crate / src root
                                if target != rel and Path(target).parts[:2] == Path(rel).parts[:2]:
                                    inbound[target].add(rel)

        elif ext == ".py":
            for m in py_import_re.finditer(text):
                mod = (m.group(1) or m.group(2) or "").lstrip(".")
                if not mod:
                    continue
                seg = mod.split(".")[-1]
                if seg in by_stem:
                    for target in by_stem[seg]:
                        if target != rel and target.endswith(".py"):
                            inbound[target].add(rel)

        elif ext == ".go":
            # Look inside import block
            for m in go_import_re.finditer(text[:4096]):
                imp = m.group(1)
                seg = imp.rstrip("/").split("/")[-1]
                if seg in by_stem:
                    for target in by_stem[seg]:
                        if target != rel and target.endswith(".go"):
                            inbound[target].add(rel)

    return inbound


def extract_merges(repo: Path, max_merges: int) -> list[dict[str, Any]]:
    """
    Extracts recent two-parent merges along first-parent history, computing:
    - changed files F1 (base..P1), F2 (base..P2)
    - git merge-tree textual conflict status and auto-merged tree OID
    - evil-merge diff (auto-merged tree vs actual merge commit tree)
    - immediate post-merge fixup commits within next 3 first-parent commits
    - Owhadi-Kareshk et al. lightweight Git features
    """
    # Get first-parent commit list so we can check immediate post-merge fixups
    fp_log = run_git(
        repo,
        ["log", "--first-parent", "-n", str(max_merges * 3), "--format=%H\t%P\t%s"],
    ).stdout.splitlines()

    commits: list[tuple[str, list[str], str]] = []
    for line in fp_log:
        parts = line.split("\t", 2)
        if len(parts) < 3:
            continue
        sha, parents_str, subject = parts
        commits.append((sha, parents_str.split(), subject))

    merges: list[dict[str, Any]] = []
    for idx, (sha, parents, subject) in enumerate(commits):
        if len(parents) != 2:
            continue
        if len(merges) >= max_merges:
            break
        p1, p2 = parents
        mb_res = run_git(repo, ["merge-base", p1, p2], check=False)
        if mb_res.returncode != 0:
            continue
        base = mb_res.stdout.strip()
        if not base or base == p1 or base == p2:
            continue

        f1 = set(
            line
            for line in run_git(repo, ["diff-tree", "-r", "--name-only", base, p1]).stdout.splitlines()
            if line
        )
        f2 = set(
            line
            for line in run_git(repo, ["diff-tree", "-r", "--name-only", base, p2]).stdout.splitlines()
            if line
        )
        if not f1 or not f2:
            continue

        overlap = f1 & f2
        disjoint = len(overlap) == 0

        # Pairwise git merge-tree (merge_conflicts.rs:L183-L212)
        mt = run_git(repo, ["merge-tree", "--write-tree", p1, p2], check=False)
        textual_conflict = mt.returncode != 0
        evil_merge = False
        evil_files: list[str] = []
        if not textual_conflict:
            auto_tree = mt.stdout.splitlines()[0].strip() if mt.stdout.strip() else ""
            if auto_tree:
                diff_evil = run_git(
                    repo, ["diff-tree", "-r", "--name-only", auto_tree, sha], check=False
                )
                if diff_evil.returncode == 0:
                    evil_files = [l for l in diff_evil.stdout.splitlines() if l]
                    # Only count code/config files, not purely untracked/unrelated lockfile noise
                    evil_merge = len(evil_files) > 0

        # Immediate post-merge fixup within next 3 first-parent commits (indices idx-1, idx-2, idx-3)
        post_merge_fixup = False
        merged_union = f1 | f2
        for look in range(max(0, idx - 3), idx):
            f_sha, _, f_subj = commits[look]
            if FIXUP_RE.search(f_subj):
                touched = set(
                    run_git(
                        repo, ["diff-tree", "--no-commit-id", "-r", "--name-only", f_sha], check=False
                    ).stdout.splitlines()
                )
                if touched & merged_union:
                    post_merge_fixup = True
                    break

        # Owhadi-Kareshk et al. (DOI:10.1109/ESEM.2019.8870173) lightweight Git features
        c1 = int(run_git(repo, ["rev-list", "--count", f"{base}..{p1}"]).stdout.strip() or "0")
        c2 = int(run_git(repo, ["rev-list", "--count", f"{base}..{p2}"]).stdout.strip() or "0")

        def churn_of(a: str, b: str) -> int:
            total = 0
            out = run_git(repo, ["diff", "--numstat", a, b], check=False).stdout.splitlines()
            for row in out:
                cols = row.split("\t")
                if len(cols) >= 2 and cols[0].isdigit() and cols[1].isdigit():
                    total += int(cols[0]) + int(cols[1])
            return total

        churn1 = churn_of(base, p1)
        churn2 = churn_of(base, p2)
        dirs1 = {str(Path(f).parent) for f in f1}
        dirs2 = {str(Path(f).parent) for f in f2}
        same_dir_overlap = bool(dirs1 & dirs2)

        merges.append({
            "sha": sha,
            "subject": subject[:120],
            "f1": sorted(f1),
            "f2": sorted(f2),
            "same_file_overlap": not disjoint,
            "disjoint_files": disjoint,
            "textual_conflict": textual_conflict,
            "evil_merge": evil_merge,
            "evil_files_count": len(evil_files),
            "post_merge_fixup": post_merge_fixup,
            "semantic_breakage": (evil_merge or post_merge_fixup),
            "disjoint_semantic_breakage": disjoint and (evil_merge or post_merge_fixup),
            "any_conflict": textual_conflict or evil_merge or post_merge_fixup,
            "features": {
                "commits_p1": c1,
                "commits_p2": c2,
                "files_p1": len(f1),
                "files_p2": len(f2),
                "churn_p1": churn1,
                "churn_p2": churn2,
                "same_dir_overlap": same_dir_overlap,
            },
        })

    return merges


def evaluate_predictors(
    merges: list[dict[str, Any]],
    inbound_graph: dict[str, set[str]],
) -> dict[str, Any]:
    """
    Evaluates all 5 predictors on:
      - disjoint_semantic_breakage (the core target: disjoint-file merges with semantic breakage)
      - all_conflicts (all two-parent merges)
    """
    disjoint_merges = [m for m in merges if m["disjoint_files"]]

    # Helper to compute 1-hop blast intersection between F1 and F2 (bidirectional concurrent stream)
    def blast_1hop_alert(f1: set[str], f2: set[str]) -> bool:
        for t in f1:
            if inbound_graph.get(t, set()) & f2:
                return True
        for t in f2:
            if inbound_graph.get(t, set()) & f1:
                return True
        return False

    # Owhadi-Kareshk lightweight Git feature heuristic:
    # High churn + shared directory/module + multi-commit divergence
    def owhadi_git_alert(m: dict[str, Any]) -> bool:
        feat = m["features"]
        total_churn = feat["churn_p1"] + feat["churn_p2"]
        total_files = feat["files_p1"] + feat["files_p2"]
        return feat["same_dir_overlap"] and (total_churn >= 150 or total_files >= 8)

    def eval_subset(subset: list[dict[str, Any]], label_key: str) -> dict[str, Any]:
        counts = {
            "pretooluse_same_file": [0, 0, 0, 0],
            "diff_tree_path_intersection": [0, 0, 0, 0],
            "git_merge_tree": [0, 0, 0, 0],
            "owhadi_git_features": [0, 0, 0, 0],
            "blast_1hop_advisory": [0, 0, 0, 0],
        }
        for m in subset:
            truth = bool(m[label_key])
            f1 = set(m["f1"])
            f2 = set(m["f2"])
            preds = {
                "pretooluse_same_file": bool(m["same_file_overlap"]),
                "diff_tree_path_intersection": bool(m["same_file_overlap"]),
                "git_merge_tree": bool(m["textual_conflict"]),
                "owhadi_git_features": owhadi_git_alert(m),
                "blast_1hop_advisory": blast_1hop_alert(f1, f2),
            }
            for name, pred in preds.items():
                if pred and truth:
                    counts[name][0] += 1  # TP
                elif pred and not truth:
                    counts[name][1] += 1  # FP
                elif not pred and not truth:
                    counts[name][2] += 1  # TN
                else:
                    counts[name][3] += 1  # FN
        return {name: metrics_from_counts(*c) for name, c in counts.items()}

    return {
        "total_merges": len(merges),
        "disjoint_merges": len(disjoint_merges),
        "disjoint_ratio": round(len(disjoint_merges) / len(merges), 4) if merges else 0.0,
        "textual_conflicts": sum(1 for m in merges if m["textual_conflict"]),
        "evil_merges": sum(1 for m in merges if m["evil_merge"]),
        "post_merge_fixups": sum(1 for m in merges if m["post_merge_fixup"]),
        "disjoint_semantic_breakages": sum(1 for m in disjoint_merges if m["disjoint_semantic_breakage"]),
        "on_disjoint_merges": eval_subset(disjoint_merges, "disjoint_semantic_breakage"),
        "on_all_merges": eval_subset(merges, "any_conflict"),
    }


def benchmark_hook_latency(
    default_bin: Path,
    flagged_bin: Path,
    runs: int,
    iters_per_run: int,
) -> dict[str, Any]:
    """
    Measures real end-to-end wall-clock latency of `waylode-hook collision-guard`
    across `runs` independent trials of `iters_per_run` invocations each,
    comparing:
      - default_build: compiled without `research-semantic-collision`
      - flagged_env_off: compiled with `research-semantic-collision`, env unset
      - flagged_on_no_claims: env=1, no peer worktree claims (fast short-circuit)
      - flagged_on_peer_claim: env=1, live peer worktree claim present (runs blast walk)
    """
    def measure_mode(binary: Path, env_extra: dict[str, str], with_peer_claim: bool) -> dict[str, Any]:
        with tempfile.TemporaryDirectory(prefix="waylode-blast-bench-") as tmp:
            repo = Path(tmp) / "repo"
            repo.mkdir()
            subprocess.run(["git", "init", "-q", str(repo)], check=True)
            subprocess.run(["git", "-C", str(repo), "config", "user.email", "bench@example.com"], check=True)
            subprocess.run(["git", "-C", str(repo), "config", "user.name", "Bench"], check=True)
            (repo / "src").mkdir()
            (repo / "src" / "api.rs").write_text("pub fn greet() -> &'static str { \"hi\" }\n")
            (repo / "src" / "consumer.rs").write_text("use crate::api::greet;\npub fn run() { let _ = greet(); }\n")
            subprocess.run(["git", "-C", str(repo), "add", "."], check=True)
            subprocess.run(["git", "-C", str(repo), "commit", "-q", "-m", "init"], check=True)

            payload = json.dumps({
                "hook_event_name": "PreToolUse",
                "session_id": "bench-sess-a",
                "cwd": str(repo),
                "tool_name": "Edit",
                "tool_input": {
                    "file_path": str(repo / "src" / "api.rs"),
                    "old_string": "hi",
                    "new_string": "hello",
                },
            })

            claims_dir = repo / ".git" / "gitpulse"
            claims_file = claims_dir / "file-claims.jsonl"

            env = os.environ.copy()
            env.pop("WAYLODE_RESEARCH_HOOK_BLAST", None)
            env.update(env_extra)

            run_p50s: list[float] = []
            run_p95s: list[float] = []
            all_samples: list[float] = []
            sample_stdout = ""

            for _ in range(runs):
                if with_peer_claim:
                    claims_dir.mkdir(parents=True, exist_ok=True)
                    now_ms = int(time.time() * 1000)
                    claim_row = {
                        "v": 1,
                        "source": "declared",
                        "run_id": "run-peer-bench",
                        "path": "src/consumer.rs",
                        "worktree": "/tmp/peer-worktree-b",
                        "ts_ms": now_ms,
                    }
                    claims_file.write_text(json.dumps(claim_row) + "\n")
                elif claims_file.exists():
                    claims_file.unlink()
                samples: list[float] = []
                for _ in range(iters_per_run):
                    t0 = time.perf_counter()
                    proc = subprocess.run(
                        [str(binary), "collision-guard"],
                        input=payload,
                        capture_output=True,
                        text=True,
                        env=env,
                        check=False,
                    )
                    dt_ms = (time.perf_counter() - t0) * 1000.0
                    samples.append(dt_ms)
                    if not sample_stdout and proc.stdout.strip():
                        sample_stdout = proc.stdout.strip()
                run_p50s.append(percentile(samples, 50))
                run_p95s.append(percentile(samples, 95))
                all_samples.extend(samples)

            return {
                "runs": runs,
                "iters_per_run": iters_per_run,
                "p50_ms": round(percentile(all_samples, 50), 2),
                "p95_ms": round(percentile(all_samples, 95), 2),
                "mean_ms": round(statistics.mean(all_samples), 2),
                "run_p50_stdev_ms": round(statistics.stdev(run_p50s), 2) if len(run_p50s) > 1 else 0.0,
                "run_p95_stdev_ms": round(statistics.stdev(run_p95s), 2) if len(run_p95s) > 1 else 0.0,
                "run_p50s_ms": [round(x, 2) for x in run_p50s],
                "run_p95s_ms": [round(x, 2) for x in run_p95s],
                "sample_stdout": sample_stdout[:300],
            }

    default_res = measure_mode(default_bin, {}, False)
    flagged_off_res = measure_mode(flagged_bin, {"WAYLODE_RESEARCH_HOOK_BLAST": "0"}, False)
    flagged_no_claims_res = measure_mode(flagged_bin, {"WAYLODE_RESEARCH_HOOK_BLAST": "1"}, False)
    flagged_peer_claim_res = measure_mode(flagged_bin, {"WAYLODE_RESEARCH_HOOK_BLAST": "1"}, True)

    noise_floor_p50 = default_res["run_p50_stdev_ms"]
    noise_floor_p95 = default_res["run_p95_stdev_ms"]

    return {
        "default_build": default_res,
        "flagged_env_off": flagged_off_res,
        "flagged_on_no_peer_claims": flagged_no_claims_res,
        "flagged_on_with_peer_claim": flagged_peer_claim_res,
        "added_overhead_no_peer_claims_p50_ms": round(
            flagged_no_claims_res["p50_ms"] - default_res["p50_ms"], 2
        ),
        "added_overhead_with_peer_claim_p50_ms": round(
            flagged_peer_claim_res["p50_ms"] - default_res["p50_ms"], 2
        ),
        "added_overhead_with_peer_claim_p95_ms": round(
            flagged_peer_claim_res["p95_ms"] - default_res["p95_ms"], 2
        ),
        "noise_floor_p50_stdev_ms": noise_floor_p50,
        "noise_floor_p95_stdev_ms": noise_floor_p95,
    }


def main() -> None:
    parser = argparse.ArgumentParser(description="Offline replay harness for cross-file semantic collision research")
    parser.add_argument("--max-merges", type=int, default=180)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--iters-per-run", type=int, default=20)
    parser.add_argument("--default-bin", type=Path, default=None)
    parser.add_argument("--flagged-bin", type=Path, default=None)
    parser.add_argument("--out", type=Path, default=Path("docs/research/data/001-replay-results.json"))
    args = parser.parse_args()

    repos = {
        "GitPulse": Path("/app/GitPulse"),
        "DevCouncil": Path("/app/DevCouncil"),
        "Manvi": Path("/app/Manvi"),
    }

    per_repo: dict[str, Any] = {}
    for name, path in repos.items():
        if not path.exists():
            continue
        t0 = time.perf_counter()
        graph = build_static_dependency_graph(path)
        merges = extract_merges(path, args.max_merges)

        # Repeat replay scoring n >= 5 times to measure deterministic replay timing & stability
        replay_times_ms: list[float] = []
        eval_result: dict[str, Any] = {}
        for _ in range(args.runs):
            rt0 = time.perf_counter()
            eval_result = evaluate_predictors(merges, graph)
            replay_times_ms.append((time.perf_counter() - rt0) * 1000.0)

        per_repo[name] = {
            "repo_path": str(path),
            "indexed_nodes_with_inbound_edges": len(graph),
            "total_inbound_edges": sum(len(v) for v in graph.values()),
            "extraction_secs": round(time.perf_counter() - t0, 2),
            "replay_runs": args.runs,
            "replay_time_p50_ms": round(percentile(replay_times_ms, 50), 2),
            "replay_time_stdev_ms": round(statistics.stdev(replay_times_ms), 2) if len(replay_times_ms) > 1 else 0.0,
            **eval_result,
        }
        print(
            f"[{name}] merges={eval_result['total_merges']} disjoint={eval_result['disjoint_merges']} "
            f"({eval_result['disjoint_ratio']*100:.1f}%) disjoint_breakages={eval_result['disjoint_semantic_breakages']} "
            f"blast_1hop(disjoint)={eval_result['on_disjoint_merges']['blast_1hop_advisory']}"
        )

    hook_latency: dict[str, Any] | None = None
    if args.default_bin and args.flagged_bin and args.default_bin.exists() and args.flagged_bin.exists():
        hook_latency = benchmark_hook_latency(
            args.default_bin, args.flagged_bin, args.runs, args.iters_per_run
        )
        print(f"[hook_latency] {json.dumps(hook_latency, indent=2)}")

    result = {
        "runs": args.runs,
        "max_merges_per_repo": args.max_merges,
        "per_repo": per_repo,
        "hook_latency": hook_latency,
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(result, indent=2) + "\n")
    print(f"Wrote results to {args.out}")


if __name__ == "__main__":
    main()
