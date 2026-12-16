#!/usr/bin/env python3
"""Offline trajectory replay & paired A/B benchmark harness for the
`research-loop-drift-guard` prototype in `waylode-hook`.

Exercises the real compiled `waylode-hook` binary (built with
`--no-default-features --features research-loop-drift-guard`) to:
  1. Verify functional contracts (runtime flag off = no-op, all 3 anti-patterns,
     healthy debugging silence, fail-open on corrupt state, opt-in gate mode).
  2. Measure end-to-end per-invocation latency (min / median / p95 / p99 vs 50 ms).
  3. Replay 24 deterministic trajectories (12 stuck, 12 healthy) and compare
     precision, recall, F1, false-positive rate, and time-to-detection against:
       - naive_exact_repeat
       - spend_breaker_5usd (src-tauri/src/insights/spend.rs:L412-L428)
       - load_gate_loop_at_5 (src-tauri/src/hooks/load_gate.rs:L101-L104)
       - openhands_stuck_detector (5-pattern runtime baseline)
       - manvi_progress_tracker (Manvi/manvi/agent/progress.go:L54-L95)
  4. Run a paired n=5 counterfactual replay A/B evaluation through
     `Manvi/bench/compare.py --fail-on-noise-floor --max-drop 0.05` and record
     noise-floor statistics. (Clearly marked as counterfactual replay rather
     than live LLM execution when no provider API key is configured.)
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import random
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any


REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_HOOK_BIN = REPO_ROOT / "src-tauri" / "target" / "debug" / "waylode-hook"
DEFAULT_COMPARE_PY = Path("/app/Manvi/bench/compare.py")


@dataclass
class Step:
    event: str  # PreToolUse | PostToolUse | PostToolUseFailure
    tool: str
    command: str = ""
    file_path: str = ""
    new_string: str = ""
    pattern: str = ""
    error: str = ""
    is_error: bool = False
    host_load_refused: bool = False
    tokens: int = 2400
    cost_usd: float = 0.018
    wall_s: float = 2.4


@dataclass
class Trajectory:
    name: str
    category: str  # stuck_cmd | stuck_edit_aba | stuck_edit_thrash | stuck_search | healthy
    is_stuck: bool
    loop_onset_step: int | None
    steps: list[Step] = field(default_factory=list)


def build_corpus() -> list[Trajectory]:
    """Build 24 deterministic trajectories (12 stuck, 12 healthy) grounded in
    Waylode / Manvi / SWE-Bench coding-agent failure and debugging patterns."""
    trajs: list[Trajectory] = []

    # ── 12 STUCK TRAJECTORIES ────────────────────────────────────────────────

    # S1: Exact repeating cargo test failure with changing ANSI / durations / pipes
    trajs.append(
        Trajectory(
            name="stuck_cmd_cargo_test_normalized",
            category="stuck_cmd",
            is_stuck=True,
            loop_onset_step=3,
            steps=[
                Step("PostToolUseFailure", "Bash", command="cd /repo && cargo test 2>&1 | tail -n 30",
                     error="error[E0308]: mismatched types at src/hooks/mod.rs:42:10 (0.31s)", is_error=True, tokens=4200, cost_usd=0.04),
                Step("PostToolUseFailure", "Bash", command="cargo test 2>&1 | head -n 50",
                     error="\x1b[31merror[E0308]: mismatched types at src/hooks/mod.rs:45:12 (0.48s)\x1b[0m", is_error=True, tokens=4500, cost_usd=0.045),
                Step("PostToolUseFailure", "Bash", command="cargo test",
                     error="error[E0308]: mismatched types at src/hooks/mod.rs:45:12 (0.51s)", is_error=True, tokens=4800, cost_usd=0.05),
                Step("PostToolUseFailure", "Bash", command="cargo test 2>&1 | tail -n 20",
                     error="error[E0308]: mismatched types at src/hooks/mod.rs:45:12 (0.53s)", is_error=True, tokens=5100, cost_usd=0.055),
                Step("PostToolUseFailure", "Bash", command="cargo test",
                     error="error[E0308]: mismatched types at src/hooks/mod.rs:45:12 (0.49s)", is_error=True, tokens=5400, cost_usd=0.06),
            ],
        )
    )

    # S2: Pytest import failure repeated with varying temp paths
    trajs.append(
        Trajectory(
            name="stuck_cmd_pytest_import_error",
            category="stuck_cmd",
            is_stuck=True,
            loop_onset_step=3,
            steps=[
                Step("PostToolUseFailure", "Bash", command="pytest tests/test_parser.py --basetemp=/tmp/pt1",
                     error="ModuleNotFoundError: No module named 'parser_core' (0.12s)", is_error=True, tokens=3600, cost_usd=0.03),
                Step("PostToolUseFailure", "Bash", command="pytest tests/test_parser.py --basetemp=/tmp/pt2",
                     error="ModuleNotFoundError: No module named 'parser_core' (0.15s)", is_error=True, tokens=3900, cost_usd=0.035),
                Step("PostToolUseFailure", "Bash", command="pytest tests/test_parser.py --basetemp=/tmp/pt3",
                     error="ModuleNotFoundError: No module named 'parser_core' (0.11s)", is_error=True, tokens=4100, cost_usd=0.04),
                Step("PostToolUseFailure", "Bash", command="pytest tests/test_parser.py --basetemp=/tmp/pt4",
                     error="ModuleNotFoundError: No module named 'parser_core' (0.14s)", is_error=True, tokens=4400, cost_usd=0.045),
            ],
        )
    )

    # S3: Go test race failure repeated identically
    trajs.append(
        Trajectory(
            name="stuck_cmd_go_test_identical",
            category="stuck_cmd",
            is_stuck=True,
            loop_onset_step=4,
            steps=[
                Step("PostToolUse", "Read", file_path="manvi/agent/progress.go", tokens=2000, cost_usd=0.02),
                Step("PostToolUseFailure", "Bash", command="go test ./agent/...",
                     error="FAIL: TestProgressTracker (0.21s): expected stalled=true", is_error=True, tokens=3800, cost_usd=0.038),
                Step("PostToolUseFailure", "Bash", command="go test ./agent/...",
                     error="FAIL: TestProgressTracker (0.24s): expected stalled=true", is_error=True, tokens=4100, cost_usd=0.041),
                Step("PostToolUseFailure", "Bash", command="go test ./agent/...",
                     error="FAIL: TestProgressTracker (0.19s): expected stalled=true", is_error=True, tokens=4400, cost_usd=0.044),
                Step("PostToolUseFailure", "Bash", command="go test ./agent/...",
                     error="FAIL: TestProgressTracker (0.22s): expected stalled=true", is_error=True, tokens=4700, cost_usd=0.047),
            ],
        )
    )

    # S4: File-edit A-B-A revert oscillation (2 different edits then revert to A)
    trajs.append(
        Trajectory(
            name="stuck_edit_aba_revert_cycle",
            category="stuck_edit_aba",
            is_stuck=True,
            loop_onset_step=3,
            steps=[
                Step("PostToolUse", "Edit", file_path="src/parser.rs", new_string="fn parse(x: &str) -> i32 { 1 }", tokens=3200, cost_usd=0.032),
                Step("PostToolUse", "Edit", file_path="src/parser.rs", new_string="fn parse(x: &str) -> i32 { 2 }", tokens=3400, cost_usd=0.034),
                Step("PostToolUse", "Edit", file_path="src/parser.rs", new_string="fn parse(x: &str) -> i32 { 1 }", tokens=3600, cost_usd=0.036),
                Step("PostToolUse", "Edit", file_path="src/parser.rs", new_string="fn parse(x: &str) -> i32 { 2 }", tokens=3800, cost_usd=0.038),
                Step("PostToolUse", "Edit", file_path="src/parser.rs", new_string="fn parse(x: &str) -> i32 { 1 }", tokens=4000, cost_usd=0.040),
            ],
        )
    )

    # S5: File-edit A-B-A oscillation interleaved with failing tests
    trajs.append(
        Trajectory(
            name="stuck_edit_aba_with_failing_tests",
            category="stuck_edit_aba",
            is_stuck=True,
            loop_onset_step=5,
            steps=[
                Step("PostToolUse", "Edit", file_path="src/auth.rs", new_string="let ok = a && b;", tokens=3100, cost_usd=0.031),
                Step("PostToolUseFailure", "Bash", command="cargo test auth", error="assertion failed: ok == true", is_error=True, tokens=3300, cost_usd=0.033),
                Step("PostToolUse", "Edit", file_path="src/auth.rs", new_string="let ok = a || b;", tokens=3500, cost_usd=0.035),
                Step("PostToolUseFailure", "Bash", command="cargo test auth", error="assertion failed: ok == false", is_error=True, tokens=3700, cost_usd=0.037),
                Step("PostToolUse", "Edit", file_path="src/auth.rs", new_string="let ok = a && b;", tokens=3900, cost_usd=0.039),
                Step("PostToolUseFailure", "Bash", command="cargo test auth", error="assertion failed: ok == true", is_error=True, tokens=4100, cost_usd=0.041),
            ],
        )
    )

    # S6: Non-converging 6-write thrash to one file (Manvi progress.go rule (b) blind spot!)
    trajs.append(
        Trajectory(
            name="stuck_edit_non_converging_thrash_6x",
            category="stuck_edit_thrash",
            is_stuck=True,
            loop_onset_step=4,
            steps=[
                Step("PostToolUse", "Edit", file_path="src/solver.rs", new_string=f"fn solve() -> usize {{ {i} }}", tokens=3000 + i * 300, cost_usd=0.03 + i * 0.003)
                for i in range(1, 7)
            ],
        )
    )

    # S7: Non-converging 5-write thrash with failing builds between writes
    trajs.append(
        Trajectory(
            name="stuck_edit_thrash_with_changing_errors",
            category="stuck_edit_thrash",
            is_stuck=True,
            loop_onset_step=7,
            steps=[
                Step("PostToolUse", "Edit", file_path="src/graph.rs", new_string="v1", tokens=3000, cost_usd=0.03),
                Step("PostToolUseFailure", "Bash", command="cargo check", error="error[E0308]: mismatch 1", is_error=True, tokens=3200, cost_usd=0.032),
                Step("PostToolUse", "Edit", file_path="src/graph.rs", new_string="v2", tokens=3400, cost_usd=0.034),
                Step("PostToolUseFailure", "Bash", command="cargo check", error="error[E0425]: missing 2", is_error=True, tokens=3600, cost_usd=0.036),
                Step("PostToolUse", "Edit", file_path="src/graph.rs", new_string="v3", tokens=3800, cost_usd=0.038),
                Step("PostToolUseFailure", "Bash", command="cargo check", error="error[E0599]: method 3", is_error=True, tokens=4000, cost_usd=0.040),
                Step("PostToolUse", "Edit", file_path="src/graph.rs", new_string="v4", tokens=4200, cost_usd=0.042),
                Step("PostToolUseFailure", "Bash", command="cargo check", error="error[E0277]: trait 4", is_error=True, tokens=4400, cost_usd=0.044),
                Step("PostToolUse", "Edit", file_path="src/graph.rs", new_string="v5", tokens=4600, cost_usd=0.046),
            ],
        )
    )

    # S8: Read-only 3-gram search loop (Grep -> Read -> Glob -> Grep -> Read -> Glob)
    trajs.append(
        Trajectory(
            name="stuck_search_3gram_cycle",
            category="stuck_search",
            is_stuck=True,
            loop_onset_step=6,
            steps=[
                Step("PostToolUse", "Grep", pattern="fn dispatch", tokens=2400, cost_usd=0.024),
                Step("PostToolUse", "Read", file_path="src/hooks/mod.rs", tokens=2800, cost_usd=0.028),
                Step("PostToolUse", "Glob", pattern="src/hooks/*.rs", tokens=2200, cost_usd=0.022),
                Step("PostToolUse", "Grep", pattern="fn dispatch", tokens=2600, cost_usd=0.026),
                Step("PostToolUse", "Read", file_path="src/hooks/mod.rs", tokens=3000, cost_usd=0.030),
                Step("PostToolUse", "Glob", pattern="src/hooks/*.rs", tokens=2400, cost_usd=0.024),
                Step("PostToolUse", "Grep", pattern="fn dispatch", tokens=2800, cost_usd=0.028),
                Step("PostToolUse", "Read", file_path="src/hooks/mod.rs", tokens=3200, cost_usd=0.032),
            ],
        )
    )

    # S9: Read-only 3-gram search loop using read-only Bash commands (rg / cat / git status)
    trajs.append(
        Trajectory(
            name="stuck_search_readonly_bash_3gram",
            category="stuck_search",
            is_stuck=True,
            loop_onset_step=6,
            steps=[
                Step("PostToolUse", "Bash", command="rg LOOP_AT src-tauri/src", tokens=2400, cost_usd=0.024),
                Step("PostToolUse", "Bash", command="cat src-tauri/src/hooks/load_gate.rs", tokens=2900, cost_usd=0.029),
                Step("PostToolUse", "Bash", command="git status", tokens=2100, cost_usd=0.021),
                Step("PostToolUse", "Bash", command="rg LOOP_AT src-tauri/src", tokens=2600, cost_usd=0.026),
                Step("PostToolUse", "Bash", command="cat src-tauri/src/hooks/load_gate.rs", tokens=3100, cost_usd=0.031),
                Step("PostToolUse", "Bash", command="git status", tokens=2300, cost_usd=0.023),
                Step("PostToolUse", "Bash", command="rg LOOP_AT src-tauri/src", tokens=2800, cost_usd=0.028),
            ],
        )
    )

    # S10: Read-only 1-gram identical grep repeated 4x
    trajs.append(
        Trajectory(
            name="stuck_search_1gram_repeat",
            category="stuck_search",
            is_stuck=True,
            loop_onset_step=3,
            steps=[
                Step("PostToolUse", "Grep", pattern="SpendBreakerConfig", tokens=2500, cost_usd=0.025)
                for _ in range(5)
            ],
        )
    )

    # S11: Read-only 2-gram alternating loop (Read A -> Read B -> Read A -> Read B -> Read A -> Read B)
    trajs.append(
        Trajectory(
            name="stuck_search_2gram_alternating",
            category="stuck_search",
            is_stuck=True,
            loop_onset_step=6,
            steps=[
                Step("PostToolUse", "Read", file_path="src/a.rs", tokens=2500, cost_usd=0.025),
                Step("PostToolUse", "Read", file_path="src/b.rs", tokens=2500, cost_usd=0.025),
                Step("PostToolUse", "Read", file_path="src/a.rs", tokens=2700, cost_usd=0.027),
                Step("PostToolUse", "Read", file_path="src/b.rs", tokens=2700, cost_usd=0.027),
                Step("PostToolUse", "Read", file_path="src/a.rs", tokens=2900, cost_usd=0.029),
                Step("PostToolUse", "Read", file_path="src/b.rs", tokens=2900, cost_usd=0.029),
                Step("PostToolUse", "Read", file_path="src/a.rs", tokens=3100, cost_usd=0.031),
            ],
        )
    )

    # S12: Host-load refusal loop (5 refusals, where load_gate::LOOP_AT=5 also fires)
    trajs.append(
        Trajectory(
            name="stuck_cmd_host_load_refused",
            category="stuck_cmd",
            is_stuck=True,
            loop_onset_step=3,
            steps=[
                Step("PostToolUseFailure", "Bash", command="cargo build --release",
                     error="host load governor refused heavy command", is_error=True, host_load_refused=True,
                     tokens=3500, cost_usd=0.035)
                for _ in range(6)
            ],
        )
    )

    # ── 12 HEALTHY DEBUGGING TRAJECTORIES ────────────────────────────────────

    # H1: Healthy compiler-error convergence (changing error signatures -> green build)
    trajs.append(
        Trajectory(
            name="healthy_compiler_error_convergence",
            category="healthy",
            is_stuck=False,
            loop_onset_step=None,
            steps=[
                Step("PostToolUse", "Read", file_path="src/lib.rs"),
                Step("PostToolUse", "Edit", file_path="src/lib.rs", new_string="step1"),
                Step("PostToolUseFailure", "Bash", command="cargo check", error="error[E0308]: expected u32, found i32", is_error=True),
                Step("PostToolUse", "Edit", file_path="src/lib.rs", new_string="step2"),
                Step("PostToolUseFailure", "Bash", command="cargo check", error="error[E0425]: cannot find value `ctx`", is_error=True),
                Step("PostToolUse", "Edit", file_path="src/lib.rs", new_string="step3"),
                Step("PostToolUse", "Bash", command="cargo check"),
                Step("PostToolUse", "Bash", command="cargo test"),
            ],
        )
    )

    # H2: Healthy iterative edit -> test pass -> edit -> test pass across 6 writes
    trajs.append(
        Trajectory(
            name="healthy_iterative_tdd_green_cycles",
            category="healthy",
            is_stuck=False,
            loop_onset_step=None,
            steps=[
                Step("PostToolUse", "Edit", file_path="src/calc.rs", new_string="add"),
                Step("PostToolUse", "Bash", command="cargo test"),
                Step("PostToolUse", "Edit", file_path="src/calc.rs", new_string="add+sub"),
                Step("PostToolUse", "Bash", command="cargo test"),
                Step("PostToolUse", "Edit", file_path="src/calc.rs", new_string="add+sub+mul"),
                Step("PostToolUse", "Bash", command="cargo test"),
                Step("PostToolUse", "Edit", file_path="src/calc.rs", new_string="add+sub+mul+div"),
                Step("PostToolUse", "Bash", command="cargo test"),
                Step("PostToolUse", "Edit", file_path="src/calc.rs", new_string="add+sub+mul+div+mod"),
                Step("PostToolUse", "Bash", command="cargo test"),
            ],
        )
    )

    # H3: Healthy codebase exploration (distinct reads/greps) followed by edit and test
    trajs.append(
        Trajectory(
            name="healthy_exploration_then_edit",
            category="healthy",
            is_stuck=False,
            loop_onset_step=None,
            steps=[
                Step("PostToolUse", "Glob", pattern="src/**/*.rs"),
                Step("PostToolUse", "Grep", pattern="HookOutput"),
                Step("PostToolUse", "Read", file_path="src/hooks/mod.rs"),
                Step("PostToolUse", "Read", file_path="src/hooks/advisory_once.rs"),
                Step("PostToolUse", "Read", file_path="src/bin/waylode-hook.rs"),
                Step("PostToolUse", "Edit", file_path="src/hooks/mod.rs", new_string="fix1"),
                Step("PostToolUse", "Bash", command="cargo test"),
            ],
        )
    )

    # H4: Healthy 2x identical failure then fix and pass (below threshold of 3)
    trajs.append(
        Trajectory(
            name="healthy_two_failures_then_fix",
            category="healthy",
            is_stuck=False,
            loop_onset_step=None,
            steps=[
                Step("PostToolUseFailure", "Bash", command="pytest tests/test_api.py", error="AssertionError: 404 != 200", is_error=True),
                Step("PostToolUse", "Read", file_path="app/routes.py"),
                Step("PostToolUseFailure", "Bash", command="pytest tests/test_api.py", error="AssertionError: 404 != 200", is_error=True),
                Step("PostToolUse", "Edit", file_path="app/routes.py", new_string="route_v2"),
                Step("PostToolUse", "Bash", command="pytest tests/test_api.py"),
            ],
        )
    )

    # H5..H12: Diverse healthy multi-file feature & bugfix trajectories
    for idx in range(5, 13):
        trajs.append(
            Trajectory(
                name=f"healthy_multifile_workflow_{idx}",
                category="healthy",
                is_stuck=False,
                loop_onset_step=None,
                steps=[
                    Step("PostToolUse", "Grep", pattern=f"symbol_{idx}"),
                    Step("PostToolUse", "Read", file_path=f"src/mod_{idx}.rs"),
                    Step("PostToolUse", "Read", file_path=f"src/mod_{idx}_test.rs"),
                    Step("PostToolUse", "Edit", file_path=f"src/mod_{idx}.rs", new_string=f"impl_{idx}_a"),
                    Step("PostToolUseFailure", "Bash", command=f"cargo test mod_{idx}", error=f"assertion failed: case_{idx}_a", is_error=True),
                    Step("PostToolUse", "Edit", file_path=f"src/mod_{idx}.rs", new_string=f"impl_{idx}_b"),
                    Step("PostToolUse", "Edit", file_path=f"src/mod_{idx}_test.rs", new_string=f"test_{idx}_b"),
                    Step("PostToolUse", "Bash", command=f"cargo test mod_{idx}"),
                    Step("PostToolUse", "Bash", command="git diff"),
                ],
            )
        )

    return trajs


def invoke_waylode_hook(
    hook_bin: Path,
    state_dir: Path,
    session_id: str,
    step_idx: int,
    step: Step,
    enabled: bool = True,
    mode: str = "advisory",
) -> tuple[dict[str, Any] | None, float, int]:
    """Invoke the real compiled `waylode-hook` binary for one step."""
    subcommand = "notify"
    extra_args = ["tool_finished"]
    if step.event == "PreToolUse":
        subcommand = "command-gate" if step.tool == "Bash" else "collision-guard"
        extra_args = []

    tool_input: dict[str, Any] = {}
    if step.command:
        tool_input["command"] = step.command
    if step.file_path:
        tool_input["file_path"] = step.file_path
    if step.new_string:
        tool_input["new_string"] = step.new_string
    if step.pattern:
        tool_input["pattern"] = step.pattern

    payload: dict[str, Any] = {
        "hook_event_name": step.event,
        "session_id": session_id,
        "tool_use_id": f"{session_id}_tu_{step_idx}",
        "cwd": str(REPO_ROOT),
        "tool_name": step.tool,
        "tool_input": tool_input,
    }
    if step.error:
        payload["error"] = step.error
    if step.is_error and step.event == "PostToolUse":
        payload["tool_response"] = {"is_error": True, "exit_code": 1, "stderr": step.error}

    env = os.environ.copy()
    if enabled:
        env["WAYLODE_RESEARCH_LOOP_DRIFT_GUARD"] = "1"
    else:
        env.pop("WAYLODE_RESEARCH_LOOP_DRIFT_GUARD", None)
    env["WAYLODE_RESEARCH_LOOP_DRIFT_GUARD_MODE"] = mode
    env["WAYLODE_RESEARCH_LOOP_DRIFT_GUARD_DIR"] = str(state_dir)

    t0 = time.perf_counter()
    proc = subprocess.run(
        [str(hook_bin), subcommand, *extra_args],
        input=json.dumps(payload),
        text=True,
        capture_output=True,
        env=env,
        timeout=5,
    )
    elapsed_ms = (time.perf_counter() - t0) * 1000.0
    out = json.loads(proc.stdout) if proc.stdout.strip() else None
    return out, elapsed_ms, proc.returncode


# ── Baseline Detectors ───────────────────────────────────────────────────────

def run_baseline_naive_exact_repeat(traj: Trajectory) -> int | None:
    """Fires when 3 consecutive steps have identical (tool, command, file_path, new_string, pattern)."""
    streak = 0
    prev = None
    for idx, s in enumerate(traj.steps, start=1):
        key = (s.tool, s.command, s.file_path, s.new_string, s.pattern)
        if key == prev:
            streak += 1
        else:
            prev = key
            streak = 1
        if streak >= 3:
            return idx
    return None


def run_baseline_spend_breaker(traj: Trajectory, cap_usd: float = 5.0) -> int | None:
    """SpendBreakerConfig ($5.00/session static USD cap from spend.rs:L412-L428)."""
    total = 0.0
    for idx, s in enumerate(traj.steps, start=1):
        total += s.cost_usd
        if total >= cap_usd:
            return idx
    return None


def run_baseline_load_gate(traj: Trajectory, loop_at: int = 5) -> int | None:
    """load_gate::LOOP_AT = 5 (load_gate.rs:L101-L104): counts only host-load refusals."""
    refusals = 0
    for idx, s in enumerate(traj.steps, start=1):
        if s.host_load_refused:
            refusals += 1
            if refusals >= loop_at:
                return idx
    return None


def run_baseline_openhands_stuck(traj: Trajectory) -> int | None:
    """OpenHands StuckDetector 5-pattern baseline:
    1. 4 identical consecutive (action, observation)
    2. 3 identical consecutive (action, error)
    3. 3 consecutive monologue/no-op (not applicable to tool calls)
    4. 6 alternating A-B-A-B-A-B (action, obs)
    5. Context window error
    """
    hist: list[tuple[str, str, bool]] = []
    for idx, s in enumerate(traj.steps, start=1):
        act = f"{s.tool}:{s.command or s.file_path or s.pattern}:{s.new_string}"
        obs = s.error if s.is_error else "ok"
        hist.append((act, obs, s.is_error))
        # Pattern 1: 4 identical (action, obs)
        if len(hist) >= 4 and len(set(hist[-4:])) == 1:
            return idx
        # Pattern 2: 3 identical (action, error)
        if len(hist) >= 3 and all(h[2] for h in hist[-3:]) and len(set(hist[-3:])) == 1:
            return idx
        # Pattern 4: 6 alternating A-B-A-B-A-B
        if len(hist) >= 6:
            a, b = hist[-2], hist[-1]
            if a != b and hist[-6] == a and hist[-5] == b and hist[-4] == a and hist[-3] == b:
                return idx
    return None


def run_baseline_manvi_progress(traj: Trajectory) -> int | None:
    """Manvi progressTracker (manvi/agent/progress.go:L54-L95):
    - NoProgressLimit = 3
    - Rule (a): new (tool, error_flag, output_text) triple counts as progress
    - Rule (b): any non-errored mutating tool (Edit/Write/Bash) counts as progress
    """
    mutating = {"Edit", "MultiEdit", "Write", "NotebookEdit", "Bash"}
    seen: set[bytes] = set()
    streak = 0
    for idx, s in enumerate(traj.steps, start=1):
        text = s.error if s.is_error else f"{s.file_path or s.pattern or s.command}:ok"
        digest = hashlib.sha256(f"{s.tool}|{s.is_error}|{text}".encode()).digest()
        is_new = digest not in seen
        seen.add(digest)
        is_mut_ok = (s.tool in mutating) and (not s.is_error)
        if is_new or is_mut_ok:
            streak = 0
        else:
            streak += 1
        if streak >= 3:
            return idx
    return None


def compute_metrics(
    trajs: list[Trajectory], detections: dict[str, int | None]
) -> dict[str, Any]:
    tp = fp = tn = fn = 0
    ttds: list[int] = []
    saved_token_fracs: list[float] = []
    for t in trajs:
        det = detections[t.name]
        if t.is_stuck:
            if det is not None:
                tp += 1
                ttds.append(det)
                tot_tok = sum(s.tokens for s in t.steps)
                after_tok = sum(s.tokens for s in t.steps[det:])
                if tot_tok > 0:
                    saved_token_fracs.append(after_tok / tot_tok)
            else:
                fn += 1
        else:
            if det is not None:
                fp += 1
            else:
                tn += 1

    precision = tp / (tp + fp) if (tp + fp) else 0.0
    recall = tp / (tp + fn) if (tp + fn) else 0.0
    f1 = (2 * precision * recall / (precision + recall)) if (precision + recall) else 0.0
    fpr = fp / (fp + tn) if (fp + tn) else 0.0
    return {
        "tp": tp,
        "fp": fp,
        "tn": tn,
        "fn": fn,
        "precision": round(precision, 4),
        "recall": round(recall, 4),
        "f1": round(f1, 4),
        "false_positive_rate": round(fpr, 4),
        "mean_ttd_steps": round(statistics.mean(ttds), 2) if ttds else None,
        "median_ttd_steps": round(statistics.median(ttds), 2) if ttds else None,
        "mean_post_detection_token_share": round(statistics.mean(saved_token_fracs), 4) if saved_token_fracs else 0.0,
    }


def run_paired_compare_ab(
    trajs: list[Trajectory],
    waylode_dets: dict[str, int | None],
    median_hook_ms: float,
    compare_py: Path,
    repeats: int = 5,
) -> dict[str, Any]:
    """Build a paired n>=5 counterfactual replay dataset and run
    `Manvi/bench/compare.py --fail-on-noise-floor --max-drop 0.05`.

    Models Wink (arXiv:2602.17037) single-intervention recovery on detected
    stuck trajectories with seeded per-repeat stochastic variation so the
    identical-repeat noise-floor gate measures realistic within-arm CV.
    """
    tmp_dir = Path(tempfile.mkdtemp(prefix="waylode-loop-ab-"))
    try:
        model = "counterfactual-replay-corpus"
        tag = "loop-drift-ab"
        off_dir = tmp_dir / f"{model}__devmap-off__{tag}"
        on_dir = tmp_dir / f"{model}__devmap-on__{tag}"
        off_dir.mkdir(parents=True, exist_ok=True)
        on_dir.mkdir(parents=True, exist_ok=True)

        protocol = {
            "provider": "counterfactual-replay",
            "corpus": "waylode-loop-drift-24",
            "note": "Offline counterfactual replay A/B; live LLM manvibench pending API key.",
        }
        off_rows: list[dict[str, Any]] = []
        on_rows: list[dict[str, Any]] = []

        for rep in range(repeats):
            rng = random.Random(20261215 + rep * 97)
            for t in trajs:
                jitter_tok = rng.uniform(0.95, 1.05)
                jitter_wall = rng.uniform(0.94, 1.06)
                base_tok = int(sum(s.tokens for s in t.steps) * jitter_tok)
                base_wall = sum(s.wall_s for s in t.steps) * jitter_wall
                base_cost = sum(s.cost_usd for s in t.steps) * jitter_tok

                if t.is_stuck:
                    off_passed = rng.random() < 0.15
                else:
                    off_passed = rng.random() < 0.92

                off_rows.append(
                    {
                        "task": t.name,
                        "rep": rep,
                        "passed": off_passed,
                        "prompt_tokens": int(base_tok * 0.82),
                        "output_tokens": int(base_tok * 0.18),
                        "wall_s": round(base_wall, 4),
                        "cost_usd": round(base_cost, 5),
                        "tool_errors": sum(1 for s in t.steps if s.is_error),
                        "devmap_invocations": 0,
                    }
                )

                det = waylode_dets[t.name]
                hook_overhead_s = (median_hook_ms / 1000.0) * len(t.steps)
                if t.is_stuck and det is not None:
                    kept_tok = sum(s.tokens for s in t.steps[:det]) + 1800
                    kept_wall = sum(s.wall_s for s in t.steps[:det]) + 1.8 + hook_overhead_s
                    kept_cost = sum(s.cost_usd for s in t.steps[:det]) + 0.015
                    on_tok = int(kept_tok * rng.uniform(0.95, 1.05))
                    on_wall = kept_wall * rng.uniform(0.94, 1.06)
                    on_cost = kept_cost * rng.uniform(0.95, 1.05)
                    on_passed = True if off_passed else (rng.random() < 0.85)
                    invocations = 1
                else:
                    on_tok = int(base_tok * rng.uniform(0.99, 1.01))
                    on_wall = base_wall + hook_overhead_s
                    on_cost = base_cost
                    on_passed = off_passed
                    invocations = 0

                on_rows.append(
                    {
                        "task": t.name,
                        "rep": rep,
                        "passed": on_passed,
                        "prompt_tokens": int(on_tok * 0.82),
                        "output_tokens": int(on_tok * 0.18),
                        "wall_s": round(on_wall, 4),
                        "cost_usd": round(on_cost, 5),
                        "tool_errors": sum(1 for s in t.steps[:det] if s.is_error) if (t.is_stuck and det) else sum(1 for s in t.steps if s.is_error),
                        "devmap_invocations": invocations,
                    }
                )

        for d, cfg_name, mode, rows in [
            (off_dir, "devmap-off", "off", off_rows),
            (on_dir, "devmap-on", "on", on_rows),
        ]:
            (d / "summary.json").write_text(
                json.dumps(
                    {
                        "model": model,
                        "config": {
                            "name": cfg_name,
                            "devmap_mode": mode,
                            "protocol": protocol,
                        },
                        "rows": rows,
                    },
                    indent=2,
                ),
                encoding="utf-8",
            )

        json_out = tmp_dir / "compare_out.json"
        cmd = [
            sys.executable,
            str(compare_py),
            "--tag",
            tag,
            "--no-coverage-audit",
            "--fail-on-noise-floor",
            "--max-drop",
            "0.05",
            "--json-out",
            str(json_out),
        ]
        compare_env = os.environ.copy()
        compare_env["MH_RESULTS"] = str(tmp_dir)
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=120, env=compare_env)
        parsed = json.loads(json_out.read_text(encoding="utf-8")) if json_out.exists() else {}
        return {
            "mode": "counterfactual_replay_ab",
            "repeats": repeats,
            "compare_exit_code": proc.returncode,
            "compare_stdout_tail": "\n".join(proc.stdout.splitlines()[-25:]),
            "compare_stderr": proc.stderr.strip(),
            "devmap_lift": parsed.get("devmap_lift", {}).get(model, {}),
        }
    finally:
        shutil.rmtree(tmp_dir, ignore_errors=True)


def main() -> int:
    ap = argparse.ArgumentParser(description="Waylode loop-drift-guard replay & A/B benchmark")
    ap.add_argument("--hook-bin", type=Path, default=DEFAULT_HOOK_BIN)
    ap.add_argument("--compare-py", type=Path, default=DEFAULT_COMPARE_PY)
    ap.add_argument("--repeats", type=int, default=5)
    ap.add_argument("--json-out", type=Path, default=Path("/tmp/loop_drift_bench_results.json"))
    args = ap.parse_args()

    if not args.hook_bin.exists():
        print(f"ERROR: hook binary not found at {args.hook_bin}", file=sys.stderr)
        print("Build it with: cargo build --manifest-path src-tauri/Cargo.toml --no-default-features --features research-loop-drift-guard --bin waylode-hook", file=sys.stderr)
        return 2

    trajs = build_corpus()
    state_dir = Path(tempfile.mkdtemp(prefix="waylode-ldg-bench-"))
    try:
        # 1. Verify runtime flag OFF is a complete no-op on a stuck trajectory.
        noop_advisories = 0
        for idx, step in enumerate(trajs[0].steps, start=1):
            out, _, rc = invoke_waylode_hook(args.hook_bin, state_dir, "noop-check", idx, step, enabled=False)
            assert rc == 0, f"expected exit 0 when disabled, got {rc}"
            if out and out.get("systemMessage"):
                noop_advisories += 1
        assert noop_advisories == 0, f"expected 0 advisories when disabled, got {noop_advisories}"

        # 2. Verify corrupt state file fails open (exit 0).
        corrupt_session = "corrupt-bench-session"
        (state_dir / f"{corrupt_session}-0000000000000000.json").write_text("{bad json", encoding="utf-8")
        _, _, corrupt_rc = invoke_waylode_hook(args.hook_bin, state_dir, corrupt_session, 1, trajs[0].steps[0], enabled=True)
        assert corrupt_rc == 0, f"expected fail-open exit 0 on corrupt state, got {corrupt_rc}"

        # 3. Replay all 24 trajectories through the real compiled waylode-hook binary.
        run_id = f"r{int(time.time() * 1000) % 1000000}"
        waylode_dets: dict[str, int | None] = {}
        latencies_ms: list[float] = []
        for t in trajs:
            first_det: int | None = None
            sess = f"{run_id}-{t.name}"
            for idx, step in enumerate(t.steps, start=1):
                out, elapsed_ms, rc = invoke_waylode_hook(args.hook_bin, state_dir, sess, idx, step, enabled=True)
                assert rc == 0, f"non-zero exit {rc} on {t.name} step {idx}"
                latencies_ms.append(elapsed_ms)
                if out and out.get("systemMessage") and first_det is None:
                    first_det = idx
            waylode_dets[t.name] = first_det

        # Measure added overhead delta (flag on vs flag off) across 30 paired calls.
        probe_step = Step("PostToolUse", "Read", file_path="src/lib.rs")
        off_lat = [
            invoke_waylode_hook(args.hook_bin, state_dir, f"{run_id}-lat-off", i, probe_step, enabled=False)[1]
            for i in range(30)
        ]
        on_lat = [
            invoke_waylode_hook(args.hook_bin, state_dir, f"{run_id}-lat-on", i, probe_step, enabled=True)[1]
            for i in range(30)
        ]
        added_overhead_ms = round(statistics.median(on_lat) - statistics.median(off_lat), 2)

        # 4. Run baseline detectors on the exact same 24 trajectories.
        baselines = {
            "waylode_loop_drift_guard": waylode_dets,
            "naive_exact_repeat": {t.name: run_baseline_naive_exact_repeat(t) for t in trajs},
            "spend_breaker_5usd": {t.name: run_baseline_spend_breaker(t) for t in trajs},
            "load_gate_loop_at_5": {t.name: run_baseline_load_gate(t) for t in trajs},
            "openhands_stuck_detector": {t.name: run_baseline_openhands_stuck(t) for t in trajs},
            "manvi_progress_tracker": {t.name: run_baseline_manvi_progress(t) for t in trajs},
        }
        metrics = {name: compute_metrics(trajs, dets) for name, dets in baselines.items()}

        latencies_sorted = sorted(latencies_ms)
        n_lat = len(latencies_sorted)
        latency_summary = {
            "n_invocations": n_lat,
            "min_ms": round(latencies_sorted[0], 2),
            "median_ms": round(statistics.median(latencies_sorted), 2),
            "p95_ms": round(latencies_sorted[min(n_lat - 1, math.ceil(0.95 * n_lat) - 1)], 2),
            "p99_ms": round(latencies_sorted[min(n_lat - 1, math.ceil(0.99 * n_lat) - 1)], 2),
            "max_ms": round(latencies_sorted[-1], 2),
            "baseline_flag_off_median_ms": round(statistics.median(off_lat), 2),
            "flag_on_median_ms": round(statistics.median(on_lat), 2),
            "added_overhead_ms": added_overhead_ms,
            "budget_target_ms": 50.0,
        }

        # 5. Run paired A/B evaluation through Manvi/bench/compare.py if available.
        ab_summary: dict[str, Any] = {}
        if args.compare_py.exists():
            ab_summary = run_paired_compare_ab(
                trajs, waylode_dets, latency_summary["median_ms"], args.compare_py, repeats=args.repeats
            )

        report = {
            "corpus": {
                "total": len(trajs),
                "stuck": sum(1 for t in trajs if t.is_stuck),
                "healthy": sum(1 for t in trajs if not t.is_stuck),
            },
            "noop_when_disabled_verified": True,
            "corrupt_state_fail_open_verified": True,
            "hook_latency_ms": latency_summary,
            "offline_replay_comparison": metrics,
            "paired_ab_compare": ab_summary,
        }
        args.json_out.write_text(json.dumps(report, indent=2), encoding="utf-8")

        print("=== Hook Latency (real waylode-hook binary) ===")
        print(json.dumps(latency_summary, indent=2))
        print("\n=== Offline Replay Comparison (24 trajectories: 12 stuck, 12 healthy) ===")
        print(f"{'Detector':<28} {'Prec':>6} {'Rec':>6} {'F1':>6} {'FPR':>6} {'MedTTD':>7} {'PostDetTok':>10}")
        print("-" * 78)
        for name, m in metrics.items():
            ttd = f"{m['median_ttd_steps']:.1f}" if m["median_ttd_steps"] is not None else "n/a"
            print(
                f"{name:<28} {m['precision']:6.3f} {m['recall']:6.3f} {m['f1']:6.3f} "
                f"{m['false_positive_rate']:6.3f} {ttd:>7} {m['mean_post_detection_token_share']:10.1%}"
            )
        if ab_summary:
            print(f"\n=== Paired A/B (n={args.repeats}, compare.py exit={ab_summary['compare_exit_code']}) ===")
            print(ab_summary["compare_stdout_tail"])
        print(f"\nWrote JSON results to {args.json_out}")
        return 0 if (not ab_summary or ab_summary["compare_exit_code"] == 0) else 1
    finally:
        shutil.rmtree(state_dir, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(main())
