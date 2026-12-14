//! Engine and parser tests. Credential-shaped strings are assembled at run
//! time so this file does not itself carry a token any scanner would stop.

use super::*;

/// A GitHub classic PAT shape: `ghp_` and 36 alphanumerics.
pub(crate) fn github_pat() -> String {
    format!("ghp_{}", "aB3dE5gH7jK9mN1pQ3sT5vW7yZ9bC1dE3fG5")
}

/// An AWS access key id shape: `AKIA` and 16 upper-case alphanumerics.
pub(crate) fn aws_key_id() -> String {
    format!("AKIA{}", "Q3ZT7KXR2M5NWB8D")
}

#[test]
fn the_engine_names_the_vendored_table_version() {
    let manifest = include_str!("../../vendored/dc-redact/Cargo.toml");
    let version = manifest
        .lines()
        .find_map(|l| l.strip_prefix("version = \""))
        .and_then(|v| v.strip_suffix('"'))
        .expect("dc-redact manifest has a version");
    let vendor: serde_json::Value =
        serde_json::from_str(include_str!("../../vendored/VENDOR.json")).expect("VENDOR.json");
    let commit = vendor["crates"]
        .as_array()
        .and_then(|crates| crates.iter().find(|c| c["name"] == "dc-redact"))
        .and_then(|c| c["origin"]["commit"].as_str())
        .expect("VENDOR.json records dc-redact's commit");
    assert_eq!(
        ENGINE,
        format!("dc-redact {version} (devcouncil@{})", &commit[..8])
    );
}

#[test]
fn a_line_hit_names_the_shape_path_and_line_and_never_the_value() {
    let mut tally = Tally::default();
    let token = github_pat();
    tally.scan_line("src/a.rs", 7, format!("let t = \"{token}\";").as_bytes());
    assert_eq!(tally.hits_total, 1);
    assert_eq!(tally.hits[0].path, "src/a.rs");
    assert_eq!(tally.hits[0].line, 7);
    assert!(!tally.hits[0].rule.is_empty());
    let wire = serde_json::to_string(&tally).unwrap();
    assert!(!wire.contains(&token), "{wire}");
    assert!(!wire.contains(&token[..12]), "a prefix leaked: {wire}");
    assert!(!tally.is_clean());
}

#[test]
fn the_detector_catches_vendor_and_contextual_credentials_without_flagging_placeholders() {
    let should_match = [
        format!("token = {}", github_pat()),
        format!("aws_access_key_id={}", aws_key_id()),
        format!(
            "url = https://{}:{}@example.com/x",
            "user", "hunter2hunter2"
        ),
        "-----BEGIN RSA PRIVATE KEY-----".to_string(),
        "-----BEGIN PGP PRIVATE KEY BLOCK-----".to_string(),
        "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload123.signature456".to_string(),
        "Cookie: session_id=abc987def654ghi321".to_string(),
        "password=super_secret_db_pass_99".to_string(),
        r#"client_secret = "live_client_secret_98765""#.to_string(),
        "signing_key = \"hmac_signing_key_prod_42\"".to_string(),
    ];
    for line in &should_match {
        let mut tally = Tally::default();
        tally.scan_line("f", 1, line.as_bytes());
        assert_eq!(
            tally.hits_total, 1,
            "expected contextual or vendor hit on line"
        );
    }

    let should_ignore = [
        "let task_name = \"task-runner-disk-risk-skeleton\";".to_string(),
        "integrity sha512-AbCdEf0123456789AbCdEf0123456789AbCdEf0123456789==".to_string(),
        "id: 123e4567-e89b-12d3-a456-426614174000".to_string(),
        "password = \"${DB_PASSWORD}\"".to_string(),
        "password = \"<redacted>\"".to_string(),
        "password = \"changeme\"".to_string(),
        "api_key = \"example\"".to_string(),
        "token = \"\"".to_string(),
        "Authorization: Bearer <redacted>".to_string(),
        "Authorization: Bearer ${TOKEN}".to_string(),
        "Cookie: session=<redacted>".to_string(),
        "public_key = \"ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMockPublicKeyMaterial\"".to_string(),
        "cache_key = \"build-cache-2026-12-13-abcdef0123456789\"".to_string(),
        "primary_key = \"user_id_987654321\"".to_string(),
        "https://registry.example.com:8443/@scope/pkg".to_string(),
        String::new(),
        "\u{00e9}t\u{00e9} \u{2014} plain prose".to_string(),
    ];
    for line in &should_ignore {
        let mut tally = Tally::default();
        tally.scan_line("f", 1, line.as_bytes());
        assert_eq!(
            tally.hits_total, 0,
            "unexpected false positive on benign line: {line:?}"
        );
    }
}

#[test]
fn invalid_utf8_and_crlf_do_not_hide_a_token() {
    let mut line = vec![0xff, 0xfe, b' '];
    line.extend_from_slice(github_pat().as_bytes());
    line.extend_from_slice(b"\r");
    let mut tally = Tally::default();
    tally.scan_line("bin.dat", 1, &line);
    assert_eq!(tally.hits_total, 1);
}

#[test]
fn a_blob_is_numbered_from_one_and_counts_every_line() {
    let blob = format!("a\nb\nkey={}\n", aws_key_id());
    let mut tally = Tally::default();
    tally.scan_blob("x.bin", blob.as_bytes());
    assert_eq!(tally.inputs_scanned, 1);
    assert_eq!(tally.lines_scanned, 4, "three lines and the empty tail");
    assert_eq!(tally.hits[0].line, 3);
}

/// A blob with lines long enough to be windowed, keys placed across window
/// edges and inside overlaps, CRLF endings and a short-line tail.
fn windowed_corpus() -> Vec<u8> {
    let step = LINE_WINDOW - WINDOW_OVERLAP;
    let mut blob = Vec::new();
    // Line 1: a key across the first window's edge.
    let mut line = vec![b' '; LINE_WINDOW * 3];
    let key = format!(" {} ", github_pat());
    let at = LINE_WINDOW - 10;
    line[at..at + key.len()].copy_from_slice(key.as_bytes());
    blob.extend_from_slice(&line);
    blob.extend_from_slice(b"\r\n");
    // Line 2: a key wholly inside an overlap, so two windows hold it.
    let mut line = vec![b' '; LINE_WINDOW * 2];
    let key = format!(" {} ", aws_key_id());
    let at = step + 100;
    line[at..at + key.len()].copy_from_slice(key.as_bytes());
    blob.extend_from_slice(&line);
    blob.push(b'\n');
    // Line 3: long and clean. Line 4: short with a key. Line 5: no newline.
    blob.extend_from_slice(&vec![b'z'; LINE_WINDOW + 1]);
    blob.push(b'\n');
    blob.extend_from_slice(format!("k={}\n", github_pat()).as_bytes());
    blob.extend_from_slice(b"tail");
    blob
}

#[test]
fn a_long_line_is_read_in_windows_that_keep_a_key_at_the_edge_whole() {
    let blob = windowed_corpus();
    let mut tally = Tally::default();
    tally.scan_blob("big.bin", &blob);
    let lines: Vec<u32> = tally.hits.iter().map(|h| h.line).collect();
    assert_eq!(
        lines,
        [1, 2, 4],
        "one hit per line, a key in two windows counted once"
    );
    assert_eq!(tally.lines_scanned, 5);
    let line_bytes: usize = blob
        .split(|b| *b == b'\n')
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l).len())
        .sum();
    assert_eq!(
        tally.bytes_scanned as usize, line_bytes,
        "each byte counted once, overlaps included"
    );
}

#[test]
fn where_a_stream_is_cut_never_changes_the_verdict() {
    let blob = windowed_corpus();
    let mut whole = Tally::default();
    whole.scan_blob("big.bin", &blob);
    // Seeded xorshift: chunk sizes from 1 byte to past a window.
    let mut state: u64 = 0x2545_F491_4F6C_DD1D;
    for _round in 0..24 {
        let mut pieces = Tally::default();
        let mut lines = BlobLines::new(&mut pieces, "big.bin");
        let mut at = 0;
        while at < blob.len() {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let size = 1 + (state as usize) % (LINE_WINDOW * 2);
            let end = (at + size).min(blob.len());
            lines.feed(&blob[at..end]);
            at = end;
        }
        lines.finish();
        assert_eq!(pieces, whole);
    }
}

#[test]
fn a_skip_is_never_clean() {
    let mut tally = Tally::default();
    assert!(tally.is_clean());
    tally.skip("big.bin", SkipReason::Oversized, Some(1 << 30));
    assert!(!tally.is_clean());
    assert_eq!(tally.skipped_total, 1);
}

#[test]
fn reported_rows_are_capped_but_counted() {
    let mut tally = Tally::default();
    let line = format!("k={}", github_pat());
    for n in 0..(MAX_REPORTED_HITS as u32 + 50) {
        tally.scan_line("f", n + 1, line.as_bytes());
        tally.skip("g", SkipReason::Unreadable, None);
    }
    assert_eq!(tally.hits.len(), MAX_REPORTED_HITS);
    assert_eq!(tally.hits_total, MAX_REPORTED_HITS as u64 + 50);
    assert_eq!(tally.skipped.len(), MAX_REPORTED_SKIPS);
    assert_eq!(tally.skipped_total, MAX_REPORTED_SKIPS as u64 + 50);
}

const PATCH: &str = "diff --git a/src/a.rs b/src/a.rs
index 1111111..2222222 100644
--- a/src/a.rs
+++ b/src/a.rs
@@ -3,0 +4,2 @@ fn main() {
+first added
++++ an added line that starts with three pluses
@@ -10 +11 @@
-removed
+replaced
\\ No newline at end of file
diff --git a/img.png b/img.png
new file mode 100644
index 0000000..3333333
Binary files /dev/null and b/img.png differ
diff --git a/gone.txt b/gone.txt
deleted file mode 100644
index 4444444..0000000
--- a/gone.txt
+++ /dev/null
@@ -1,2 +0,0 @@
-x
-y
";

#[test]
fn the_patch_parser_keeps_new_side_numbers_and_payload_bytes() {
    let sections = parse_patch(PATCH.as_bytes()).expect("parses");
    assert_eq!(sections.len(), 3);
    let added: Vec<(u32, &str)> = sections[0]
        .added
        .iter()
        .map(|(n, r)| (*n, &PATCH[r.clone()]))
        .collect();
    assert_eq!(
        added,
        [
            (4, "first added"),
            (5, "+++ an added line that starts with three pluses"),
            (11, "replaced"),
        ]
    );
    assert!(!sections[0].binary);
    assert!(sections[1].binary && sections[1].added.is_empty());
    assert!(!sections[2].binary && sections[2].added.is_empty());
}

#[test]
fn a_patch_that_disagrees_with_its_own_headers_is_refused() {
    // Header promises two added lines; one arrives before the next section.
    let short = "diff --git a/x b/x\n@@ -0,0 +1,2 @@\n+only one\ndiff --git a/y b/y\n";
    assert_eq!(
        parse_patch(short.as_bytes()),
        Err(PatchError::HunkCountMismatch)
    );
    // Header promises one; two arrive.
    let long = "diff --git a/x b/x\n@@ -0,0 +1 @@\n+one\n+two\n";
    assert_eq!(
        parse_patch(long.as_bytes()),
        Err(PatchError::HunkCountMismatch)
    );
    // A truncated final hunk.
    let cut = "diff --git a/x b/x\n@@ -0,0 +1,3 @@\n+one\n";
    assert_eq!(
        parse_patch(cut.as_bytes()),
        Err(PatchError::HunkCountMismatch)
    );
    assert_eq!(parse_patch(b"+orphan\n"), Err(PatchError::OrphanLine));
    let bad = "diff --git a/x b/x\n@@ -0,0 +x @@\n";
    assert_eq!(parse_patch(bad.as_bytes()), Err(PatchError::BadHunkHeader));
    let odd = "diff --git a/x b/x\n@@ -0,0 +1 @@\n+one\n?what\n";
    assert_eq!(
        parse_patch(odd.as_bytes()),
        Err(PatchError::UnexpectedHunkLine)
    );
}

#[test]
fn an_empty_patch_is_no_sections() {
    assert_eq!(parse_patch(b""), Ok(Vec::new()));
}

#[test]
fn raw_entries_take_the_destination_of_a_rename_and_spot_blobless_entries() {
    let oid = |c: char| c.to_string().repeat(40);
    let zero = oid('0');
    let raw = format!(
        ":100644 100644 {a} {b} M\0src/a.rs\0\
         :100644 100644 {a} {b} R087\0old name\0new\nname\0\
         :100644 000000 {a} {zero} D\0gone\0\
         :160000 160000 {a} {b} M\0sub\0\
         :000000 000000 {zero} {zero} U\0conflict\0",
        a = oid('a'),
        b = oid('b'),
    );
    let entries = parse_raw(raw.as_bytes()).expect("parses");
    let paths: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, ["src/a.rs", "new\nname", "gone", "sub", "conflict"]);
    let blobs: Vec<bool> = entries.iter().map(RawEntry::has_blob).collect();
    assert_eq!(blobs, [true, true, false, false, false]);
    assert_eq!(parse_raw(b"not raw\0x\0"), None);
    assert_eq!(parse_raw(b""), Some(Vec::new()));
}

/// A patch as git prints it for a symlink `l` that becomes a regular file,
/// between two ordinary modifications.
const TYPE_CHANGE_PATCH: &str = "\
diff --git a/a.txt b/a.txt
--- a/a.txt
+++ b/a.txt
@@ -1 +1 @@
-old
+new
diff --git a/l b/l
deleted file mode 120000
--- a/l
+++ /dev/null
@@ -1 +0,0 @@
-target
diff --git a/l b/l
new file mode 100644
--- /dev/null
+++ b/l
@@ -0,0 +1 @@
+contents
diff --git a/z.txt b/z.txt
--- a/z.txt
+++ b/z.txt
@@ -1 +1 @@
-old
+new
";

fn raw_listing(statuses: &[(&str, &str)]) -> Vec<RawEntry> {
    let oid = "a".repeat(40);
    let raw: String = statuses
        .iter()
        .map(|(status, path)| format!(":100644 100644 {oid} {oid} {status}\0{path}\0"))
        .collect();
    parse_raw(raw.as_bytes()).expect("parses")
}

#[test]
fn a_type_change_pairs_both_sections_with_its_one_entry() {
    let sections = parse_patch(TYPE_CHANGE_PATCH.as_bytes()).expect("parses");
    let entries = raw_listing(&[("M", "a.txt"), ("T", "l"), ("M", "z.txt")]);
    let pairs = pair_sections(&sections, &entries).expect("a type change pairs");
    let shape: Vec<(&str, bool, usize)> = pairs
        .iter()
        .map(|p| (p.entry.path.as_str(), p.removed_half, p.section.added.len()))
        .collect();
    assert_eq!(
        shape,
        [
            ("a.txt", false, 1),
            ("l", true, 0),
            ("l", false, 1),
            ("z.txt", false, 1),
        ]
    );
}

#[test]
fn sections_that_cannot_be_explained_do_not_pair() {
    let sections = parse_patch(TYPE_CHANGE_PATCH.as_bytes()).expect("parses");
    // Four sections for three entries and no type change to account for the
    // fourth: the listing is not the patch's.
    let no_type_change = raw_listing(&[("M", "a.txt"), ("M", "l"), ("M", "z.txt")]);
    let err = pair_sections(&sections, &no_type_change).expect_err("one section too many");
    assert_eq!(
        err,
        PairMismatch {
            sections: 4,
            entries: 3
        }
    );
    // A type change at the wrong place takes the wrong two sections.
    let misplaced = raw_listing(&[("T", "a.txt"), ("M", "l"), ("M", "z.txt")]);
    assert!(pair_sections(&sections, &misplaced).is_err());
    // A type change with only one section left, or none.
    let last = raw_listing(&[("M", "a.txt"), ("M", "l"), ("T", "z.txt")]);
    assert!(pair_sections(&sections, &last).is_err());
    let two = raw_listing(&[("T", "a.txt"), ("T", "l")]);
    assert!(pair_sections(&sections, &two).is_err());
    // More entries than sections.
    let more = raw_listing(&[("M", "a.txt"), ("T", "l"), ("M", "z.txt"), ("M", "extra")]);
    assert!(pair_sections(&sections, &more).is_err());
    // No sections at all for an entry.
    assert!(pair_sections(&[], &raw_listing(&[("M", "a.txt")])).is_err());
    // A section for no entry.
    assert!(pair_sections(&sections, &[]).is_err());
    assert_eq!(pair_sections(&[], &[]).map(|p| p.len()), Ok(0));
    assert!(PairMismatch {
        sections: 4,
        entries: 3
    }
    .describe()
    .contains("4 sections for 3 listed files"));
}

#[test]
fn the_two_sections_of_a_type_change_must_be_a_removal_then_a_creation() {
    let entries = raw_listing(&[("T", "l")]);
    let swapped = "\
diff --git a/l b/l
new file mode 100644
--- /dev/null
+++ b/l
@@ -0,0 +1 @@
+contents
diff --git a/l b/l
deleted file mode 120000
--- a/l
+++ /dev/null
@@ -1 +0,0 @@
-target
";
    let sections = parse_patch(swapped.as_bytes()).expect("parses");
    assert!(pair_sections(&sections, &entries).is_err());
    // Two plain modifications are not a type change.
    let modified = "\
diff --git a/l b/l
--- a/l
+++ b/l
@@ -1 +1 @@
-a
+b
diff --git a/l b/l
--- a/l
+++ b/l
@@ -1 +1 @@
-b
+c
";
    let sections = parse_patch(modified.as_bytes()).expect("parses");
    assert!(pair_sections(&sections, &entries).is_err());
}
