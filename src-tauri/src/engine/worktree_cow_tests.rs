//! Cross-platform tests for the pre-warmed CoW worktree template pool and
//! incremental `git diff-tree` delta materialization.
//!
//! On filesystems without native CoW (such as ext4 / overlayfs in Linux CI),
//! tests wrap `add_worktree` in `cow_clone::with_emulated_clone`, which exercises
//! the exact template pool, parallel file-walk cloning, and incremental delta
//! paths while preserving file mtimes so tests can assert that unchanged files
//! were cloned from the template rather than rewritten by full checkout.

use super::*;
use crate::engine::cow_clone::{with_emulated_clone, with_forced_byte_copy};
use crate::engine::worktree_template_pool::{
    acquire_template, apply_incremental_delta, clone_template_tree_into_worktree,
    compute_config_fingerprint, evict_all_templates_for_repo, list_templates_for_repo,
    parse_diff_tree_z, path_in_sparse_cone, prewarm_template, prune_stale_templates_best_effort,
    prune_stale_templates_for_repo, TemplatePoolConfig,
};
use crate::test_support::{git_in, trust_repo};
use std::time::{Duration, SystemTime};

/// Tracked files that have no conversion attributes.
const PLAIN_FILES: &[&str] = &[".gitattributes", "plain.txt", "sub/plain2.rs"];
/// Tracked files whose checked-out bytes depend on CRLF, smudge filter, ident,
/// or working-tree-encoding.
const CONVERTED_FILES: &[&str] = &["run.bat", "doc.filt", "a.id", "w.enc"];

fn old_time() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000)
}

fn set_mtime(path: &Path) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(old_time())
        .unwrap();
}

fn mtime(path: &Path) -> SystemTime {
    std::fs::metadata(path).unwrap().modified().unwrap()
}

fn utf16le(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn repo_with_attributes(sandbox: &Path) -> PathBuf {
    let main = sandbox.join("main");
    std::fs::create_dir_all(main.join("sub")).unwrap();
    git_in(&main, &["init", "-b", "main"]);
    git_in(&main, &["config", "filter.up.clean", "tr A-Z a-z"]);
    git_in(&main, &["config", "filter.up.smudge", "tr a-z A-Z"]);
    trust_repo(&main);
    std::fs::write(
        main.join(".gitattributes"),
        "* text=auto eol=lf\n*.bat text eol=crlf\n*.filt filter=up\n*.id ident\n\
         *.enc text working-tree-encoding=UTF-16LE eol=lf\n",
    )
    .unwrap();
    std::fs::write(main.join("plain.txt"), "alpha\nbeta\n").unwrap();
    std::fs::write(main.join("sub/plain2.rs"), "fn main() {}\n").unwrap();
    std::fs::write(main.join("run.bat"), "echo hi\n").unwrap();
    std::fs::write(main.join("doc.filt"), "Hello\n").unwrap();
    std::fs::write(main.join("a.id"), "$Id$\n").unwrap();
    std::fs::write(main.join("w.enc"), utf16le("h\u{e9}llo\n")).unwrap();
    git_in(&main, &["add", "."]);
    git_in(&main, &["commit", "-m", "initial"]);
    main
}

fn assert_clean_worktree(wt: &Path) {
    let diff = crate::engine::git_cli::git_captured(wt, &["diff-files", "--name-only", "-z"])
        .expect("git diff-files");
    assert_eq!(diff.status_code, 0);
    assert!(
        diff.stdout.is_empty(),
        "expected zero git diff-files drift in {}, got {:?}",
        wt.display(),
        String::from_utf8_lossy(&diff.stdout)
    );
    let status =
        crate::engine::git_cli::git_captured(wt, &["status", "--porcelain"]).expect("git status");
    assert!(
        status.stdout.is_empty(),
        "expected clean worktree {}, got {:?}",
        wt.display(),
        String::from_utf8_lossy(&status.stdout)
    );
}

#[test]
fn template_pool_handles_attributes_filters_encodings_and_matches_plain_checkout() {
    with_emulated_clone(|| {
        let sandbox = tempfile::TempDir::new().unwrap();
        let main = repo_with_attributes(sandbox.path());

        let oracle = sandbox.path().join("oracle");
        git_in(
            &main,
            &["worktree", "add", "-b", "oracle", oracle.to_str().unwrap()],
        );

        let lane1 = sandbox.path().join("lane1");
        add_worktree(
            main.to_str().unwrap(),
            lane1.to_str().unwrap(),
            Some("lane1"),
            None,
            false,
        )
        .expect("add_worktree lane1");

        // Verify template was created inside `$GIT_COMMON_DIR/waylode-templates`
        // and is NOT listed in `git worktree list`.
        let templates = list_templates_for_repo(&main).unwrap();
        assert_eq!(templates.len(), 1, "one template should be cached");
        let wt_list = git_text(&main, &["worktree", "list", "--porcelain"]).unwrap();
        assert!(
            !wt_list.contains("waylode-templates"),
            "template directories must be excluded from git worktree list: {wt_list}"
        );

        // Age every file in the cached template tree, then create lane2 and confirm
        // EVERY file (including converted ones!) is cloned directly from the template
        // without re-running filters or hash-object.
        let common = crate::engine::git_cli::resolve_git_common_dir(&main).unwrap();
        let tpl_tree = common
            .join("waylode-templates")
            .join(&templates[0].key)
            .join("tree");
        for rel in PLAIN_FILES.iter().chain(CONVERTED_FILES) {
            set_mtime(&tpl_tree.join(rel));
        }

        let lane2 = sandbox.path().join("lane2");
        add_worktree(
            main.to_str().unwrap(),
            lane2.to_str().unwrap(),
            Some("lane2"),
            None,
            false,
        )
        .expect("add_worktree lane2");

        for lane in [&lane1, &lane2] {
            for rel in PLAIN_FILES.iter().chain(CONVERTED_FILES) {
                assert_eq!(
                    std::fs::read(lane.join(rel)).unwrap(),
                    std::fs::read(oracle.join(rel)).unwrap(),
                    "{rel} must be byte-identical to plain `git worktree add`"
                );
            }
            assert_clean_worktree(lane);
        }

        for rel in PLAIN_FILES.iter().chain(CONVERTED_FILES) {
            assert_eq!(
                mtime(&lane2.join(rel)),
                old_time(),
                "{rel} should be cloned from the clean template tree"
            );
        }
    });
}

#[test]
fn autocrlf_true_and_config_change_invalidate_and_rebuild_template() {
    with_emulated_clone(|| {
        let sandbox = tempfile::TempDir::new().unwrap();
        let main = sandbox.path().join("main");
        std::fs::create_dir_all(&main).unwrap();
        git_in(&main, &["init", "-b", "main"]);
        trust_repo(&main);
        std::fs::write(main.join("a.txt"), "one\ntwo\n").unwrap();
        git_in(&main, &["add", "."]);
        git_in(&main, &["commit", "-m", "initial"]);

        let common = crate::engine::git_cli::resolve_git_common_dir(&main).unwrap();
        let fp_lf = compute_config_fingerprint(&main, &common).unwrap();

        let lane_lf = sandbox.path().join("lane-lf");
        add_worktree(
            main.to_str().unwrap(),
            lane_lf.to_str().unwrap(),
            Some("lane-lf"),
            None,
            false,
        )
        .unwrap();
        assert_eq!(std::fs::read(lane_lf.join("a.txt")).unwrap(), b"one\ntwo\n");
        assert_clean_worktree(&lane_lf);

        // Switch core.autocrlf = true -> fingerprint must change and template must rebuild.
        git_in(&main, &["config", "core.autocrlf", "true"]);
        let fp_crlf = compute_config_fingerprint(&main, &common).unwrap();
        assert_ne!(
            fp_lf, fp_crlf,
            "core.autocrlf change must alter config fingerprint"
        );

        let oracle = sandbox.path().join("oracle");
        git_in(
            &main,
            &["worktree", "add", "-b", "oracle", oracle.to_str().unwrap()],
        );

        let lane_crlf = sandbox.path().join("lane-crlf");
        add_worktree(
            main.to_str().unwrap(),
            lane_crlf.to_str().unwrap(),
            Some("lane-crlf"),
            None,
            false,
        )
        .unwrap();
        assert_eq!(
            std::fs::read(lane_crlf.join("a.txt")).unwrap(),
            std::fs::read(oracle.join("a.txt")).unwrap()
        );
        assert_eq!(
            std::fs::read(lane_crlf.join("a.txt")).unwrap(),
            b"one\r\ntwo\r\n"
        );
        assert_clean_worktree(&lane_crlf);

        // Rebuilding the `refs/heads/main` template with the new fingerprint
        // automatically retires the stale LF-fingerprint template.
        let after_rebuild = list_templates_for_repo(&main).unwrap();
        assert_eq!(after_rebuild.len(), 1);
        assert_eq!(after_rebuild[0].config_fingerprint, fp_crlf);

        // Changing config again without creating a worktree leaves the CRLF
        // template stale until `prune_stale_templates_for_repo` sweeps it.
        git_in(&main, &["config", "core.autocrlf", "false"]);
        let pruned = prune_stale_templates_for_repo(&main, &TemplatePoolConfig::default()).unwrap();
        assert_eq!(pruned, 1, "stale fingerprint template should be pruned");
        assert!(list_templates_for_repo(&main).unwrap().is_empty());
    });
}

#[test]
fn heavily_modified_primary_working_tree_still_clones_from_clean_template_pool() {
    with_emulated_clone(|| {
        let sandbox = tempfile::TempDir::new().unwrap();
        let main = sandbox.path().join("main");
        std::fs::create_dir_all(&main).unwrap();
        git_in(&main, &["init", "-b", "main"]);
        trust_repo(&main);

        for i in 0..40 {
            std::fs::write(
                main.join(format!("file_{i:02}.txt")),
                format!("clean-{i}\n"),
            )
            .unwrap();
        }
        git_in(&main, &["add", "."]);
        git_in(&main, &["commit", "-m", "initial"]);

        // Heavily dirty the primary working tree: overwrite every tracked file,
        // delete some, and add untracked junk.
        for i in 0..30 {
            std::fs::write(
                main.join(format!("file_{i:02}.txt")),
                format!("DIRTY-{i}\n"),
            )
            .unwrap();
        }
        for i in 30..40 {
            std::fs::remove_file(main.join(format!("file_{i:02}.txt"))).unwrap();
        }
        std::fs::write(main.join("untracked_wip.txt"), "wip\n").unwrap();

        // Warm template + create first lane from dirty primary repo.
        let lane1 = sandbox.path().join("lane1");
        add_worktree(
            main.to_str().unwrap(),
            lane1.to_str().unwrap(),
            Some("agent/clean-1"),
            Some("main"),
            false,
        )
        .expect("lane1");

        // Age files in the template tree and spawn lane2; verify every file comes
        // from the clean template (not the dirty main checkout).
        let templates = list_templates_for_repo(&main).unwrap();
        assert_eq!(templates.len(), 1);
        let common = crate::engine::git_cli::resolve_git_common_dir(&main).unwrap();
        let tpl_tree = common
            .join("waylode-templates")
            .join(&templates[0].key)
            .join("tree");
        for i in 0..40 {
            set_mtime(&tpl_tree.join(format!("file_{i:02}.txt")));
        }

        let lane2 = sandbox.path().join("lane2");
        add_worktree(
            main.to_str().unwrap(),
            lane2.to_str().unwrap(),
            Some("agent/clean-2"),
            Some("main"),
            false,
        )
        .expect("lane2");

        for lane in [&lane1, &lane2] {
            assert!(!lane.join("untracked_wip.txt").exists());
            for i in 0..40 {
                assert_eq!(
                    std::fs::read_to_string(lane.join(format!("file_{i:02}.txt"))).unwrap(),
                    format!("clean-{i}\n")
                );
            }
            assert_clean_worktree(lane);
        }
        for i in 0..40 {
            assert_eq!(
                mtime(&lane2.join(format!("file_{i:02}.txt"))),
                old_time(),
                "unchanged file_{i:02}.txt must be cloned from clean template"
            );
        }
    });
}

#[test]
fn over_512_diverged_files_and_existing_branch_use_delta_checkout_without_full_overwrite() {
    with_emulated_clone(|| {
        let sandbox = tempfile::TempDir::new().unwrap();
        let main = sandbox.path().join("main");
        std::fs::create_dir_all(&main).unwrap();
        git_in(&main, &["init", "-b", "main"]);
        trust_repo(&main);

        // 100 unchanged files + 600 files that will diverge on `pr/big`.
        for i in 0..100 {
            std::fs::write(
                main.join(format!("unchanged_{i:03}.txt")),
                format!("keep-{i}\n"),
            )
            .unwrap();
        }
        for i in 0..600 {
            std::fs::write(
                main.join(format!("diverged_{i:03}.txt")),
                format!("base-{i}\n"),
            )
            .unwrap();
        }
        git_in(&main, &["add", "."]);
        git_in(&main, &["commit", "-m", "base"]);

        // Pre-warm the `main` template and age every file in it.
        let main_oid = git_text(&main, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let lease = prewarm_template(
            &main,
            &main_oid,
            Some("refs/heads/main"),
            &TemplatePoolConfig::default(),
        )
        .unwrap();
        for i in 0..100 {
            set_mtime(&lease.tree_path.join(format!("unchanged_{i:03}.txt")));
        }
        for i in 0..600 {
            set_mtime(&lease.tree_path.join(format!("diverged_{i:03}.txt")));
        }
        drop(lease);

        // Create an existing branch `pr/big` modifying 550 files, deleting 50, adding 20.
        git_in(&main, &["checkout", "-b", "pr/big"]);
        for i in 0..550 {
            std::fs::write(
                main.join(format!("diverged_{i:03}.txt")),
                format!("updated-{i}\n"),
            )
            .unwrap();
        }
        for i in 550..600 {
            std::fs::remove_file(main.join(format!("diverged_{i:03}.txt"))).unwrap();
        }
        for i in 0..20 {
            std::fs::write(main.join(format!("added_{i:02}.txt")), format!("new-{i}\n")).unwrap();
        }
        git_in(&main, &["add", "-A"]);
        git_in(&main, &["commit", "-m", "diverge 620 files"]);
        git_in(&main, &["checkout", "main"]);

        // Check out the EXISTING branch `pr/big` (`new_branch = None`, `detach = false`).
        let pr_wt = sandbox.path().join("pr-big-wt");
        add_worktree(
            main.to_str().unwrap(),
            pr_wt.to_str().unwrap(),
            None,
            Some("pr/big"),
            false,
        )
        .expect("existing branch checkout with >512 diverged files");

        assert_clean_worktree(&pr_wt);
        // Unchanged files MUST still carry the template's old_time() (no 512-file full overwrite!).
        for i in 0..100 {
            assert_eq!(
                mtime(&pr_wt.join(format!("unchanged_{i:03}.txt"))),
                old_time(),
                "unchanged_{i:03}.txt must preserve CoW clone from template"
            );
        }
        for i in 0..550 {
            assert_eq!(
                std::fs::read_to_string(pr_wt.join(format!("diverged_{i:03}.txt"))).unwrap(),
                format!("updated-{i}\n")
            );
        }
        for i in 550..600 {
            assert!(
                !pr_wt.join(format!("diverged_{i:03}.txt")).exists(),
                "deleted diverged_{i:03}.txt must be removed"
            );
        }
        for i in 0..20 {
            assert_eq!(
                std::fs::read_to_string(pr_wt.join(format!("added_{i:02}.txt"))).unwrap(),
                format!("new-{i}\n")
            );
        }
    });
}

#[test]
fn gitmodules_repo_with_gitlinks_reuses_template_and_skips_160000_entries() {
    with_emulated_clone(|| {
        let sandbox = tempfile::TempDir::new().unwrap();
        let sub = sandbox.path().join("submod-src");
        std::fs::create_dir_all(&sub).unwrap();
        git_in(&sub, &["init", "-b", "main"]);
        std::fs::write(sub.join("s.txt"), "sub-v1\n").unwrap();
        git_in(&sub, &["add", "."]);
        git_in(&sub, &["commit", "-m", "sub v1"]);
        let sub_oid_1 = git_text(&sub, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        std::fs::write(sub.join("s.txt"), "sub-v2\n").unwrap();
        git_in(&sub, &["add", "."]);
        git_in(&sub, &["commit", "-m", "sub v2"]);
        let sub_oid_2 = git_text(&sub, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let main = sandbox.path().join("main");
        std::fs::create_dir_all(&main).unwrap();
        git_in(&main, &["init", "-b", "main"]);
        trust_repo(&main);
        std::fs::write(main.join("keep.txt"), "root\n").unwrap();
        std::fs::write(
            main.join(".gitmodules"),
            "[submodule \"deps/sub\"]\n\tpath = deps/sub\n\turl = ../submod-src\n",
        )
        .unwrap();
        git_in(&main, &["add", "."]);
        git_in(
            &main,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{sub_oid_1},deps/sub"),
            ],
        );
        git_in(&main, &["commit", "-m", "base with gitlink"]);

        let base_oid = git_text(&main, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let lease = prewarm_template(
            &main,
            &base_oid,
            Some("refs/heads/main"),
            &TemplatePoolConfig::default(),
        )
        .unwrap();
        set_mtime(&lease.tree_path.join("keep.txt"));
        drop(lease);

        // Advance gitlink on a feature branch.
        git_in(&main, &["checkout", "-b", "feat/bump-sub"]);
        git_in(
            &main,
            &[
                "update-index",
                "--cacheinfo",
                &format!("160000,{sub_oid_2},deps/sub"),
            ],
        );
        std::fs::write(main.join("extra.txt"), "extra\n").unwrap();
        git_in(&main, &["add", "extra.txt"]);
        git_in(&main, &["commit", "-m", "bump gitlink"]);
        git_in(&main, &["checkout", "main"]);

        let wt = sandbox.path().join("wt-sub");
        add_worktree(
            main.to_str().unwrap(),
            wt.to_str().unwrap(),
            None,
            Some("feat/bump-sub"),
            false,
        )
        .expect("gitmodules worktree");

        assert_eq!(mtime(&wt.join("keep.txt")), old_time());
        assert_eq!(
            std::fs::read_to_string(wt.join("extra.txt")).unwrap(),
            "extra\n"
        );
        assert!(wt.join("deps/sub").is_dir());
        assert_clean_worktree(&wt);
    });
}

#[test]
fn sparse_cone_worktree_clones_only_cone_from_template_and_applies_deltas() {
    with_emulated_clone(|| {
        let sandbox = tempfile::TempDir::new().unwrap();
        let main = sandbox.path().join("main");
        std::fs::create_dir_all(main.join("src/api")).unwrap();
        std::fs::create_dir_all(main.join("src/ui")).unwrap();
        std::fs::create_dir_all(main.join("docs")).unwrap();
        git_in(&main, &["init", "-b", "main"]);
        trust_repo(&main);

        std::fs::write(main.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        std::fs::write(main.join("src/lib.rs"), "pub mod api;\n").unwrap();
        std::fs::write(main.join("src/api/handler.rs"), "pub fn handle() {}\n").unwrap();
        std::fs::write(main.join("src/api/keep.rs"), "pub fn keep() {}\n").unwrap();
        std::fs::write(main.join("src/ui/view.rs"), "pub fn view() {}\n").unwrap();
        std::fs::write(main.join("docs/guide.md"), "# Guide\n").unwrap();
        git_in(&main, &["add", "."]);
        git_in(&main, &["commit", "-m", "base"]);

        let base_oid = git_text(&main, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let lease = prewarm_template(
            &main,
            &base_oid,
            Some("refs/heads/main"),
            &TemplatePoolConfig::default(),
        )
        .unwrap();
        set_mtime(&lease.tree_path.join("Cargo.toml"));
        set_mtime(&lease.tree_path.join("src/lib.rs"));
        set_mtime(&lease.tree_path.join("src/api/keep.rs"));
        drop(lease);

        // Diverge a branch both inside and outside the sparse cone.
        git_in(&main, &["checkout", "-b", "feat/api"]);
        std::fs::write(
            main.join("src/api/handler.rs"),
            "pub fn handle() { /* v2 */ }\n",
        )
        .unwrap();
        std::fs::write(main.join("docs/guide.md"), "# Guide v2\n").unwrap();
        git_in(&main, &["add", "."]);
        git_in(&main, &["commit", "-m", "update api and docs"]);
        git_in(&main, &["checkout", "main"]);

        let wt = sandbox.path().join("sparse-wt");
        let created = add_sparse_worktree_zero_copy(
            main.to_str().unwrap(),
            wt.to_str().unwrap(),
            "lane/api",
            Some("feat/api"),
            &["src/api".to_string()],
            false,
            &mut |_| Ok(()),
        )
        .expect("sparse worktree");

        assert_eq!(Path::new(&created.path), wt.as_path());
        assert!(wt.join("Cargo.toml").is_file());
        assert!(wt.join("src/lib.rs").is_file());
        assert!(wt.join("src/api/keep.rs").is_file());
        assert_eq!(
            std::fs::read_to_string(wt.join("src/api/handler.rs")).unwrap(),
            "pub fn handle() { /* v2 */ }\n"
        );
        // Out-of-cone directories must NOT be materialized.
        assert!(!wt.join("docs").exists());
        assert!(!wt.join("src/ui").exists());
        // Unchanged in-cone files must preserve cloned mtime.
        assert_eq!(mtime(&wt.join("Cargo.toml")), old_time());
        assert_eq!(mtime(&wt.join("src/lib.rs")), old_time());
        assert_eq!(mtime(&wt.join("src/api/keep.rs")), old_time());
        assert_clean_worktree(&wt);
    });
}

#[test]
fn parallel_add_worktree_calls_succeed_concurrently_without_blocking_materialization() {
    let sandbox = tempfile::TempDir::new().unwrap();
    let main = sandbox.path().join("main");
    std::fs::create_dir_all(&main).unwrap();
    git_in(&main, &["init", "-b", "main"]);
    trust_repo(&main);

    for i in 0..50 {
        std::fs::write(main.join(format!("f_{i:02}.txt")), format!("content-{i}\n")).unwrap();
    }
    git_in(&main, &["add", "."]);
    git_in(&main, &["commit", "-m", "initial"]);

    // Pre-warm template once so all threads clone concurrently.
    let oid = git_text(&main, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();
    let _lease = prewarm_template(
        &main,
        &oid,
        Some("refs/heads/main"),
        &TemplatePoolConfig::default(),
    )
    .unwrap();
    drop(_lease);

    let main_str = main.to_str().unwrap().to_string();
    let base_dir = sandbox.path().to_path_buf();

    let handles: Vec<_> = (0..8)
        .map(|idx| {
            let repo = main_str.clone();
            let wt = base_dir.join(format!("concurrent-{idx}"));
            let branch = format!("agent/concurrent-{idx}");
            std::thread::spawn(move || {
                with_emulated_clone(|| {
                    add_worktree(
                        &repo,
                        wt.to_str().unwrap(),
                        Some(&branch),
                        Some("main"),
                        false,
                    )
                    .expect("concurrent add_worktree");
                    assert_clean_worktree(&wt);
                    assert_eq!(
                        std::fs::read_to_string(wt.join("f_00.txt")).unwrap(),
                        "content-0\n"
                    );
                });
            })
        })
        .collect();

    for h in handles {
        h.join().expect("worker thread panicked");
    }
}

#[test]
fn pool_lru_cap_disk_budget_ref_advance_and_repo_close_eviction() {
    let sandbox = tempfile::TempDir::new().unwrap();
    let main = sandbox.path().join("main");
    std::fs::create_dir_all(&main).unwrap();
    git_in(&main, &["init", "-b", "main"]);
    trust_repo(&main);

    let mut oids = Vec::new();
    for i in 0..4 {
        std::fs::write(main.join("data.bin"), vec![b'a' + i as u8; 4096]).unwrap();
        git_in(&main, &["add", "."]);
        git_in(&main, &["commit", "-m", &format!("c{i}")]);
        oids.push(
            git_text(&main, &["rev-parse", "HEAD"])
                .unwrap()
                .trim()
                .to_string(),
        );
    }

    let common = crate::engine::git_cli::resolve_git_common_dir(&main).unwrap();
    let cap_cfg = TemplatePoolConfig {
        max_templates_per_repo: 2,
        max_pool_bytes: 10 * 1024 * 1024,
        min_free_disk_bytes: 0,
    };

    // Build 3 distinct commit templates -> cap of 2 evicts the oldest (oids[0]).
    for oid in &oids[0..3] {
        let lease = prewarm_template(&main, oid, None, &cap_cfg).unwrap();
        drop(lease);
        std::thread::sleep(Duration::from_millis(5));
    }
    let entries = list_templates_for_repo(&main).unwrap();
    assert_eq!(entries.len(), 2, "pool must respect max_templates_per_repo");
    assert!(
        !entries.iter().any(|e| e.commit_oid == oids[0]),
        "oldest LRU template should have been evicted"
    );

    // Byte budget cap of 5000 bytes allows at most 1 template (each is 4096 bytes).
    let byte_cfg = TemplatePoolConfig {
        max_templates_per_repo: 4,
        max_pool_bytes: 5000,
        min_free_disk_bytes: 0,
    };
    let lease = prewarm_template(&main, &oids[3], Some("refs/heads/main"), &byte_cfg).unwrap();
    drop(lease);
    let entries = list_templates_for_repo(&main).unwrap();
    assert_eq!(entries.len(), 1, "disk budget must evict older templates");
    assert_eq!(entries[0].commit_oid, oids[3]);

    // Advance `main` to a new commit; pruning on repo close removes the stale `refs/heads/main` template.
    std::fs::write(main.join("data.bin"), vec![b'z'; 4096]).unwrap();
    git_in(&main, &["add", "."]);
    git_in(&main, &["commit", "-m", "c4"]);
    prune_stale_templates_best_effort(main.to_str().unwrap());
    assert!(
        list_templates_for_repo(&main).unwrap().is_empty(),
        "stale template for advanced refs/heads/main must be pruned on repo close"
    );

    // Failed template build (impossible disk floor) returns Err without breaking `add_worktree` fallback.
    let impossible_cfg = TemplatePoolConfig {
        max_templates_per_repo: 2,
        max_pool_bytes: 1024,
        min_free_disk_bytes: u64::MAX,
    };
    assert!(
        acquire_template(&main, &common, &oids[3], None, false, &impossible_cfg).is_err(),
        "disk floor violation must fail template build"
    );

    // Forced byte-copy fallback still succeeds cleanly via plain Git checkout.
    with_forced_byte_copy(|| {
        let fallback_wt = sandbox.path().join("fallback-wt");
        add_worktree(
            main.to_str().unwrap(),
            fallback_wt.to_str().unwrap(),
            Some("feat/fallback"),
            None,
            false,
        )
        .expect("fallback add_worktree must succeed");
        assert_clean_worktree(&fallback_wt);
    });

    let _ = evict_all_templates_for_repo(&main);
}

#[test]
fn parse_diff_tree_z_and_sparse_cone_matching() {
    let raw = b":100644 100644 aaa bbb M\0src/a.rs\0\
                :100644 000000 ccc 000 D\0old/file.txt\0\
                :000000 100755 000 ddd A\0scripts/run.sh\0\
                :160000 160000 eee fff M\0deps/sub\0";
    let parsed = parse_diff_tree_z(raw);
    assert_eq!(parsed.len(), 4);
    assert_eq!(parsed[0].status, 'M');
    assert_eq!(parsed[0].path, "src/a.rs");
    assert_eq!(parsed[1].status, 'D');
    assert_eq!(parsed[1].path, "old/file.txt");
    assert_eq!(parsed[2].status, 'A');
    assert_eq!(parsed[2].new_mode, "100755");
    assert_eq!(parsed[3].old_mode, "160000");
    assert_eq!(parsed[3].new_mode, "160000");

    let cones = vec!["src/api".to_string(), "docs".to_string()];
    assert!(path_in_sparse_cone("Cargo.toml", &cones));
    assert!(path_in_sparse_cone("src/lib.rs", &cones));
    assert!(path_in_sparse_cone("src/api/mod.rs", &cones));
    assert!(path_in_sparse_cone("src/api/v1/routes.rs", &cones));
    assert!(path_in_sparse_cone("docs/readme.md", &cones));
    assert!(!path_in_sparse_cone("src/ui/app.rs", &cones));
    assert!(!path_in_sparse_cone("other/file.txt", &cones));
}

#[cfg(unix)]
#[test]
fn a_repository_with_a_post_checkout_hook_gets_it_run_by_plain_git() {
    use std::os::unix::fs::PermissionsExt;
    with_emulated_clone(|| {
        let sandbox = tempfile::TempDir::new().unwrap();
        let main = sandbox.path().join("main");
        std::fs::create_dir_all(&main).unwrap();
        git_in(&main, &["init", "-b", "main"]);
        trust_repo(&main);
        std::fs::write(main.join("a.txt"), "a\n").unwrap();
        git_in(&main, &["add", "."]);
        git_in(&main, &["commit", "-m", "initial"]);
        let marker = sandbox.path().join("hook-ran");
        let hook = main.join(".git/hooks/post-checkout");
        std::fs::write(
            &hook,
            format!("#!/bin/sh\necho ran > '{}'\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

        let lane = sandbox.path().join("lane");
        add_worktree(
            main.to_str().unwrap(),
            lane.to_str().unwrap(),
            Some("lane"),
            None,
            false,
        )
        .expect("add_worktree");

        assert!(
            marker.exists(),
            "`git worktree add --no-checkout` skips post-checkout, so the template clone path must not be taken"
        );
        assert_eq!(std::fs::read(lane.join("a.txt")).unwrap(), b"a\n");
    });
}

#[cfg(unix)]
#[test]
fn a_post_checkout_hook_defined_in_git_config_is_run_by_plain_git() {
    with_emulated_clone(|| {
        let sandbox = tempfile::TempDir::new().unwrap();
        let main = sandbox.path().join("main");
        std::fs::create_dir_all(&main).unwrap();
        git_in(&main, &["init", "-b", "main"]);
        trust_repo(&main);
        std::fs::write(main.join("a.txt"), "a\n").unwrap();
        git_in(&main, &["add", "."]);
        git_in(&main, &["commit", "-m", "initial"]);
        let marker = sandbox.path().join("hook-ran");
        git_in(
            &main,
            &[
                "config",
                "hook.mark.command",
                &format!("echo ran > '{}'", marker.display()),
            ],
        );
        git_in(&main, &["config", "hook.mark.event", "post-checkout"]);
        let listed =
            crate::engine::git_cli::git_captured(&main, &["hook", "list", "post-checkout"])
                .unwrap();
        if listed.status_code != 0 {
            return;
        }

        let lane = sandbox.path().join("lane");
        add_worktree(
            main.to_str().unwrap(),
            lane.to_str().unwrap(),
            Some("lane"),
            None,
            false,
        )
        .expect("add_worktree");

        assert!(
            marker.exists(),
            "a hook defined in config runs on plain `git worktree add` and not on `--no-checkout`, so the template clone path must not be taken"
        );
    });
}

#[test]
fn when_git_cannot_say_whether_a_hook_runs_the_clone_path_is_not_taken() {
    let file_says = |answer| move || answer;
    assert_eq!(
        post_checkout_hook_decision(Some(0), file_says(Some(false))),
        Some(true)
    );
    assert_eq!(
        post_checkout_hook_decision(Some(1), file_says(Some(true))),
        Some(false)
    );
    assert_eq!(
        post_checkout_hook_decision(Some(129), file_says(Some(false))),
        Some(false)
    );
    assert_eq!(
        post_checkout_hook_decision(Some(129), file_says(Some(true))),
        Some(true)
    );
    assert_eq!(
        post_checkout_hook_decision(Some(129), file_says(None)),
        None
    );
    assert_eq!(
        post_checkout_hook_decision(Some(128), file_says(Some(false))),
        None
    );
    assert_eq!(
        post_checkout_hook_decision(None, file_says(Some(false))),
        None
    );
}

#[cfg(unix)]
#[test]
fn a_hook_that_is_not_executable_does_not_stop_the_clone() {
    with_emulated_clone(|| {
        let sandbox = tempfile::TempDir::new().unwrap();
        let main = sandbox.path().join("main");
        std::fs::create_dir_all(&main).unwrap();
        git_in(&main, &["init", "-b", "main"]);
        trust_repo(&main);
        std::fs::write(main.join("a.txt"), "a\n").unwrap();
        git_in(&main, &["add", "."]);
        git_in(&main, &["commit", "-m", "initial"]);
        std::fs::write(main.join(".git/hooks/post-checkout"), "#!/bin/sh\nexit 1\n").unwrap();

        let oid = git_text(&main, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let lease = prewarm_template(
            &main,
            &oid,
            Some("refs/heads/main"),
            &TemplatePoolConfig::default(),
        )
        .unwrap();
        set_mtime(&lease.tree_path.join("a.txt"));
        drop(lease);

        let lane = sandbox.path().join("lane");
        add_worktree(
            main.to_str().unwrap(),
            lane.to_str().unwrap(),
            Some("lane"),
            None,
            false,
        )
        .expect("add_worktree");
        assert_eq!(
            mtime(&lane.join("a.txt")),
            old_time(),
            "git skips a non-executable hook, so the template clone path is still used"
        );
    });
}

#[test]
fn direct_clone_and_apply_delta_handles_type_changes_and_awkward_names() {
    with_emulated_clone(|| {
        let sandbox = tempfile::TempDir::new().unwrap();
        let main = sandbox.path().join("main");
        std::fs::create_dir_all(&main).unwrap();
        git_in(&main, &["init", "-b", "main"]);
        trust_repo(&main);
        std::fs::write(main.join("normal.txt"), "one\n").unwrap();
        std::fs::write(main.join("with spaces.txt"), "s1\n").unwrap();
        #[cfg(unix)]
        std::fs::write(main.join("\"quoted\""), "q1\n").unwrap();
        std::fs::write(main.join("morph"), "was-file\n").unwrap();
        git_in(&main, &["add", "."]);
        git_in(&main, &["commit", "-m", "v1"]);
        let oid_v1 = git_text(&main, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Turn `morph` from a file into a directory containing `morph/inner.txt`,
        // and update awkward filenames.
        std::fs::remove_file(main.join("morph")).unwrap();
        std::fs::create_dir_all(main.join("morph")).unwrap();
        std::fs::write(main.join("morph/inner.txt"), "now-dir\n").unwrap();
        std::fs::write(main.join("with spaces.txt"), "s2\n").unwrap();
        #[cfg(unix)]
        std::fs::write(main.join("\"quoted\""), "q2\n").unwrap();
        git_in(&main, &["add", "-A"]);
        git_in(&main, &["commit", "-m", "v2"]);
        let oid_v2 = git_text(&main, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let lease = prewarm_template(&main, &oid_v1, None, &TemplatePoolConfig::default()).unwrap();

        let wt = sandbox.path().join("wt-morph");
        git_in(
            &main,
            &[
                "worktree",
                "add",
                "--no-checkout",
                "-b",
                "feat/morph",
                wt.to_str().unwrap(),
                &oid_v2,
            ],
        );

        let cloned = clone_template_tree_into_worktree(&lease.tree_path, &wt).unwrap();
        let delta = apply_incremental_delta(&wt, &oid_v1, &oid_v2, None, &cloned.fallback_paths)
            .expect("apply_incremental_delta");
        assert!(delta.deleted_paths >= 1);
        assert!(delta.materialized_paths >= 2);
        assert_eq!(
            std::fs::read_to_string(wt.join("morph/inner.txt")).unwrap(),
            "now-dir\n"
        );
        assert_eq!(
            std::fs::read_to_string(wt.join("with spaces.txt")).unwrap(),
            "s2\n"
        );
        #[cfg(unix)]
        assert_eq!(
            std::fs::read_to_string(wt.join("\"quoted\"")).unwrap(),
            "q2\n"
        );
        assert_clean_worktree(&wt);
    });
}
