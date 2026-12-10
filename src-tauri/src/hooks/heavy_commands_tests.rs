use super::*;

fn heavy(command: &str) -> Option<String> {
    classify(command).heavy.map(|hit| hit.label)
}

fn advised(command: &str) -> Vec<&'static str> {
    classify(command).advise.iter().map(|h| h.row.id).collect()
}

#[test]
fn every_heavy_command_the_table_names_is_heavy() {
    for (command, label) in [
        ("cargo build", "cargo build"),
        ("cargo b", "cargo b"),
        ("cargo check --all-targets", "cargo check"),
        ("cargo c", "cargo c"),
        ("cargo clippy --locked -- -D warnings", "cargo clippy"),
        ("cargo test --lib -- hooks::", "cargo test"),
        ("cargo t", "cargo t"),
        ("cargo bench", "cargo bench"),
        ("cargo nextest run", "cargo nextest"),
        ("cargo llvm-cov --lib", "cargo llvm-cov"),
        ("cargo doc --no-deps", "cargo doc"),
        ("cargo +nightly test", "cargo test"),
        ("/Users/x/.claude-bin/cargo test", "cargo test"),
        ("go build ./...", "go build"),
        ("go test ./pkg", "go test"),
        ("npm test", "npm test"),
        ("npm run test", "npm run test"),
        ("npm run test:browser", "npm run test:browser"),
        ("bun run ci:local", "bun run ci:local"),
        ("pnpm run test:unit", "pnpm run test:unit"),
        ("npm --prefix web test", "npm test"),
        ("vitest run src/a.test.ts", "vitest"),
        ("jest --runInBand", "jest"),
        ("node node_modules/vitest/vitest.mjs run x", "node"),
    ] {
        assert_eq!(heavy(command).as_deref(), Some(label), "{command}");
    }
}

#[test]
fn cheap_and_read_only_commands_are_not_heavy() {
    for command in [
        "cargo run",
        "cargo fmt",
        "cargo fmt --check",
        "cargo metadata --format-version 1",
        "cargo --version",
        "cargo",
        "cargo tree",
        "go version",
        "go env GOPATH",
        "go run main.go",
        "npm install",
        "npm run build",
        "npm run lint",
        "npm run dev",
        "git status",
        "git log --oneline",
        "ls -la",
        "rg cargo",
        "cat package.json",
        "echo done",
        "",
    ] {
        assert_eq!(heavy(command), None, "{command}");
    }
}

#[test]
fn it_sees_through_prefixes_chains_pipes_and_wrappers() {
    for command in [
        "FOO=1 cargo test",
        "FOO=1 BAR=2 cargo test",
        "env cargo test",
        "env -i FOO=1 cargo test",
        "env -u HOME cargo test",
        "cd src-tauri && cargo test",
        "cd src-tauri; cargo test",
        "false || cargo build",
        "ls | cargo test",
        "(cd a && (cargo test))",
        "echo a && echo b && { cargo clippy; }",
        "time cargo test",
        "nice -n 10 cargo bench",
        "nohup cargo build",
        "npx vitest run",
        "pnpm exec vitest run",
        "bun x vitest",
        "bash -c 'cargo test'",
        "sh -c \"cd x && cargo build\"",
        "echo $(cargo test)",
        "echo `cargo check`",
        "if cargo test; then echo ok; fi",
        "cargo test 2>&1 | tail -5",
    ] {
        assert!(heavy(command).is_some(), "{command}");
    }
}

#[test]
fn a_word_inside_a_quoted_string_is_not_a_program() {
    for command in [
        "echo \"cargo test\"",
        "echo 'cargo build && npm test'",
        "git commit -m \"run cargo test\"",
        "git commit -m 'go test ./...'",
        "printf '%s\\n' \"vitest\"",
        "echo cargo\\ test",
        "cat <<'EOF'\ncargo test\nEOF",
        "grep -n \"npm test\" README.md",
    ] {
        let found = classify(command);
        assert!(found.heavy.is_none(), "{command}: {:?}", found.heavy);
    }
}

#[test]
fn the_heavy_lane_holder_is_exempt_for_the_command_it_wraps_only() {
    // Relative or untrusted paths ending in `mac_heavy.sh` are never exempt:
    // they are treated as ordinary wrappers and their arguments are classified.
    for command in [
        "mac_heavy.sh cargo test",
        "./scripts/mac_heavy.sh cargo build",
        "cd x && mac_heavy.sh cargo test",
        "bash scripts/mac_heavy.sh cargo test",
        "MAC_HEAVY_LABEL=x mac_heavy.sh go test ./...",
        "/tmp/mac_heavy.sh cargo test",
        "sh /tmp/mac_heavy.sh cargo test",
        "sh -e /tmp/mac_heavy.sh cargo test",
    ] {
        assert!(
            heavy(command).is_some(),
            "untrusted mac_heavy.sh must still classify as heavy: {command}"
        );
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let serial = crate::test_support::env::env_serial();
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let xdg = home.join(".config");
        let trusted_dir = xdg.join("waylode").join("heavy-lane");
        std::fs::create_dir_all(&trusted_dir).unwrap();
        std::fs::set_permissions(&trusted_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let trusted = trusted_dir.join("mac_heavy.sh");
        std::fs::write(&trusted, "#!/bin/sh\nexec \"$@\"\n").unwrap();
        std::fs::set_permissions(&trusted, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Also place a trusted wrapper under $HOME/.local/bin so macOS (which
        // ignores XDG_CONFIG_HOME) and Linux both resolve a canonical trusted path.
        let local_bin = home.join(".local").join("bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        std::fs::set_permissions(&local_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let home_trusted = local_bin.join("mac_heavy.sh");
        std::fs::write(&home_trusted, "#!/bin/sh\nexec \"$@\"\n").unwrap();
        std::fs::set_permissions(&home_trusted, std::fs::Permissions::from_mode(0o755)).unwrap();

        let _env = crate::test_support::env::bind_env(&serial)
            .set("HOME", &home)
            .set("XDG_CONFIG_HOME", &xdg);

        let path = home_trusted.display();
        for command in [
            format!("{path} cargo test"),
            format!("cd x && {path} cargo test"),
            format!("sh {path} cargo test"),
            format!("bash {path} cargo test"),
            format!("MAC_HEAVY_LABEL=x {path} go test ./..."),
        ] {
            assert!(
                heavy(&command).is_none(),
                "trusted wrapper should be exempt: {command}"
            );
        }
        assert!(
            heavy(&format!("{path} cargo test && cargo build")).is_some(),
            "the second command is not the holder's"
        );

        // If the trusted path is swapped to a world-writable target, fail closed.
        let evil = root.path().join("evil_mac_heavy.sh");
        std::fs::write(&evil, "#!/bin/sh\nexec \"$@\"\n").unwrap();
        std::fs::set_permissions(&evil, std::fs::Permissions::from_mode(0o777)).unwrap();
        std::fs::remove_file(&home_trusted).unwrap();
        symlink(&evil, &home_trusted).unwrap();
        assert!(
            heavy(&format!("{path} cargo test")).is_some(),
            "symlink to world-writable file must not be exempt"
        );
        assert!(
            heavy(&format!("sh {path} cargo test")).is_some(),
            "sh invocation of symlink to world-writable file must not be exempt"
        );
    }
}

#[test]
fn advise_only_rows_name_the_commands_that_took_the_host_down() {
    assert_eq!(advised("grep -r foo ."), vec!["grep-recursive"]);
    assert_eq!(advised("grep -rn foo src"), vec!["grep-recursive"]);
    assert_eq!(advised("grep -R foo ."), vec!["grep-recursive"]);
    assert_eq!(
        advised("grep -r --exclude-dir=target -z foo ."),
        vec!["grep-recursive"],
        "-z is on its own enough"
    );
    assert_eq!(
        advised("grep -r --exclude-dir=target foo ."),
        Vec::<&str>::new()
    );
    assert_eq!(advised("grep foo file.txt"), Vec::<&str>::new());
    assert_eq!(advised("rg -uu foo"), vec!["rg-unrestricted"]);
    assert_eq!(advised("rg --no-ignore foo"), vec!["rg-unrestricted"]);
    assert_eq!(advised("rg -uu -g '!target*' foo"), Vec::<&str>::new());
    assert_eq!(advised("rg foo"), Vec::<&str>::new());
    assert_eq!(advised("go test ./..."), vec!["go-test-unbounded"]);
    assert_eq!(
        advised("go test -fuzz FuzzX ./pkg"),
        vec!["go-test-unbounded"]
    );
    assert_eq!(advised("go test -timeout 5m ./..."), Vec::<&str>::new());
    assert_eq!(advised("go test ./pkg"), Vec::<&str>::new());
    assert_eq!(
        advised("python3 train.py --epochs 3"),
        vec!["python-train-bench"]
    );
    assert_eq!(advised("python bench_gemm.py"), vec!["python-train-bench"]);
    assert_eq!(advised("python script.py"), Vec::<&str>::new());
    assert!(
        heavy("go test ./...").is_some() && heavy("rg -uu foo").is_none(),
        "advise-only rows are never heavy"
    );
}

#[test]
fn hostile_command_lines_neither_panic_nor_pretend() {
    // Unterminated quotes: nothing is claimed, and it is said the line was not read.
    for command in [
        "cargo test \"foo",
        "cargo test 'foo",
        "echo `cargo test",
        "echo $(cargo test",
    ] {
        let found = classify(command);
        assert!(found.heavy.is_none(), "{command}");
        assert!(found.unreadable, "{command}");
    }
    // 10 KB of arguments, then the command.
    let filler = "a".repeat(10_000);
    assert!(heavy(&format!("echo {filler}; cargo test")).is_some());
    assert!(heavy(&format!("echo {filler}")).is_none());
    assert!(heavy(&format!("cargo test {filler}")).is_some());
    // Past the size the lexer reads.
    let huge = format!("echo {}; cargo test", "a".repeat(300 * 1024));
    let found = classify(&huge);
    assert!(found.heavy.is_none() && found.unreadable);
    // Unicode: a lookalike is not cargo, and a real one next to it still is.
    assert!(heavy("cärgo test").is_none());
    assert!(heavy("echo \"cargo test ✓ 日本語\"; cargo build ✓").is_some());
    assert!(heavy("echo ✓✓✓ 🦀").is_none());
    // Deep nesting and bash -c chains stop at their bound instead of recursing.
    let nested = (0..10).fold("cargo test".to_string(), |inner, _| {
        format!("bash -c '{}'", inner.replace('\'', "'\\''"))
    });
    let _ = classify(&nested);
    // The label is bounded and printable whatever the verb.
    let label = heavy("cargo test").unwrap();
    assert!(label.chars().count() <= 48);
}

#[test]
fn the_prefilter_does_not_hide_a_row_from_the_table() {
    // Every program in the table is found by the cheap look at the raw line,
    // or a row would never fire.
    for row in ROWS {
        for program in row.programs {
            let name = program.trim_end_matches('*');
            assert!(names_a_program(&format!("x && {name} y")), "{}", row.id);
        }
    }
    assert!(!names_a_program("git status"));
    assert!(!names_a_program("echo hello"));
}

fn coverage(command: &str) -> Option<bool> {
    let classified = classify(command);
    classified.heavy.map(|_| classified.coverage_build)
}

#[test]
fn a_coverage_build_after_another_heavy_command_in_the_line_is_still_a_coverage_build() {
    for command in [
        "cargo check && cargo llvm-cov --lib",
        "cargo test --lib; cargo llvm-cov",
        "cargo build | cargo llvm-cov --no-report",
        "bash -c 'cargo check && cargo llvm-cov --lib'",
        "cargo llvm-cov --lib && cargo check",
    ] {
        assert_eq!(coverage(command), Some(true), "{command}");
    }
    assert_eq!(coverage("cargo check && cargo build"), Some(false));
}

#[test]
fn what_follows_double_dash_or_is_an_options_value_is_never_the_subcommand() {
    for command in [
        "cargo llvm-cov -- clean",
        "cargo llvm-cov --lib -- report",
        "cargo llvm-cov --test clean",
        "cargo llvm-cov --bin report",
        "cargo llvm-cov --exclude show-env",
        "cargo llvm-cov -p clean",
        "cargo llvm-cov --package report --lib",
        "cargo llvm-cov --features=clean",
        "cargo llvm-cov -F report",
        "cargo llvm-cov --bench show-env",
        "cargo llvm-cov --example clean",
        "cargo llvm-cov --exclude-from-test report",
        "cargo llvm-cov --jobs 4 --test clean",
        // An option this does not know may take a value: when in doubt it builds.
        "cargo llvm-cov --made-up-option clean",
        "cargo llvm-cov --target-dir clean",
    ] {
        assert_eq!(coverage(command), Some(true), "{command}");
    }
}

#[test]
fn the_documented_non_building_subcommands_stay_exempt_after_the_documented_options() {
    for command in [
        "cargo llvm-cov clean",
        "cargo llvm-cov report",
        "cargo llvm-cov show-env",
        "cargo llvm-cov --workspace clean",
        "cargo llvm-cov --manifest-path src-tauri/Cargo.toml report",
        "cargo llvm-cov --color never clean",
        "cargo llvm-cov --profile=dev report",
        "cargo llvm-cov -j4 clean",
        "cargo llvm-cov -Zbuild-std clean",
        "cargo llvm-cov --version",
        "cargo llvm-cov --help",
    ] {
        assert_eq!(heavy(command), None, "{command}");
    }
}

#[test]
fn a_clean_followed_by_a_build_is_still_heavy() {
    assert_eq!(
        heavy("cargo llvm-cov clean && cargo build").as_deref(),
        Some("cargo build")
    );
    assert_eq!(
        coverage("cargo llvm-cov clean && cargo llvm-cov --lib"),
        Some(true)
    );
}

#[test]
fn a_coverage_build_is_told_from_the_other_heavy_commands_through_wrappers_and_shells() {
    for command in [
        "cargo llvm-cov",
        "cargo llvm-cov --lib",
        "cargo llvm-cov nextest",
        "cargo llvm-cov --no-report --workspace",
        "cargo +nightly llvm-cov --manifest-path src-tauri/Cargo.toml --lib",
        "env CARGO_BUILD_JOBS=2 cargo llvm-cov --lib",
        "bash -c 'cd src-tauri && cargo llvm-cov --lib'",
        "/Users/x/.claude-bin/cargo llvm-cov",
    ] {
        assert_eq!(coverage(command), Some(true), "{command}");
    }
    for command in [
        "cargo test",
        "cargo build",
        "cargo test llvm-cov",
        "go test ./...",
    ] {
        assert_eq!(coverage(command), Some(false), "{command}");
    }
}

#[test]
fn llvm_cov_clean_report_and_show_env_build_nothing_and_are_not_heavy() {
    for command in [
        "cargo llvm-cov clean",
        "cargo llvm-cov clean --workspace",
        "cargo llvm-cov report --html",
        "cargo llvm-cov show-env --export-prefix",
        "cargo +nightly llvm-cov --manifest-path src-tauri/Cargo.toml clean",
        "bash -c 'cargo llvm-cov clean'",
    ] {
        assert_eq!(heavy(command), None, "{command}");
    }
    // A test filter that happens to be named like a subcommand still builds.
    assert_eq!(heavy("cargo test report").as_deref(), Some("cargo test"));
    assert_eq!(heavy("cargo test clean").as_deref(), Some("cargo test"));
}

#[test]
fn timeout_caffeinate_and_rustup_run_are_seen_through() {
    for command in [
        "timeout 10m cargo test",
        "timeout -k 5 -s TERM 10m cargo build",
        "caffeinate -i cargo test",
        "caffeinate -t 3600 cargo build",
        "caffeinate -dimsu -w 123 cargo test",
        "rustup run stable cargo test",
        "rustup run nightly-2026-01-01 cargo build",
        "timeout 5m caffeinate -i rustup run stable cargo test",
    ] {
        assert!(heavy(command).is_some(), "{command}");
    }
    for command in [
        "timeout 10m ls",
        "rustup update",
        "rustup run stable rustc -V",
    ] {
        assert_eq!(heavy(command), None, "{command}");
    }
}

#[test]
fn a_shell_with_option_clusters_before_dash_c_is_read() {
    for command in [
        "bash -o pipefail -c 'cargo test'",
        "bash -euo pipefail -c 'cargo test'",
        "zsh -e -o errexit -c 'cargo build'",
        "bash -lc 'cargo test'",
        "sh -ec 'cargo test'",
    ] {
        assert!(heavy(command).is_some(), "{command}");
    }
    assert_eq!(heavy("bash -o pipefail script.sh"), None);
}

#[test]
fn the_installed_binary_by_its_own_name_is_cargo_llvm_cov() {
    assert_eq!(coverage("cargo-llvm-cov llvm-cov --lib"), Some(true));
    assert_eq!(
        coverage("~/.cargo/bin/cargo-llvm-cov llvm-cov nextest"),
        Some(true)
    );
    assert_eq!(heavy("cargo-llvm-cov llvm-cov clean"), None);
    assert_eq!(heavy("cargo-llvm-cov llvm-cov --version"), None);
}

#[test]
fn rustflags_that_instrument_coverage_make_a_cargo_build_a_coverage_build() {
    for command in [
        "RUSTFLAGS=-Cinstrument-coverage cargo test",
        "RUSTFLAGS=\"-C instrument-coverage\" cargo build",
        "env RUSTFLAGS=-Cinstrument-coverage cargo test --lib",
        "CARGO_BUILD_JOBS=2 RUSTFLAGS='-C instrument-coverage -Dwarnings' cargo nextest run",
    ] {
        assert_eq!(coverage(command), Some(true), "{command}");
    }
    for command in [
        "RUSTFLAGS=-Dwarnings cargo test",
        "RUSTFLAGS=-Cinstrument-coverage cargo check",
        "cargo test",
    ] {
        assert_eq!(coverage(command), Some(false), "{command}");
    }
}

#[test]
fn clusters_of_plain_short_flags_do_not_hide_the_exempt_subcommand() {
    for command in [
        "cargo llvm-cov -vv clean",
        "cargo llvm-cov -qv report",
        "cargo llvm-cov -rv show-env",
    ] {
        assert_eq!(heavy(command), None, "{command}");
    }
    // A cluster that ends in an option taking a value is not read: a build.
    assert_eq!(coverage("cargo llvm-cov -vp clean"), Some(true));
}

#[test]
fn literal_absolute_build_directories_are_named_and_relative_ones_are_not() {
    let dirs = |command: &str| classify(command).build_dirs;
    assert_eq!(dirs("cargo build --target-dir /small/t"), ["/small/t"]);
    assert_eq!(dirs("cargo build --target-dir=/small/t"), ["/small/t"]);
    assert_eq!(dirs("CARGO_TARGET_DIR=/small/t cargo test"), ["/small/t"]);
    assert_eq!(
        dirs("env CARGO_TARGET_DIR=/small/t cargo test"),
        ["/small/t"]
    );
    assert_eq!(
        dirs("bash -c 'cargo test --target-dir /a' && cargo build --target-dir /b"),
        ["/a", "/b"]
    );
    assert!(dirs("cargo build --target-dir target").is_empty());
    assert!(dirs("CARGO_TARGET_DIR=\"$X/t\" cargo test").is_empty());
    assert!(dirs("cargo build").is_empty());
    // After a bare `--` the words are the test binary's.
    assert!(dirs("cargo test -- --target-dir /small/t").is_empty());
}

#[test]
fn the_underscore_spelling_of_instrument_coverage_counts_and_rustup_run_options_are_skipped() {
    for command in [
        "RUSTFLAGS=-Cinstrument_coverage cargo test",
        "RUSTFLAGS=\"-C instrument_coverage\" cargo build",
        "rustup run --install nightly cargo test",
    ] {
        assert!(heavy(command).is_some(), "{command}");
    }
    assert_eq!(
        coverage("RUSTFLAGS=-Cinstrument_coverage cargo test"),
        Some(true)
    );
    assert_eq!(
        coverage("RUSTFLAGS=\"-C instrument_coverage\" cargo build"),
        Some(true)
    );
    assert_eq!(
        coverage("rustup run --install nightly cargo test"),
        Some(false)
    );
    assert_eq!(heavy("rustup run --install nightly rustc -V"), None);
}

#[test]
fn cargo_install_rustc_miri_are_heavy() {
    // The verbs the slot-gate shim has always gated and this table lacked:
    // each one compiles a crate graph, so each one is a build.
    for (command, label) in [
        ("cargo install --path .", "cargo install"),
        ("cargo rustc --release -- --emit asm", "cargo rustc"),
        ("cargo rustdoc", "cargo rustdoc"),
        ("cargo fix --allow-dirty", "cargo fix"),
        ("cargo miri test", "cargo miri"),
        ("cargo mutants", "cargo mutants"),
        ("cargo fuzz run target", "cargo fuzz"),
        ("cargo d", "cargo d"),
        (
            "cargo --manifest-path src-tauri/Cargo.toml test",
            "cargo test",
        ),
        ("cargo --target-dir /tmp/t build", "cargo build"),
        ("cargo --color never check", "cargo check"),
    ] {
        assert_eq!(heavy(command).as_deref(), Some(label), "{command}");
    }
}

#[test]
fn cargo_run_and_clean_are_never_leased() {
    // `run` can start a server that never exits: it would hold a slot forever.
    // The rest build nothing.
    for (program, args) in [
        ("cargo", vec!["run"]),
        ("cargo", vec!["r", "--release"]),
        ("cargo", vec!["clean"]),
        ("cargo", vec!["fmt", "--check"]),
        ("cargo", vec!["metadata", "--format-version", "1"]),
        ("cargo", vec!["tree"]),
        ("cargo", vec!["--version"]),
        ("cargo", vec!["help", "test"]),
        ("cargo", vec![]),
        ("go", vec!["run", "main.go"]),
        ("go", vec!["env", "GOPATH"]),
        ("go", vec!["mod", "tidy"]),
        ("go", vec!["version"]),
    ] {
        let args: Vec<String> = args.into_iter().map(String::from).collect();
        assert!(!leased(program, &args), "{program} {args:?} must not lease");
    }
}

#[test]
fn a_build_by_argv_is_leased_whatever_path_named_the_program() {
    for (program, args) in [
        ("cargo", vec!["build", "--release"]),
        ("/Users/x/.cargo/bin/cargo", vec!["+nightly", "test"]),
        ("cargo", vec!["--manifest-path", "a/Cargo.toml", "clippy"]),
        ("cargo", vec!["install", "--path", "."]),
        ("go", vec!["test", "./..."]),
        ("go", vec!["-C", "sub", "build"]),
    ] {
        let args: Vec<String> = args.into_iter().map(String::from).collect();
        assert!(leased(program, &args), "{program} {args:?} must lease");
    }
    // Heavy, but not a lease row: a package script is not something this
    // wrapper is installed in front of, and a test runner has no slot.
    for (program, args) in [("npm", vec!["test"]), ("vitest", vec!["run"])] {
        let args: Vec<String> = args.into_iter().map(String::from).collect();
        assert!(
            classify_argv(program, &args).heavy.is_some(),
            "{program} stays heavy"
        );
        assert!(!leased(program, &args), "{program} has no lease row");
    }
}

#[test]
fn llvm_cov_report_clean_and_show_env_and_help_only_calls_are_never_leased() {
    // The owner's shim lets these straight through: they build nothing, and a
    // clean has to work on a full disk.
    for (program, args) in [
        ("cargo", vec!["llvm-cov", "report"]),
        (
            "cargo",
            vec!["+nightly", "llvm-cov", "clean", "--workspace"],
        ),
        ("cargo", vec!["llvm-cov", "show-env"]),
        ("cargo", vec!["build", "--help"]),
        ("cargo", vec!["test", "-h"]),
        ("go", vec!["build", "-h"]),
    ] {
        let args: Vec<String> = args.into_iter().map(String::from).collect();
        assert!(!leased(program, &args), "{program} {args:?} must not lease");
    }
    // A coverage run and a help flag meant for the test binary still build.
    for (program, args) in [
        ("cargo", vec!["llvm-cov", "--workspace"]),
        ("cargo", vec!["llvm-cov", "nextest"]),
        ("cargo", vec!["test", "--", "--help"]),
    ] {
        let args: Vec<String> = args.into_iter().map(String::from).collect();
        assert!(leased(program, &args), "{program} {args:?} must lease");
    }
}
