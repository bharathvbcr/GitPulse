// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which shell commands are heavy, and which are known to have exhausted this
//! host's memory: the table the load gate (`load_gate`) reads.
//!
//! The table is data. A new heavy command is a new [`Row`] in [`ROWS`], not a
//! new branch. What reads the command line is `signal_guard::command_words`,
//! the same reading the signal guard judges, so a word inside a quoted string
//! (`echo "cargo test"`, `git commit -m "run cargo test"`) is one word and
//! never a program.
//!
//! What this does not do, on purpose: it does not read `package.json` to learn
//! what `npm run <script>` runs. A script is heavy here only when its name says
//! so (`test*`, `ci:local`), which is a recorded follow-up, not a claim that
//! every other script is cheap.

use super::signal_guard::command_words;

/// What a matching row means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    /// A command the load gate may refuse while the host is overloaded.
    Heavy,
    /// A command that has taken this host down before. Advice only, shown only
    /// while the host is already under load; never refused.
    Advise,
}

/// A condition on the words after the program.
#[derive(Debug, Clone, Copy)]
pub(super) enum Cond {
    Always,
    /// Any of these flags is present (before a bare `--`). A one-letter name
    /// (`-r`) matches inside a cluster (`-rn`); a longer single-dash name
    /// (`-timeout`, `-uu`) and a `--long` name match exactly or as `name=…`.
    Flags(&'static [&'static str]),
    /// None of these flags is present.
    NoFlags(&'static [&'static str]),
    /// An operand equals one of these.
    Args(&'static [&'static str]),
    /// An operand contains one of these.
    ArgsContain(&'static [&'static str]),
    /// No operand begins with any of these (`!` is a negated `rg` glob).
    NoArgPrefix(&'static [&'static str]),
    All(&'static [Cond]),
    Any(&'static [Cond]),
}

/// One command GitPulse has a view on.
#[derive(Debug)]
pub(super) struct Row {
    /// What the row is called in a log line and a test.
    pub id: &'static str,
    /// Program names (the last path segment). A trailing `*` is a prefix.
    programs: &'static [&'static str],
    /// The first operand must be one of these. Empty with `script_verbs`
    /// empty: any invocation of the program.
    verbs: &'static [&'static str],
    /// Options before the verb that take a value (`--prefix dir test`).
    value_flags: &'static [&'static str],
    /// A verb after which the next operand names a package script.
    script_verbs: &'static [&'static str],
    /// The script names that are heavy. A trailing `*` is a prefix.
    scripts: &'static [&'static str],
    when: Cond,
    pub kind: Kind,
    /// Whether a build the row matches takes a build slot (`sysload::lease`),
    /// unless [`takes_slot`] exempts the call. Only `cargo` and `go`, whose
    /// links are always made: what the wrapper does for the other programs it
    /// can stand in front of is `lease_wrapper::is_leased_command`'s to say.
    pub lease: bool,
    /// How to run it smaller, when there is a documented way.
    pub cap: Option<&'static str>,
    /// What to tell the model about an [`Kind::Advise`] row.
    pub advice: &'static str,
}

const NONE: &[&str] = &[];

/// The table. Order does not matter; the first heavy row that matches names
/// the command.
pub(super) const ROWS: &[Row] = &[
    Row {
        id: "cargo",
        programs: &["cargo"],
        // The slot-gate shim's own set (`~/.claude-bin/cargo`): every verb that
        // compiles a crate graph. `run`/`r` are left out on purpose, see
        // `NEVER_LEASED`.
        verbs: &[
            "build", "b", "check", "c", "clippy", "test", "t", "bench", "doc", "d", "rustc",
            "rustdoc", "fix", "install", "nextest", "llvm-cov", "mutants", "fuzz", "miri",
        ],
        value_flags: &[
            "-Z",
            "-C",
            "--config",
            "--color",
            "--manifest-path",
            "--target-dir",
            "--explain",
        ],
        script_verbs: NONE,
        scripts: NONE,
        when: Cond::Always,
        kind: Kind::Heavy,
        lease: true,
        cap: Some("prefix it with CARGO_BUILD_JOBS=2, and for tests add -- --test-threads=2"),
        advice: "",
    },
    Row {
        id: "go",
        programs: &["go"],
        verbs: &["build", "test"],
        value_flags: &["-C"],
        script_verbs: NONE,
        scripts: NONE,
        when: Cond::Always,
        kind: Kind::Heavy,
        lease: true,
        cap: Some("prefix it with GOMAXPROCS=4 and pass -p 2"),
        advice: "",
    },
    Row {
        id: "package-script",
        programs: &["npm", "bun", "pnpm"],
        verbs: &["test"],
        value_flags: &["--prefix", "-C", "--filter", "-F", "--cwd", "--dir"],
        script_verbs: &["run", "run-script"],
        scripts: &["test*", "ci:local"],
        when: Cond::Always,
        kind: Kind::Heavy,
        lease: false,
        cap: None,
        advice: "",
    },
    Row {
        id: "vitest-jest",
        programs: &["vitest", "jest"],
        verbs: NONE,
        value_flags: NONE,
        script_verbs: NONE,
        scripts: NONE,
        when: Cond::Always,
        kind: Kind::Heavy,
        lease: false,
        cap: Some("pass --maxWorkers=2 to jest; vitest has no cap GitPulse has confirmed"),
        advice: "",
    },
    Row {
        id: "node-vitest-jest",
        programs: &["node"],
        verbs: NONE,
        value_flags: NONE,
        script_verbs: NONE,
        scripts: NONE,
        when: Cond::ArgsContain(&["/vitest/", "/jest/", "/jest-cli/"]),
        kind: Kind::Heavy,
        lease: false,
        cap: None,
        advice: "",
    },
    Row {
        id: "grep-recursive",
        programs: &["grep", "egrep", "fgrep"],
        verbs: NONE,
        value_flags: NONE,
        script_verbs: NONE,
        scripts: NONE,
        when: Cond::All(&[
            Cond::Flags(&["-r", "-R", "--recursive", "--dereference-recursive"]),
            Cond::Any(&[
                Cond::Flags(&["-z", "-a", "--null-data", "--text"]),
                Cond::NoFlags(&["--exclude-dir"]),
            ]),
        ]),
        kind: Kind::Advise,
        lease: false,
        cap: None,
        advice: "a recursive grep without --exclude-dir, or with -z/-a/--null-data, once grew to \
                 21 GiB on this host. Use rg with -g '!target*' and --max-filesize, or add \
                 --exclude-dir for build and dependency directories, and pipe into a bounded \
                 reader (head).",
    },
    Row {
        id: "rg-unrestricted",
        programs: &["rg"],
        verbs: NONE,
        value_flags: NONE,
        script_verbs: NONE,
        scripts: NONE,
        when: Cond::All(&[
            Cond::Flags(&["-uu", "-uuu", "--no-ignore"]),
            Cond::NoArgPrefix(&["!", "--glob=!", "--iglob=!", "-g!"]),
        ]),
        kind: Kind::Advise,
        lease: false,
        cap: None,
        advice: "rg with -uu or --no-ignore and no exclusion reads build output and was killed \
                 at 40.8 GiB on this host. Add -g '!target*' (and the other build directories) \
                 and --max-filesize 1M.",
    },
    Row {
        id: "go-test-unbounded",
        programs: &["go"],
        verbs: &["test"],
        value_flags: &["-C"],
        script_verbs: NONE,
        scripts: NONE,
        when: Cond::All(&[
            Cond::Any(&[Cond::Args(&["./..."]), Cond::Flags(&["-fuzz"])]),
            Cond::NoFlags(&["-timeout"]),
        ]),
        kind: Kind::Advise,
        lease: false,
        cap: None,
        advice: "go test ./... or -fuzz with no -timeout reached 120 GiB on this host. Pass \
                 -timeout (for example -timeout 10m) and set GOMEMLIMIT.",
    },
    Row {
        id: "python-train-bench",
        programs: &["python*"],
        verbs: NONE,
        value_flags: NONE,
        script_verbs: NONE,
        scripts: NONE,
        when: Cond::ArgsContain(&["train", "bench"]),
        kind: Kind::Advise,
        lease: false,
        cap: None,
        advice: "a Python training or benchmark run once reached 74.8 GiB on this host. Bound \
                 its memory (a smaller batch or sample, or a ulimit) before running it.",
    },
];

/// A program that makes the rest of its line exempt: the heavy-lane holder
/// runs its command through it, so the lane is already booked.
const HOLDERS: &[&str] = &["mac_heavy.sh"];

/// Shells whose `-c` operand is a command line of its own.
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh"];

/// Programs that run the next command: skipped to reach it.
struct Wrapper {
    name: &'static str,
    /// Options that take a value, so the value is not mistaken for the program.
    value_flags: &'static [&'static str],
    /// When set, the program only wraps if its first operand is one of these
    /// (`pnpm exec vitest`, not `pnpm test`).
    verbs: &'static [&'static str],
    /// Operands that follow its options (and its verb) before the command:
    /// `timeout 10m cargo test` has one, the duration.
    operands: usize,
}

const WRAPPERS: &[Wrapper] = &[
    Wrapper {
        name: "env",
        value_flags: &["-u", "-C", "-S", "-P"],
        verbs: &[],
        operands: 0,
    },
    Wrapper {
        name: "time",
        value_flags: &["-f", "-o"],
        verbs: &[],
        operands: 0,
    },
    Wrapper {
        name: "nice",
        value_flags: &["-n"],
        verbs: &[],
        operands: 0,
    },
    Wrapper {
        name: "nohup",
        value_flags: &[],
        verbs: &[],
        operands: 0,
    },
    Wrapper {
        name: "exec",
        value_flags: &["-a"],
        verbs: &[],
        operands: 0,
    },
    Wrapper {
        name: "command",
        value_flags: &[],
        verbs: &[],
        operands: 0,
    },
    Wrapper {
        name: "builtin",
        value_flags: &[],
        verbs: &[],
        operands: 0,
    },
    Wrapper {
        name: "npx",
        value_flags: &["-p", "--package", "-c"],
        verbs: &[],
        operands: 0,
    },
    Wrapper {
        name: "bunx",
        value_flags: &[],
        verbs: &[],
        operands: 0,
    },
    Wrapper {
        name: "pnpx",
        value_flags: &[],
        verbs: &[],
        operands: 0,
    },
    Wrapper {
        name: "pnpm",
        value_flags: &["--filter", "-F", "--dir", "-C"],
        verbs: &["exec", "dlx"],
        operands: 0,
    },
    Wrapper {
        name: "npm",
        value_flags: &["--prefix", "-C"],
        verbs: &["exec"],
        operands: 0,
    },
    Wrapper {
        name: "bun",
        value_flags: &["--cwd"],
        verbs: &["x"],
        operands: 0,
    },
    Wrapper {
        name: "timeout",
        value_flags: &["-s", "--signal", "-k", "--kill-after"],
        verbs: &[],
        operands: 1,
    },
    Wrapper {
        name: "caffeinate",
        value_flags: &["-t", "-w"],
        verbs: &[],
        operands: 0,
    },
    Wrapper {
        name: "rustup",
        value_flags: &[],
        verbs: &["run"],
        operands: 1,
    },
];

/// Words that begin a command without being a program.
const KEYWORDS: &[&str] = &[
    "!", "if", "then", "else", "elif", "do", "while", "until", "{", "(",
];

/// How deep a `bash -c '…'` is read.
const MAX_SHELL_DEPTH: usize = 3;

/// The longest program label put in a message.
const LABEL_CHARS: usize = 48;

/// A row that matched, and what the command was called.
#[derive(Debug, Clone)]
pub(super) struct Hit {
    pub row: &'static Row,
    /// The program and its verb, as in `cargo test`: never the whole line.
    pub label: String,
    /// Whether this call takes a build slot: what the lease wrapper does, and
    /// so what the command gate may say about a slot.
    pub leased: bool,
}

#[derive(Debug, Default)]
pub(super) struct Classified {
    /// The first heavy row a command in the line matched.
    pub heavy: Option<Hit>,
    /// Every advise-only row it matched, once each.
    pub advise: Vec<Hit>,
    /// Some command in the line is a `cargo llvm-cov` that builds, whichever
    /// heavy command came first: it writes instrumented output many times the
    /// size of an ordinary build's, so the load gate asks for disk headroom
    /// before the line starts (`load_gate`).
    pub coverage_build: bool,
    /// A word of the table was in the line but the line could not be read, so
    /// nothing above says anything about it. Never a refusal.
    pub unreadable: bool,
    /// Absolute build directories the line names literally (`--target-dir
    /// /x`, `--target-dir=/x`, `CARGO_TARGET_DIR=/x`), in order: the volumes a
    /// build writes to besides the working directory's.
    pub build_dirs: Vec<String>,
}

impl Classified {
    fn note_build_dir(&mut self, dir: &str) {
        if dir.starts_with('/') && !self.build_dirs.iter().any(|seen| seen == dir) {
            self.build_dirs.push(dir.to_string());
        }
    }

    pub fn is_empty(&self) -> bool {
        self.heavy.is_none() && self.advise.is_empty() && !self.unreadable
    }
}

/// Reads `command` against the table.
pub(super) fn classify(command: &str) -> Classified {
    let mut out = Classified::default();
    if !names_a_program(command) {
        return out;
    }
    scan(command, 0, &mut out);
    // Only a directory the line spells out: the lexer expands `~` and
    // `$HOME`, `$USER`, `$LOGNAME` from this process's environment, which for an
    // orchestrated terminal is the app's, not the session's. A path that is not
    // in the raw text as written is one of those, and is not seen.
    out.build_dirs
        .retain(|dir| !dir.contains(['$', '`', '~']) && command.contains(dir.as_str()));
    out
}

/// Reads one program and its arguments, already split, against the table: what
/// the lease wrapper has when it is the program being run. No shell line is
/// parsed, so nothing here can be a quoted word or a chained command.
#[cfg(any(unix, test))]
pub(super) fn classify_argv(program: &str, args: &[String]) -> Classified {
    let mut out = Classified::default();
    let mut words = Vec::with_capacity(args.len() + 1);
    words.push(program.to_string());
    words.extend_from_slice(args);
    classify_words(&words, 0, &mut out);
    out
}

/// Verbs that never take a build slot, whatever the table says about the
/// program. `run` can start a server that never exits and would hold its slot
/// for good; the rest build nothing. A verb added to a row above that belongs
/// here too is still refused a slot: this list is read first.
const NEVER_LEASED: &[(&str, &[&str])] = &[
    (
        "cargo",
        &["run", "r", "clean", "fmt", "metadata", "tree", "help"],
    ),
    ("go", &["run", "env", "mod", "version"]),
];

/// Whether `program args` is a build that takes a slot: heavy by the table, on
/// a row that leases, and not a call that never does.
#[cfg(any(unix, test))]
pub(super) fn leased(program: &str, args: &[String]) -> bool {
    classify_argv(base_name(program), args)
        .heavy
        .is_some_and(|hit| hit.leased)
}

/// Whether a call on a row that leases takes a slot. One that builds nothing
/// or may never end does not.
fn takes_slot(program: &str, args: &[String], value_flags: &[&str]) -> bool {
    // A call that only prints help builds nothing. After `--` the words belong
    // to the program being run, so `cargo test -- --help` still builds.
    if args
        .iter()
        .take_while(|word| word.as_str() != "--")
        .any(|word| word == "--help" || word == "-h")
    {
        return false;
    }
    let Some(at) = first_operand(args, value_flags) else {
        return true;
    };
    let verb = args[at].as_str();
    let never = NEVER_LEASED
        .iter()
        .any(|(name, verbs)| *name == program && verbs.contains(&verb));
    !never && !may_never_end(program, verb, &args[at + 1..])
}

/// Whether a call runs until someone stops it: a program run under miri or
/// coverage, as `cargo run` may, or a fuzz run that was given no limit.
fn may_never_end(program: &str, verb: &str, rest: &[String]) -> bool {
    let sub = rest.first().map(String::as_str);
    match (program, verb) {
        ("cargo", "miri") => matches!(sub, Some("run" | "r")),
        ("cargo", "llvm-cov") => matches!(llvm_cov_reading(rest), LlvmCov::Runs),
        ("cargo", "fuzz") => sub == Some("run") && !rest.iter().any(|word| limits_libfuzzer(word)),
        ("go", "test") => {
            // With `-c` the tests are built and not run.
            go_test_flag(rest, "c").is_none_or(|on| matches!(on, "0" | "f" | "F" | "false" | "FALSE" | "False"))
                && go_test_flag(rest, "fuzz").is_some_and(|name| !name.is_empty())
                // `0s` and `0x` are Go's "no limit".
                && go_test_flag(rest, "fuzztime")
                    .is_none_or(|limit| !limit.contains(|c: char| matches!(c, '1'..='9')))
        }
        _ => false,
    }
}

/// Whether `word` is a libFuzzer option that ends the run: `-runs=N` (`-1` is
/// no limit) or `-max_total_time=SECONDS` (`0` is no limit).
fn limits_libfuzzer(word: &str) -> bool {
    let number = |name: &str| {
        word.strip_prefix(name)
            .and_then(|value| value.parse::<i64>().ok())
    };
    number("-runs=").is_some_and(|n| n >= 0) || number("-max_total_time=").is_some_and(|n| n > 0)
}

/// Flags of `go test`, its build and its test binary that take a value, which may follow as a word
/// of its own.
const GO_TEST_VALUE_FLAGS: &[&str] = &[
    "C",
    "asmflags",
    "bench",
    "benchtime",
    "blockprofile",
    "blockprofilerate",
    "buildmode",
    "compiler",
    "count",
    "covermode",
    "coverpkg",
    "coverprofile",
    "cpu",
    "cpuprofile",
    "exec",
    "fuzz",
    "fuzzminimizetime",
    "fuzztime",
    "gccgoflags",
    "gcflags",
    "installsuffix",
    "ldflags",
    "list",
    "memprofile",
    "memprofilerate",
    "mod",
    "modfile",
    "mutexprofile",
    "mutexprofilefraction",
    "o",
    "outputdir",
    "overlay",
    "p",
    "parallel",
    "pgo",
    "pkgdir",
    "run",
    "shuffle",
    "skip",
    "tags",
    "timeout",
    "toolexec",
    "trace",
    "vet",
    "vettool",
];

/// The value `go test` is given for `name`, in any of the spellings it takes:
/// `-name=v`, `-name v`, with two dashes, or as `-test.name`. The last one
/// counts. `go test` hands its own flags to the test binary, then what follows
/// `-args`, where only `-test.name` is this flag. The binary reads flags up to the
/// first word that is none, which here includes a value given apart to a flag of the
/// tests' own: a limit after that is not counted. No flag is read after `--`. A flag
/// that takes no value has `true`, unless it is written with one.
fn go_test_flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let mut words = args.iter().map(String::as_str).take_while(|w| *w != "--");
    let mut found = None;
    let mut forwarded = false;
    while let Some(word) = words.next() {
        if matches!(word, "-args" | "--args") {
            forwarded = true;
            continue;
        }
        let Some(flag) = word.strip_prefix('-').filter(|rest| !rest.is_empty()) else {
            if forwarded {
                break;
            }
            continue;
        };
        let flag = flag.strip_prefix('-').unwrap_or(flag);
        let flag = match flag.strip_prefix("test.") {
            Some(flag) => flag,
            None if forwarded => continue,
            None => flag,
        };
        match flag.split_once('=') {
            Some((have, value)) if have == name => found = Some(value),
            None if flag == name && !GO_TEST_VALUE_FLAGS.contains(&name) => found = Some("true"),
            None if flag == name => found = words.next(),
            // `-run -fuzz=x` runs the tests that are named so.
            None if GO_TEST_VALUE_FLAGS.contains(&flag) => {
                words.next();
            }
            _ => {}
        }
    }
    found
}

/// A cheap read of the raw line: whether any program the table knows appears at
/// a word boundary. A line that cannot hold one never reaches the lexer.
fn names_a_program(command: &str) -> bool {
    let bytes = command.as_bytes();
    let boundary = |b: u8| !(b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.');
    let known = ROWS
        .iter()
        .flat_map(|row| row.programs.iter().copied())
        .chain(HOLDERS.iter().copied());
    known.into_iter().any(|name| {
        command
            .match_indices(name.trim_end_matches('*'))
            .any(|(at, _)| at.checked_sub(1).is_none_or(|i| boundary(bytes[i])))
    })
}

fn scan(command: &str, depth: usize, out: &mut Classified) {
    let Some(lines) = command_words(command) else {
        out.unreadable = true;
        return;
    };
    for words in &lines {
        classify_words(words, depth, out);
    }
}

pub(super) fn base_name(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

pub(super) fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn glob_eq(pattern: &str, name: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => pattern == name,
    }
}

/// Skips options (and the values of the ones that take one) from `at`.
fn skip_options(words: &[String], mut at: usize, value_flags: &[&str]) -> usize {
    while let Some(word) = words.get(at) {
        if !word.starts_with('-') || word == "-" {
            break;
        }
        at += 1 + usize::from(value_flags.contains(&word.as_str()));
    }
    at
}

/// Where the command that the wrapper at `at` runs begins, or `None` when the
/// word there is no wrapper of `table`. Always past `at`.
fn past_wrapper(words: &[String], at: usize, table: &[Wrapper]) -> Option<usize> {
    let base = base_name(words.get(at)?);
    let wrapper = table.iter().find(|w| {
        w.name == base
            && (w.verbs.is_empty()
                || words
                    .get(skip_options(words, at + 1, w.value_flags))
                    .is_some_and(|verb| w.verbs.contains(&verb.as_str())))
    })?;
    let mut next = skip_options(words, at + 1, wrapper.value_flags);
    if !wrapper.verbs.is_empty() {
        // Options of the verb come before its operands:
        // `rustup run --install stable cargo test`.
        next = skip_options(words, next + 1, wrapper.value_flags);
    }
    Some(next + wrapper.operands)
}

/// Programs that run another command as another user. Not in [`WRAPPERS`]: the
/// load gate does not judge what they run.
const ELEVATORS: &[Wrapper] = &[
    Wrapper {
        name: "sudo",
        value_flags: &["-u", "-g", "-p", "-C", "-D", "-h", "-R", "-T", "-U"],
        verbs: &[],
        operands: 0,
    },
    Wrapper {
        name: "doas",
        value_flags: &["-u", "-C"],
        verbs: &[],
        operands: 0,
    },
];

/// The most wrappers looked through ahead of one program.
const MAX_WRAPPERS: usize = 8;

/// Every command `command` runs, as its words: without the keywords and
/// assignments ahead of the program, once as written and once more for each
/// wrapper (`env`, `nohup`, `sudo` …) looked through, and the commands of a
/// `bash -c` script. A part that cannot be read adds nothing, so an empty
/// answer does not mean that nothing runs.
pub(super) fn commands_run(command: &str) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    collect_commands_run(command, 0, &mut out);
    out
}

fn collect_commands_run(command: &str, depth: usize, out: &mut Vec<Vec<String>>) {
    for words in command_words(command).unwrap_or_default() {
        let mut at = 0;
        for _ in 0..=MAX_WRAPPERS {
            while words
                .get(at)
                .is_some_and(|word| is_assignment(word) || KEYWORDS.contains(&word.as_str()))
            {
                at += 1;
            }
            let Some(rest) = words.get(at..).filter(|rest| !rest.is_empty()) else {
                break;
            };
            out.push(rest.to_vec());
            let next =
                past_wrapper(&words, at, WRAPPERS).or_else(|| past_wrapper(&words, at, ELEVATORS));
            match next {
                Some(next) => at = next,
                None => break,
            }
        }
        let runs_a_shell = words
            .get(at)
            .is_some_and(|program| SHELLS.contains(&base_name(program)));
        if runs_a_shell && depth < MAX_SHELL_DEPTH {
            if let Some(script) = shell_script(&words[at + 1..]) {
                collect_commands_run(script, depth + 1, out);
            }
        }
    }
}

fn classify_words(words: &[String], depth: usize, out: &mut Classified) {
    let mut at = 0;
    // `RUSTFLAGS=-Cinstrument-coverage` ahead of the program (or of `env`).
    let mut instrumented = false;
    let program = loop {
        let Some(word) = words.get(at) else { return };
        if is_assignment(word) || KEYWORDS.contains(&word.as_str()) {
            if let Some(("RUSTFLAGS", flags)) = word.split_once('=') {
                instrumented |= flags
                    .replace([' ', '_'], "-")
                    .replace("-C-", "-C")
                    .contains("-Cinstrument-coverage");
            }
            if let Some(("CARGO_TARGET_DIR", dir)) = word.split_once('=') {
                out.note_build_dir(dir);
            }
            at += 1;
            continue;
        }
        let base = base_name(word);
        if HOLDERS.contains(&base) {
            return;
        }
        match past_wrapper(words, at, WRAPPERS) {
            Some(next) => at = next,
            None => break base,
        }
    };
    let args = &words[at + 1..];
    note_target_dirs(args, out);
    // The installed binary run by its own name is `cargo llvm-cov`.
    let program = if program == "cargo-llvm-cov" && args.first().is_some_and(|a| a == "llvm-cov") {
        "cargo"
    } else {
        program
    };
    if SHELLS.contains(&program) {
        if args
            .first()
            .is_some_and(|first| HOLDERS.contains(&base_name(first)))
        {
            return;
        }
        if let Some(script) = shell_script(args) {
            if depth < MAX_SHELL_DEPTH {
                scan(script, depth + 1, out);
            } else {
                out.unreadable = true;
            }
        }
    }
    for row in ROWS {
        if !row.programs.iter().any(|p| glob_eq(p, program)) || !row_matches(row, args) {
            continue;
        }
        let coverage = llvm_cov(program, args, row);
        if coverage == Some(false) {
            // `cargo llvm-cov clean|report|show-env` builds nothing: not heavy.
            // `clean` is the command that gives the disk back, and refusing it
            // for a full disk would be the failure the gate exists to prevent.
            continue;
        }
        let hit = Hit {
            row,
            label: label_of(program, args, row),
            leased: row.lease && takes_slot(program, args, row.value_flags),
        };
        out.coverage_build |=
            coverage == Some(true) || (instrumented && builds_code(program, args, row));
        match row.kind {
            Kind::Heavy if out.heavy.is_none() => out.heavy = Some(hit),
            Kind::Heavy => {}
            Kind::Advise if !out.advise.iter().any(|seen| seen.row.id == row.id) => {
                out.advise.push(hit);
            }
            Kind::Advise => {}
        }
    }
}

/// `--target-dir <abs>` and `--target-dir=<abs>` among a command's words.
fn note_target_dirs(args: &[String], out: &mut Classified) {
    for (i, word) in args.iter().enumerate() {
        if word == "--" {
            break;
        }
        if let Some(dir) = word.strip_prefix("--target-dir=") {
            out.note_build_dir(dir);
        } else if word == "--target-dir" {
            if let Some(dir) = args.get(i + 1) {
                out.note_build_dir(dir);
            }
        }
    }
}

/// Whether this hit compiles code that `RUSTFLAGS=-Cinstrument-coverage` would
/// instrument: a cargo build, test or bench, not a check or a clippy run.
fn builds_code(program: &str, args: &[String], row: &Row) -> bool {
    row.id == "cargo"
        && program == "cargo"
        && first_operand(args, row.value_flags).is_some_and(|at| {
            matches!(
                args[at].as_str(),
                "build" | "b" | "test" | "t" | "bench" | "nextest"
            )
        })
}

/// `cargo llvm-cov`'s subcommands that read or remove its output and compile
/// nothing.
const LLVM_COV_NON_BUILDING: &[&str] = &["clean", "report", "show-env"];

/// Options of `cargo llvm-cov` that take a value, so the value is not mistaken
/// for the subcommand. This is the `<ARG>` options of `cargo llvm-cov --help`
/// (cargo-llvm-cov 0.9.1, the installed one), not a recollection of them.
const LLVM_COV_VALUE_FLAGS: &[&str] = &[
    "--output-path",
    "--output-dir",
    "--failure-mode",
    "--ignore-filename-regex",
    "--fail-under-functions",
    "--fail-under-lines",
    "--fail-under-file-lines",
    "--fail-under-regions",
    "--fail-uncovered-lines",
    "--fail-uncovered-regions",
    "--fail-uncovered-functions",
    "--dep-coverage",
    "--bin",
    "--example",
    "--test",
    "--bench",
    "-p",
    "--package",
    "--exclude",
    "--exclude-from-test",
    "--exclude-from-report",
    "-j",
    "--jobs",
    "--profile",
    "-F",
    "--features",
    "--target",
    "--color",
    "--manifest-path",
    "-Z",
];

/// The rest of its options, which take no value.
const LLVM_COV_PLAIN_FLAGS: &[&str] = &[
    "--json",
    "--lcov",
    "--cobertura",
    "--codecov",
    "--text",
    "--html",
    "--open",
    "--summary-only",
    "--show-instantiations",
    "--no-cfg-coverage",
    "--no-cfg-coverage-nightly",
    "--no-report",
    "--no-clean",
    "--no-rustc-wrapper",
    "--show-missing-lines",
    "--include-build-script",
    "--skip-functions",
    "--branch",
    "--mcdc",
    "--doctests",
    "--no-run",
    "--no-fail-fast",
    "--ignore-run-fail",
    "-q",
    "--quiet",
    "--lib",
    "--bins",
    "--examples",
    "--tests",
    "--benches",
    "--all-targets",
    "--doc",
    "--workspace",
    "--all",
    "-r",
    "--release",
    "--all-features",
    "--no-default-features",
    "--coverage-target-only",
    "--coverage-host-only",
    "-v",
    "--verbose",
    "--remap-path-prefix",
    "--include-ffi",
    "--keep-going",
    "--ignore-rust-version",
    "--frozen",
    "--locked",
    "--offline",
];

/// What `cargo llvm-cov` is asked to do, read from the words after it.
enum LlvmCov {
    /// A subcommand that reads or removes output (`clean`, `report`,
    /// `show-env`), or `--help` / `--version`: it compiles nothing.
    Reads,
    /// `run`: it compiles, then runs a program that may never exit.
    Runs,
    /// Anything else, including every line this cannot read with certainty.
    Builds,
}

/// For `cargo llvm-cov`: whether the invocation builds (`Some(true)`) or only
/// reads or removes output (`Some(false)`); `None` for anything else.
///
/// Reads only when the subcommand is certainly one of the non-building ones.
/// The subcommand is the first word that is not an option or an option's
/// value; the scan stops at `--` (what follows is for the test binary), and at
/// an option it does not know (it may take a value that is then mistaken for
/// the subcommand), and both mean a build: a wrong "reads" lets a 60 GiB
/// build start on a full disk, a wrong "builds" only asks for the headroom.
fn llvm_cov(program: &str, args: &[String], row: &Row) -> Option<bool> {
    if row.id != "cargo" || program != "cargo" {
        return None;
    }
    let at = first_operand(args, row.value_flags)?;
    if args[at] != "llvm-cov" {
        return None;
    }
    Some(!matches!(llvm_cov_reading(&args[at + 1..]), LlvmCov::Reads))
}

fn llvm_cov_reading(words: &[String]) -> LlvmCov {
    let mut i = 0;
    while let Some(word) = words.get(i) {
        i += 1;
        if word == "--" {
            return LlvmCov::Builds;
        }
        if matches!(word.as_str(), "-h" | "--help" | "-V" | "--version") {
            return LlvmCov::Reads;
        }
        if !word.starts_with('-') || word == "-" {
            return match word.as_str() {
                "run" | "r" => LlvmCov::Runs,
                sub if LLVM_COV_NON_BUILDING.contains(&sub) => LlvmCov::Reads,
                _ => LlvmCov::Builds,
            };
        }
        // A cluster of plain short flags (`-vv`, `-qv`) is flags and nothing else.
        if word.len() > 2
            && !word.starts_with("--")
            && word[1..].chars().all(|c| matches!(c, 'q' | 'r' | 'v'))
        {
            continue;
        }
        // `--name=value` carries its value; a short option may too (`-j4`).
        let (name, inline) = match word.split_once('=') {
            Some((name, _)) => (name, true),
            None => (word.as_str(), false),
        };
        if LLVM_COV_VALUE_FLAGS.contains(&name) {
            i += usize::from(!inline);
        } else if LLVM_COV_PLAIN_FLAGS.contains(&name)
            || (!word.starts_with("--")
                && word
                    .get(..2)
                    .is_some_and(|short| LLVM_COV_VALUE_FLAGS.contains(&short)))
        {
            continue;
        } else {
            return LlvmCov::Builds;
        }
    }
    LlvmCov::Builds
}

/// The operand after `-c` in a shell's own options, when there is one. Looks
/// through option clusters (`-euo pipefail -c`, `-o pipefail -c`): an `o` in a
/// cluster takes the next word as its value, whatever precedes the `c`.
fn shell_script(args: &[String]) -> Option<&str> {
    let mut i = 0;
    while let Some(word) = args.get(i) {
        i += 1;
        if word == "--" || !(word.starts_with('-') || word.starts_with('+')) || word.len() < 2 {
            return None;
        }
        if word.starts_with("--") {
            continue;
        }
        let values = word.chars().filter(|c| matches!(c, 'o' | 'O')).count();
        if word.starts_with('-') && word.contains('c') {
            return args.get(i + values).map(String::as_str);
        }
        i += values;
    }
    None
}

fn first_operand(args: &[String], value_flags: &[&str]) -> Option<usize> {
    let mut at = skip_options(args, 0, value_flags);
    // `cargo +nightly test`: the toolchain is not the verb.
    if args.get(at).is_some_and(|word| word.starts_with('+')) {
        at = skip_options(args, at + 1, value_flags);
    }
    (at < args.len()).then_some(at)
}

fn row_matches(row: &Row, args: &[String]) -> bool {
    let verbed = !(row.verbs.is_empty() && row.script_verbs.is_empty());
    if verbed {
        let Some(at) = first_operand(args, row.value_flags) else {
            return false;
        };
        let verb = args[at].as_str();
        let named = row.verbs.contains(&verb);
        let script = row.script_verbs.contains(&verb)
            && args
                .get(at + 1)
                .is_some_and(|name| row.scripts.iter().any(|s| glob_eq(s, name)));
        if !(named || script) {
            return false;
        }
    }
    holds(&row.when, args)
}

fn flag_names(arg: &str, name: &str) -> bool {
    let is_cluster_letter = name.len() == 2 && !name.starts_with("--");
    if is_cluster_letter {
        return arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains(&name[1..]);
    }
    arg == name
        || arg
            .strip_prefix(name)
            .is_some_and(|rest| rest.starts_with('='))
}

fn has_flag(args: &[String], names: &[&str]) -> bool {
    args.iter()
        .take_while(|arg| arg.as_str() != "--")
        .any(|arg| names.iter().any(|name| flag_names(arg, name)))
}

fn holds(cond: &Cond, args: &[String]) -> bool {
    match cond {
        Cond::Always => true,
        Cond::Flags(names) => has_flag(args, names),
        Cond::NoFlags(names) => !has_flag(args, names),
        Cond::Args(names) => args.iter().any(|a| names.contains(&a.as_str())),
        Cond::ArgsContain(parts) => args.iter().any(|a| parts.iter().any(|p| a.contains(p))),
        Cond::NoArgPrefix(prefixes) => !args
            .iter()
            .any(|a| prefixes.iter().any(|p| a.starts_with(p))),
        Cond::All(all) => all.iter().all(|c| holds(c, args)),
        Cond::Any(any) => any.iter().any(|c| holds(c, args)),
    }
}

/// `cargo test`, `npm run test:browser`, `vitest`: the program and the word that
/// names the work, cut to [`LABEL_CHARS`] and to characters that are safe to
/// repeat to a model.
fn label_of(program: &str, args: &[String], row: &Row) -> String {
    let mut label = program.to_string();
    if let Some(at) = first_operand(args, row.value_flags) {
        if !(row.verbs.is_empty() && row.script_verbs.is_empty()) {
            label.push(' ');
            label.push_str(&args[at]);
            if row.script_verbs.contains(&args[at].as_str()) {
                if let Some(name) = args.get(at + 1) {
                    label.push(' ');
                    label.push_str(name);
                }
            }
        }
    }
    label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || " -_.:/+".contains(c) {
                c
            } else {
                '?'
            }
        })
        .take(LABEL_CHARS)
        .collect()
}

#[cfg(test)]
#[path = "heavy_commands_tests.rs"]
mod tests;
