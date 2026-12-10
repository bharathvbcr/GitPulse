//! Compact, self-contained fixtures for `devmap-accuracy-smoke`.
//!
//! Each fixture tests extraction, high-confidence call resolution, forbidden-edge
//! precision (no cross-file wrong-namesake bind), and dead-code liveness without
//! any external files, git checkouts, or heavy workspace dev-dependencies.

/// One compact language fixture with expected live edges, forbidden edges,
/// and expected dead/live symbols.
#[derive(Debug, Clone, Copy)]
pub struct SmokeFixture {
    pub language: &'static str,
    pub files: &'static [(&'static str, &'static str)],
    /// `(caller_suffix, callee_suffix)` pairs that MUST resolve to a use edge.
    pub expected_edges: &'static [(&'static str, &'static str)],
    /// `(caller_suffix, callee_suffix)` pairs that MUST NOT resolve at HIGH confidence.
    pub forbidden_edges: &'static [(&'static str, &'static str)],
    /// Symbol qualified-name suffixes that MUST be flagged in the confident dead branch.
    pub expected_dead: &'static [&'static str],
    /// Symbol qualified-name suffixes that MUST NOT be flagged in the confident dead branch.
    pub expected_live: &'static [&'static str],
}

pub const SMOKE_FIXTURES: &[SmokeFixture] = &[
    SmokeFixture {
        language: "rust",
        files: &[
            (
                "src/lib.rs",
                r#"
mod util;

fn unused_internal() -> i32 {
    99
}

pub fn entry() -> i32 {
    util::compute(21)
}
"#,
            ),
            (
                "src/util.rs",
                r#"
pub fn compute(x: i32) -> i32 {
    double(x)
}

fn double(x: i32) -> i32 {
    x * 2
}
"#,
            ),
        ],
        expected_edges: &[
            ("src/lib.rs::entry", "src/util.rs::compute"),
            ("src/util.rs::compute", "src/util.rs::double"),
        ],
        forbidden_edges: &[("src/lib.rs::entry", "src/lib.rs::unused_internal")],
        expected_dead: &["src/lib.rs::unused_internal"],
        expected_live: &["src/util.rs::compute", "src/util.rs::double"],
    },
    SmokeFixture {
        language: "go",
        files: &[(
            "main.go",
            r#"package main

func helper(v int) int {
	return v + 1
}

func deadHelper() int {
	return 0
}

func main() {
	_ = helper(41)
}
"#,
        )],
        expected_edges: &[("main.go::main", "main.go::helper")],
        forbidden_edges: &[("main.go::main", "main.go::deadHelper")],
        expected_dead: &["main.go::deadHelper"],
        expected_live: &["main.go::helper"],
    },
    SmokeFixture {
        language: "typescript",
        files: &[
            (
                "src/math.ts",
                r#"
export function add(a: number, b: number): number {
  return a + b;
}

function deadLocal(): number {
  return 0;
}
"#,
            ),
            (
                "src/app.ts",
                r#"
import { add } from "./math";

export function run(): number {
  return add(1, 2);
}
"#,
            ),
        ],
        expected_edges: &[("src/app.ts::run", "src/math.ts::add")],
        forbidden_edges: &[("src/app.ts::run", "src/math.ts::deadLocal")],
        expected_dead: &["src/math.ts::deadLocal"],
        expected_live: &["src/math.ts::add"],
    },
    SmokeFixture {
        language: "python",
        files: &[(
            "app.py",
            r#"
def _helper(x: int) -> int:
    return x + 1

def _unused_helper() -> int:
    return 0

def main() -> int:
    return _helper(10)
"#,
        )],
        expected_edges: &[("app.py::main", "app.py::_helper")],
        forbidden_edges: &[("app.py::main", "app.py::_unused_helper")],
        expected_dead: &[],
        expected_live: &["app.py::_helper"],
    },
    SmokeFixture {
        language: "java",
        files: &[(
            "src/App.java",
            r#"
public class App {
    private static int helper(int x) {
        return x + 1;
    }

    private static int deadHelper() {
        return 0;
    }

    public static void main(String[] args) {
        helper(41);
    }
}
"#,
        )],
        expected_edges: &[("src/App.java::App.main", "src/App.java::App.helper")],
        forbidden_edges: &[("src/App.java::App.main", "src/App.java::App.deadHelper")],
        expected_dead: &["src/App.java::App.deadHelper"],
        expected_live: &["src/App.java::App.helper"],
    },
    SmokeFixture {
        language: "c",
        files: &[(
            "src/main.c",
            r#"
static int helper(int x) {
    return x + 1;
}

static int dead_helper(void) {
    return 0;
}

int main(void) {
    return helper(41);
}
"#,
        )],
        expected_edges: &[("src/main.c::main", "src/main.c::helper")],
        forbidden_edges: &[("src/main.c::main", "src/main.c::dead_helper")],
        expected_dead: &["src/main.c::dead_helper"],
        expected_live: &["src/main.c::helper"],
    },
];
