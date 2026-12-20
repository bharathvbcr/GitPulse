// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What process and repository admission costs, measured through the public
//! seams and nothing else.
//!
//! Run with `cargo bench --manifest-path src-tauri/Cargo.toml --bench admission`.
//!
//! Every child GitPulse starts passes `procguard::spawn`, which runs
//! `repository_trust::check_command` before the fork: canonicalize the
//! directory, pin it, find the repository around it, resolve what trust reaches
//! it (a stored grant, a trusted folder, the inert test), and prove the pinned
//! directory is still the one that was admitted. The audit findings that led to
//! this bench were all *inferred* costs. This is the measurement they lacked;
//! no speedup is claimed anywhere without a row here that shows it.
//!
//! # What is timed
//!
//! Three groups (spawn rows, evaluation rows, resolve rows), each run twice: a
//! null pair first, then everything.
//!
//! **Spawn rows** go through `procguard::spawn` with an absolute `git
//! --version` and a cwd in the fixture, so a granted row, a folder row and an
//! inert row all run the same child and differ only in how admission reaches its
//! verdict. `bare Command` is the same child through `spawn_locked` alone: what
//! the OS charges for that child with no admission and no registration. It is
//! not a "without admission" seam inside the product (there is none, by
//! design), so the gap between a spawn row and it is admission plus the
//! registry, and the registry is the same in every spawn row.
//!
//! * `explicit grant`: a stored repository approval.
//! * `folder, depth 3` and `depth 8`: no approval of its own, a trusted folder
//!   that many path components above the checkout.
//! * `inert, W worktrees` for W in 0, 32 and 4095 (the registry bound is 4096):
//!   no approval, the inert test passes, and its cost is the size of
//!   `<common>/worktrees`.
//! * `no repository`: a cwd that is not inside a repository.
//! * `no cwd`: the cwd-less spawn, which resolves the running executable and
//!   pins `/` before admission.
//! * `refused`: an unapproved repository that is not inert. `spawn` returns the
//!   trust refusal before any process exists, so this row is admission alone,
//!   refusal text included.
//!
//! **Evaluation rows** time one call of a public entry point that runs trust
//! evaluation without spawning: `require_git_safe` (one evaluation) and
//! `resolve_repo_git_safe` (one validation, and, only when the repository's own
//! files cannot say whether it is bare, one `git rev-parse
//! --is-bare-repository` through the runner, which pre-checks and then spawns
//! through the seam; each resolve row records and asserts how many Git
//! processes it starts). A handler that makes several git calls pays one
//! evaluation per layer, and `resolve_repo_git_safe` is the nearest public
//! seam to a whole one.
//!
//! # How it is timed
//!
//! Rows are interleaved, one sample of each per round in rotating order, so
//! load that drifts during the run lands on every row alike. `min` is the figure
//! to compare (the least load-sensitive on a shared host), and the report shows
//! n, p50, p95 and max beside it. The null pair is two cases with identical
//! code: their gap is the noise floor of this run on this host, and every
//! "vs bare" figure below is only worth reading when it is larger than that.
//!
//! # Each row proves its arm ran before it is timed
//!
//! A row that quietly measured a different path (a repository that was
//! actually refused, an inert fixture the inert test rejects, a folder grant
//! that never matched) would be a fast, confident wrong answer. `prove` asks
//! the trust API what scope the fixture really has and runs the arm once;
//! the bench aborts before any sample when either disagrees with the row.

mod common;

#[cfg(unix)]
mod bench {
    use super::common::fixture::{count_git_processes, git, trust_repo};
    use super::common::{interleave, Case, Report, Row, Sample};
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use waylode_lib::engine::git_cli;
    use waylode_lib::procguard::{self, LockedSpawn};
    use waylode_lib::repository_trust::{self, folder, GrantSource, TrustScope};

    /// Samples per row for rows that start a process. 41 is well past the 21
    /// the min-of-N claim needs and still finishes in a minute on a loaded host.
    const SPAWN_SAMPLES: usize = 41;
    /// Samples per row for rows that start none.
    const EVAL_SAMPLES: usize = 301;
    const WARMUP: usize = 3;
    /// Git processes `resolve_repo_git_safe` starts for a repository whose own
    /// files say whether it is bare: none.
    const RESOLVE_LAUNCHES: u64 = 0;
    /// `MAX_WORKTREE_ENTRIES` is 4096 and the inert test refuses a registry at
    /// or beyond it, so 4095 is the largest registry that is still inert.
    const WORKTREE_SIZES: [usize; 3] = [0, 32, 4095];

    /// What a row's fixture must be, checked before it is timed.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Expect {
        /// The trust API reports exactly this scope and a spawn succeeds.
        Scope(TrustScope),
        /// Not approved and not inert: a spawn is refused with the trust marker.
        Refused,
        /// Not inside any repository: a spawn succeeds.
        NoRepository,
        /// No cwd given: a spawn succeeds.
        NoCwd,
    }

    struct Fixture {
        label: String,
        cwd: Option<PathBuf>,
        expect: Expect,
        /// Reported as counters, so a change in what is measured cannot pass as
        /// a change in how fast it is.
        depth: u64,
        registry: u64,
    }

    impl Fixture {
        fn counters(&self, sample: Sample) -> Sample {
            sample
                .counter("depth", self.depth)
                .counter("registry_entries", self.registry)
                .counter("expect", self.expect_code())
        }

        fn expect_code(&self) -> u64 {
            match self.expect {
                Expect::Scope(TrustScope::Repository) => 1,
                Expect::Scope(TrustScope::Folder) => 2,
                Expect::Scope(TrustScope::Inert) => 3,
                Expect::Scope(_) => 9,
                Expect::Refused => 4,
                Expect::NoRepository => 5,
                Expect::NoCwd => 6,
            }
        }

        fn path(&self) -> &str {
            self.cwd
                .as_deref()
                .and_then(Path::to_str)
                .expect("an evaluation row has a UTF-8 cwd")
        }
    }

    /// An absolute `git` that is not Apple's launcher shim: the shim adds a
    /// process of its own to every row and would bury the admission cost.
    fn git_program() -> PathBuf {
        let from_path = std::env::var_os("PATH")
            .map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
            .unwrap_or_default()
            .into_iter()
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join("git"));
        ["/opt/homebrew/bin/git", "/usr/local/bin/git"]
            .into_iter()
            .map(PathBuf::from)
            .chain(from_path)
            .chain(std::iter::once(PathBuf::from("/usr/bin/git")))
            .find(|candidate| candidate.is_file())
            .expect("an absolute git")
    }

    fn command(program: &Path, cwd: Option<&Path>) -> Command {
        let mut cmd = Command::new(program);
        cmd.arg("--version")
            .env("LC_ALL", "C")
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(cwd) = cwd {
            cmd.current_dir(cwd);
        }
        cmd
    }

    /// One admitted child, run to its end and reaped through its registration.
    fn spawn_admitted(program: &Path, cwd: Option<&Path>) -> io::Result<()> {
        let mut cmd = command(program, cwd);
        let (mut child, registration) =
            procguard::spawn(&mut cmd, "bench", waylode_lib::procguard::Ownership::Owned)?;
        let status = registration.reap(|| child.wait())?;
        assert!(status.success(), "git --version failed: {status}");
        Ok(())
    }

    /// The same child with no admission and no registration.
    fn spawn_bare(program: &Path, cwd: Option<&Path>) {
        let mut cmd = command(program, cwd);
        let status = cmd
            .spawn_locked()
            .expect("spawn")
            .wait()
            .expect("wait for the child");
        assert!(status.success(), "git --version failed: {status}");
    }

    fn plain_repo(path: &Path) {
        std::fs::create_dir_all(path).expect("create the fixture directory");
        git(path, &["init", "-q", "-b", "main"]);
        git(
            path,
            &["commit", "-q", "--allow-empty", "-m", "chore: fixture"],
        );
    }

    /// `count` registry entries, each shaped like the ones `git worktree add`
    /// writes that the inert test reads: a directory with a `gitdir` file.
    fn register_worktrees(repo: &Path, count: usize) {
        let registry = repo.join(".git/worktrees");
        for index in 0..count {
            let entry = registry.join(format!("w{index:04}"));
            std::fs::create_dir_all(&entry).expect("create a registry entry");
            std::fs::write(
                entry.join("gitdir"),
                format!("/nonexistent/bench/w{index:04}/.git\n"),
            )
            .expect("write gitdir");
        }
    }

    fn none() -> folder::Places {
        folder::Places::default()
    }

    /// Trusts `path` as a folder through the production path, with no place
    /// ruled out (the fixture lives in the system temporary directory, which a
    /// real folder grant refuses).
    fn trust_folder(path: &Path) {
        let text = path.to_str().expect("UTF-8");
        let preview = folder::inspect_with(text, &none()).expect("inspect the folder");
        folder::grant_confirmed_with(
            text,
            &preview.identity,
            GrantSource::Cli,
            &none(),
            &|_, _| true,
        )
        .expect("trust the folder");
    }

    fn build_fixtures(root: &Path) -> Vec<Fixture> {
        let mut fixtures = Vec::new();

        let granted = root.join("granted");
        plain_repo(&granted);
        trust_repo(&granted);
        fixtures.push(Fixture {
            label: "explicit grant".into(),
            cwd: Some(granted),
            expect: Expect::Scope(TrustScope::Repository),
            depth: 0,
            registry: 0,
        });

        for depth in [3usize, 8] {
            let folder_root = root.join(format!("folder-d{depth}"));
            let mut checkout = folder_root.clone();
            for level in 1..depth {
                checkout = checkout.join(format!("l{level}"));
            }
            checkout = checkout.join("repo");
            plain_repo(&checkout);
            trust_folder(&folder_root);
            fixtures.push(Fixture {
                label: format!("folder, depth {depth}"),
                cwd: Some(checkout),
                expect: Expect::Scope(TrustScope::Folder),
                depth: depth as u64,
                registry: 0,
            });
        }

        for worktrees in WORKTREE_SIZES {
            let repo = root.join(format!("inert-{worktrees}"));
            plain_repo(&repo);
            register_worktrees(&repo, worktrees);
            fixtures.push(Fixture {
                label: format!("inert, {worktrees} worktrees"),
                cwd: Some(repo),
                expect: Expect::Scope(TrustScope::Inert),
                depth: 0,
                registry: worktrees as u64,
            });
        }

        let refused = root.join("refused");
        plain_repo(&refused);
        let hook = refused.join(".git/hooks/pre-commit");
        std::fs::write(&hook, "#!/bin/sh\nexit 0\n").expect("write a hook");
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))
                .expect("make the hook executable");
        }
        fixtures.push(Fixture {
            label: "refused".into(),
            cwd: Some(refused),
            expect: Expect::Refused,
            depth: 0,
            registry: 0,
        });

        let bare_dir = root.join("no-repository");
        std::fs::create_dir_all(&bare_dir).expect("create a plain directory");
        fixtures.push(Fixture {
            label: "no repository".into(),
            cwd: Some(bare_dir),
            expect: Expect::NoRepository,
            depth: 0,
            registry: 0,
        });
        fixtures.push(Fixture {
            label: "no cwd".into(),
            cwd: None,
            expect: Expect::NoCwd,
            depth: 0,
            registry: 0,
        });
        fixtures
    }

    /// Aborts before any sample unless the fixture is what its row says it is.
    fn prove(program: &Path, fixture: &Fixture) {
        let cwd = fixture.cwd.as_deref();
        let outcome = spawn_admitted(program, cwd);
        match fixture.expect {
            Expect::Scope(scope) => {
                let preview = repository_trust::inspect(fixture.path())
                    .unwrap_or_else(|e| panic!("{}: inspect: {}", fixture.label, e.message()));
                assert_eq!(
                    preview.scope, scope,
                    "{}: the fixture's scope is not the one this row claims (not_inert: {:?})",
                    fixture.label, preview.not_inert
                );
                outcome.unwrap_or_else(|e| panic!("{}: spawn: {e}", fixture.label));
            }
            Expect::Refused => {
                let preview = repository_trust::inspect(fixture.path()).expect("inspect");
                assert_eq!(preview.scope, TrustScope::None, "{}", fixture.label);
                assert!(
                    preview.not_inert.is_some(),
                    "{}: refused fixture is inert, so this row would time a success",
                    fixture.label
                );
                let error = outcome.expect_err("a refused row must be refused");
                assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
                assert!(
                    repository_trust::refused(&error.to_string()),
                    "{}: refused for another reason: {error}",
                    fixture.label
                );
            }
            Expect::NoRepository => {
                assert!(
                    git_cli::find_git_root(fixture.cwd.as_deref().expect("cwd")).is_none(),
                    "{}: the directory is inside a repository",
                    fixture.label
                );
                outcome.unwrap_or_else(|e| panic!("{}: spawn: {e}", fixture.label));
            }
            Expect::NoCwd => outcome.unwrap_or_else(|e| panic!("{}: spawn: {e}", fixture.label)),
        }
    }

    fn spawn_case<'a>(name: String, program: &'a Path, fixture: &'a Fixture) -> Case<'a> {
        let case = Case::new(name, move || {
            let outcome = spawn_admitted(program, fixture.cwd.as_deref());
            match fixture.expect {
                Expect::Refused => assert!(outcome.is_err(), "a refused row was admitted"),
                _ => outcome.expect("an admitted row was refused"),
            }
            fixture.counters(Sample::default())
        });
        // A refusal starts no process, so its clock is the code's own; every
        // other spawn row's clock is mostly the OS starting `git`.
        if fixture.expect == Expect::Refused {
            case
        } else {
            case.ungated()
        }
    }

    /// `resolve_repo_git_safe`, with the Git processes one call starts counted
    /// from Git's own trace in an untimed pass and asserted equal to
    /// `launches`: the row proves which path it timed (the repository's files
    /// answering, or a `git rev-parse`) before any sample.
    fn resolve_case<'a>(name: String, fixture: &'a Fixture, launches: u64) -> Case<'a> {
        let resolve = move || {
            let resolved = git_cli::resolve_repo_git_safe(fixture.path())
                .unwrap_or_else(|e| panic!("{}: {}", fixture.label, e.message()));
            assert!(!resolved.is_bare, "{}: fixture is not bare", fixture.label);
        };
        let (_, started) = count_git_processes(resolve);
        assert_eq!(
            started, launches,
            "{}: resolve_repo_git_safe started {started} git processes, this row is about {launches}",
            fixture.label
        );
        Case::new(name, move || {
            resolve();
            fixture.counters(Sample::default().counter("git_processes", launches))
        })
        .ungated()
    }

    fn require_case<'a>(name: String, fixture: &'a Fixture) -> Case<'a> {
        Case::new(name, move || {
            let outcome = repository_trust::require_git_safe(Path::new(fixture.path()));
            match fixture.expect {
                Expect::Refused => {
                    let error = outcome.expect_err("a refused row was admitted");
                    assert!(repository_trust::refused(error.message()));
                }
                _ => outcome.unwrap_or_else(|e| panic!("{}: {}", fixture.label, e.message())),
            }
            fixture.counters(Sample::default())
        })
    }

    fn min_ns(row: &Row) -> f64 {
        row.min().as_secs_f64() * 1e9
    }

    /// `|A - B| / min(A, B)` of a null pair, as a percentage.
    fn spread_percent(pair: &[Row]) -> f64 {
        let (a, b) = (min_ns(&pair[0]), min_ns(&pair[1]));
        (a - b).abs() / a.min(b) * 100.0
    }

    pub fn main() {
        waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
        let mut report = Report::new("admission");
        let program = git_program();
        let temp = tempfile::tempdir().expect("temp dir");
        let root = temp.path().canonicalize().expect("canonical temp dir");
        let fixtures = build_fixtures(&root);
        for fixture in &fixtures {
            prove(&program, fixture);
        }
        let by = |label: &str| {
            fixtures
                .iter()
                .find(|f| f.label == label)
                .unwrap_or_else(|| panic!("no fixture {label}"))
        };
        report.note(format!(
            "subject: {} --version, stdio null; fixtures under a hermetic temp dir; the bare \
             Command rows run the same child through spawn_locked alone; trust store and HOME \
             are the bench harness's own",
            program.display()
        ));

        let samples = report.opts.samples(SPAWN_SAMPLES);
        let warmup = report.opts.warmup(WARMUP);

        // Spawn group, null pair first. The pair is the explicit-grant row
        // twice: same code, same fixture, so any gap is noise.
        let granted = by("explicit grant");
        let spawn_null = interleave(
            vec![
                spawn_case("null A: spawn, explicit grant".into(), &program, granted),
                spawn_case("null B: spawn, explicit grant".into(), &program, granted),
            ],
            samples,
            warmup,
        );
        let spawn_spread = spread_percent(&spawn_null);
        report.note(format!(
            "spawn null pair (identical code): min {:.3?} vs {:.3?}, spread {spawn_spread:.1}% of \
             min; a spawn-row difference smaller than this is noise",
            spawn_null[0].min(),
            spawn_null[1].min()
        ));
        report.extend(spawn_null);

        let mut spawn_cases = vec![Case::new("bare Command, cwd in a repository", || {
            spawn_bare(&program, granted.cwd.as_deref());
            Sample::default()
        })
        .ungated()];
        spawn_cases.push(
            Case::new("bare Command, no cwd", || {
                spawn_bare(&program, None);
                Sample::default()
            })
            .ungated(),
        );
        for fixture in &fixtures {
            spawn_cases.push(spawn_case(
                format!("spawn: {}", fixture.label),
                &program,
                fixture,
            ));
        }
        let spawn_rows = interleave(spawn_cases, samples, warmup);
        let bare_in_repo = min_ns(&spawn_rows[0]);
        let bare_no_cwd = min_ns(&spawn_rows[1]);
        for row in &spawn_rows[2..] {
            let baseline = if row.name.ends_with("no cwd") {
                bare_no_cwd
            } else {
                bare_in_repo
            };
            report.note(format!(
                "{}: min {:+.3}ms vs the bare Command (spawn null spread {spawn_spread:.1}% = \
                 {:.3}ms)",
                row.name,
                (min_ns(row) - baseline) / 1e6,
                baseline * spawn_spread / 100.0 / 1e6
            ));
        }
        report.extend(spawn_rows);

        // Evaluation group, null pair first.
        let evals = report.opts.samples(EVAL_SAMPLES);
        let eval_null = interleave(
            vec![
                require_case("null A: require_git_safe, explicit grant".into(), granted),
                require_case("null B: require_git_safe, explicit grant".into(), granted),
            ],
            evals,
            warmup,
        );
        let eval_spread = spread_percent(&eval_null);
        report.note(format!(
            "evaluation null pair (identical code): min {:.3?} vs {:.3?}, spread \
             {eval_spread:.1}% of min",
            eval_null[0].min(),
            eval_null[1].min()
        ));
        report.extend(eval_null);

        let mut eval_cases = Vec::new();
        for fixture in fixtures.iter().filter(|f| f.cwd.is_some()) {
            if matches!(fixture.expect, Expect::NoRepository) {
                continue;
            }
            eval_cases.push(require_case(
                format!("require_git_safe: {}", fixture.label),
                fixture,
            ));
        }
        let evaluation_rows = interleave(eval_cases, evals, warmup);
        report.extend(evaluation_rows);

        // One row still starts a process (the config the files cannot settle)
        // and the rest start none, but they share a group and the spawn sample
        // count so they are interleaved; the group has a null pair of its own.
        let resolve_null = interleave(
            vec![
                resolve_case(
                    "null A: resolve_repo_git_safe, explicit grant".into(),
                    granted,
                    RESOLVE_LAUNCHES,
                ),
                resolve_case(
                    "null B: resolve_repo_git_safe, explicit grant".into(),
                    granted,
                    RESOLVE_LAUNCHES,
                ),
            ],
            samples,
            warmup,
        );
        report.note(format!(
            "resolve null pair (identical code): min {:.3?} vs {:.3?}, spread {:.1}% of min",
            resolve_null[0].min(),
            resolve_null[1].min(),
            spread_percent(&resolve_null)
        ));
        report.extend(resolve_null);
        // A repository whose config the files cannot settle (`extensions.worktreeConfig`
        // may be overridden by `config.worktree`) is the one that still asks Git.
        let undecided = root.join("needs-git");
        plain_repo(&undecided);
        git(&undecided, &["config", "extensions.worktreeConfig", "true"]);
        trust_repo(&undecided);
        let undecided = Fixture {
            label: "explicit grant, config needs Git".into(),
            cwd: Some(undecided),
            expect: Expect::Scope(TrustScope::Repository),
            depth: 0,
            registry: 0,
        };
        prove(&program, &undecided);
        let mut resolve_cases: Vec<Case<'_>> = [
            "explicit grant",
            "inert, 0 worktrees",
            "inert, 4095 worktrees",
        ]
        .into_iter()
        .map(|label| {
            resolve_case(
                format!("resolve_repo_git_safe: {label}"),
                by(label),
                RESOLVE_LAUNCHES,
            )
        })
        .collect();
        resolve_cases.push(resolve_case(
            format!("resolve_repo_git_safe: {}", undecided.label),
            &undecided,
            1,
        ));
        report.extend(interleave(resolve_cases, samples, warmup));
        report.finish();
    }
}

#[cfg(unix)]
fn main() {
    bench::main();
}

#[cfg(not(unix))]
fn main() {
    // Inert admission and the pinned working directory are Unix mechanisms;
    // printing a row anyway would read like a measurement.
    println!("admission is measured on Unix; nothing to measure on this platform");
}
