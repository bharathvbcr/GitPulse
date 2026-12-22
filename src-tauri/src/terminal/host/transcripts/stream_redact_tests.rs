// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

const TOKEN: &str = "ghp_0123456789abcdefghijklmnopqrstuvwxyzA";
const HIDDEN: &str = "0123456789abcdefghijklmnopqrstuvwxyzA";

fn through(text: &[u8], cuts: &[usize]) -> String {
    let mut redactor = StreamRedactor::default();
    let mut out = Vec::new();
    let mut at = 0;
    for &cut in cuts.iter().chain([&text.len()]) {
        out.extend(redactor.push(&text[at..cut]));
        at = cut;
    }
    out.extend(redactor.finish());
    String::from_utf8(out).unwrap()
}

fn whole(text: &str) -> String {
    through(text.as_bytes(), &[])
}

/// The same whichever way the program's writes cut it.
fn however_cut(text: &str) -> String {
    let expected = whole(text);
    for cut in 0..text.len() {
        assert_eq!(through(text.as_bytes(), &[cut]), expected, "cut at {cut}");
    }
    let every: Vec<usize> = (1..text.len()).collect();
    assert_eq!(through(text.as_bytes(), &every), expected, "byte by byte");
    expected
}

/// The escape sequences and controls in `text`, in order, without the text of
/// titles and links.
fn controls(text: &str) -> Vec<u8> {
    let mut reader = StreamRedactor::default();
    reader.read(text.as_bytes());
    reader.end_text();
    let mut kept = vec![true; reader.raw.len()];
    for range in &reader.strings {
        kept[range.clone()].fill(false);
    }
    for (index, (view, raw)) in reader.runs.iter().enumerate() {
        let end = reader.runs.get(index + 1);
        let end = end.map_or(reader.view.len(), |(next, _)| *next);
        let printed = reader.view[*view..end].iter().filter(|b| **b != b'\n');
        kept[*raw..raw + printed.count()].fill(false);
    }
    let bytes = reader.raw.iter().zip(kept);
    bytes.filter(|(_, kept)| *kept).map(|(b, _)| *b).collect()
}

/// What `text` prints between one cursor move and the next, and each title and
/// link.
fn printed(text: &str) -> Vec<String> {
    let mut reader = StreamRedactor::default();
    reader.read(text.as_bytes());
    reader.end_text();
    let strings = reader
        .strings
        .iter()
        .map(|range| &reader.raw[range.clone()]);
    reader
        .view
        .split(|b| *b == b'\n')
        .chain(strings)
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect()
}

#[test]
fn a_secret_split_at_any_byte_is_redacted_and_the_rest_is_kept() {
    let out = however_cut(&format!("caf\u{e9} push {TOKEN} now\r\nnext\r\n"));
    assert_eq!(out, "caf\u{e9} push ghp_<redacted> now\r\nnext\r\n");
}

// -- colours and other sequences ----------------------------------------------

#[test]
fn a_colour_beside_or_inside_a_secret_does_not_hide_it_and_is_kept() {
    let (a, b) = HIDDEN.split_at(9);
    for (text, expected) in [
        (
            format!("\x1b[32m{TOKEN}\x1b[0m\r\n"),
            "\x1b[32mghp_<redacted>\x1b[0m\r\n".to_owned(),
        ),
        (
            format!("x \x1b[1;32mgh\x1b[4mp_{a}\x1b[31m{b}\x1b[0m.\r\n"),
            "x \x1b[1;32mgh\x1b[4mp_<redacted>\x1b[31m\x1b[0m.\r\n".to_owned(),
        ),
        // An escape that begins no sequence.
        (
            format!("\x1b{TOKEN}\r\n"),
            "\x1bghp_<redacted>\r\n".to_owned(),
        ),
        // grep --color, which erases to the line's end after every colour.
        (
            format!("a:\x1b[01;31m\x1b[Kghp_\x1b[m\x1b[K{HIDDEN}\r\n"),
            "a:\x1b[01;31m\x1b[Kghp_\x1b[m\x1b[K<redacted>\r\n".to_owned(),
        ),
        // jq -C.
        (
            "\x1b[34;1m\"password\"\x1b[0m\x1b[1;39m:\x1b[0m \x1b[0;32m\"hunter2-value\"\x1b[0m,\r\n"
                .to_owned(),
            "\x1b[34;1m\"password\"\x1b[0m\x1b[1;39m:\x1b[0m \x1b[0;32m\"<redacted>\"\x1b[0m,\r\n"
                .to_owned(),
        ),
        // tput sgr0, a font change, a mode, a title and a link in the middle.
        (
            format!("ghp_\x1b(B\x1b[m{a}\x1b[?25l\x1b]0;busy\x07\x1b]8;;http://a/\x1b\\{b}\x1b]8;;\x1b\\\n"),
            "ghp_\x1b(B\x1b[m<redacted>\x1b[?25l\x1b]0;busy\x07\x1b]8;;http://a/\x1b\\\x1b]8;;\x1b\\\n"
                .to_owned(),
        ),
    ] {
        assert_eq!(however_cut(&text), expected, "{text:?}");
    }
}

#[test]
fn a_secret_in_a_title_a_link_or_the_clipboard_is_redacted_and_the_sequence_kept() {
    assert_eq!(
        however_cut(&format!("\x1b]0;push {TOKEN}\x07$ ")),
        "\x1b]0;push ghp_<redacted>\x07$ "
    );
    assert_eq!(
        however_cut("\x1b]8;;https://me:hunter2pass@host/x\x1b\\link\x1b]8;;\x1b\\\r\n"),
        "\x1b]8;;https://me:<redacted>@host/x\x1b\\link\x1b]8;;\x1b\\\r\n"
    );
    assert_eq!(
        however_cut("\x1b]52;c;aHVudGVyMg==\x07ok\r\n"),
        "\x1b]52;c;<redacted>\x07ok\r\n"
    );
}

// -- what a mask must not take with it ----------------------------------------

#[test]
fn a_mask_keeps_every_sequence_and_stops_where_the_cursor_moves() {
    for (text, expected) in [
        // Nothing was typed at the prompt.
        ("Password: \x1b[0m\x1b[?25h", "Password: \x1b[0m\x1b[?25h"),
        (
            "\x1b[2;1HToken: none\x1b[3;1Hrow three text\x1b[4;1Hrow four\x1b[?1049l\x1b[5;1Hsay \"hi\" end",
            "\x1b[2;1HToken: <redacted>\x1b[3;1Hrow three text\x1b[4;1Hrow four\x1b[?1049l\x1b[5;1Hsay \"hi\" end",
        ),
        (
            "\x1b[2;1HAuthorization: Bearer x\x1b[3;1Hrow three\x1b[4;1Hrow four\x1b[?1049l tail",
            "\x1b[2;1HAuthorization: Bearer <redacted>\x1b[3;1Hrow three\x1b[4;1Hrow four\x1b[?1049l tail",
        ),
        (
            "Cookie: a=b\x1b[2Kkept\x1b7kept\x08kept\rkept",
            "Cookie: <redacted>\x1b[2Kkept\x1b7kept\x08kept\rkept",
        ),
        ("token:\r\nkept\r\n", "token:\r\nkept\r\n"),
    ] {
        assert_eq!(however_cut(text), expected);
        assert_eq!(controls(expected), controls(text), "{text:?}");
    }
}

/// Screens made of every kind of piece in random order: whatever is masked, the
/// sequences come out as they went in, no secret does, and how the writes cut
/// it makes no difference.
#[test]
fn random_screens_keep_their_sequences_and_lose_their_secrets() {
    let pieces = [
        "\x1b[31m",
        "\x1b[0m",
        "\x1b[m\x1b[K",
        "\x1b[K",
        "\x1b[3;1H",
        "\x1b[2J",
        "\x1b[?25l",
        "\x1b[?1049h",
        "\x1b]0;title\x07",
        "\x1b]8;;http://a/b\x1b\\",
        "\x1b(B",
        "\x1b7",
        "\x1bM",
        "\r\n",
        "\r",
        "\x08",
        "\t",
        " ",
        "\"",
        "'",
        ",",
        "caf\u{e9} \u{1f600}",
        "plain words",
        "password",
        "token",
        "Authorization",
        ": ",
        "=",
        "Bearer ",
        "\\",
        "[",
        "]",
        "{",
        "}",
        TOKEN,
        "AKIAIOSFODNN7EXAMPLE",
        "https://me:hunter2pass@host/",
        "--token ",
        "-u ",
        "\x1bP1q ",
        "\x1b\\",
        "\x18",
    ];
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let mut rounds_with_a_secret = 0;
    for round in 0..3000 {
        let mut text = String::new();
        for _ in 0..next(24) + 1 {
            text.push_str(pieces[next(pieces.len())]);
        }
        let out = whole(&text);
        // A token run into the word before it is one to no rule.
        let joined = printed(&text).iter().any(|part| {
            let left = crate::ledger::redact::text(part);
            left.contains(HIDDEN)
        });
        rounds_with_a_secret += usize::from(!joined && text.contains(HIDDEN));
        assert!(
            joined || !out.contains(HIDDEN),
            "round {round}: {text:?} gave {out:?}"
        );
        assert_eq!(controls(&out), controls(&text), "round {round}: {text:?}");
        let mut cuts: Vec<usize> = (0..3).map(|_| next(text.len() + 1)).collect();
        cuts.sort_unstable();
        assert_eq!(
            through(text.as_bytes(), &cuts),
            out,
            "round {round}: {text:?} at {cuts:?}"
        );
    }
    assert!(rounds_with_a_secret > 500, "{rounds_with_a_secret}");
}

#[test]
fn text_with_no_secret_comes_back_as_it_was_whatever_its_shape() {
    let wide = "\u{4e16}\u{1f600}".repeat(6000);
    let coloured = "\x1b[38;5;120mab\x1b[0m cd \x1b[38;5;12mword".repeat(2000);
    let image = format!("\x1b]1337;File=:{}\x07after", "iVBORw0KGgo".repeat(6000));
    let only_colours = "\x1b[1m".repeat(9000);
    for text in [
        "plain\r\n\n\r\n  indented\n",
        "\x1b[2K\rprogress 1\rprogress 2\x1b[0m",
        "{\"b\": 1,  \"a\": [1, 2]}\r\n",
        wide.as_str(),
        coloured.as_str(),
        image.as_str(),
        only_colours.as_str(),
    ] {
        assert!(whole(text) == text);
        let cuts: Vec<usize> = (1..text.len()).step_by(977).collect();
        assert!(through(text.as_bytes(), &cuts) == text);
    }
    // Bytes that are not text are kept too.
    let mut redactor = StreamRedactor::default();
    let bytes = [
        &b"\xff\xfe\x00 a\xc3\x28 "[..],
        TOKEN.as_bytes(),
        b"\xe2\x82\r\n",
    ]
    .concat();
    let out = redactor.push(&bytes);
    assert_eq!(out, b"\xff\xfe\x00 a\xc3\x28 ghp_<redacted>\xe2\x82\r\n");
}

// -- segments too long to hold --------------------------------------------------

#[test]
fn a_secret_across_the_cut_of_a_long_segment_is_redacted() {
    for colour in ["", "\x1b[1m"] {
        for before in (HELD_MAX - TOKEN.len() - 8..HELD_MAX + 2)
            .chain(HELD_MAX - OVERLAP - TOKEN.len() - 8..HELD_MAX - OVERLAP + 2)
        {
            for secret in [
                format!("ghp_{colour}{HIDDEN}"),
                format!("password{colour}={HIDDEN}"),
            ] {
                let text = format!("{} {secret} {}", ".".repeat(before), "-".repeat(9000));
                let out = whole(&text);
                assert!(
                    !out.contains(&HIDDEN[8..]),
                    "{before} bytes before {secret}"
                );
                assert!(out.ends_with(&"-".repeat(9000)));
            }
        }
    }
}

#[test]
fn a_secret_longer_than_what_is_held_is_redacted_to_its_end() {
    let long = "a1B2".repeat(20_000);
    for text in [
        format!("password={long} after\r\n"),
        format!("{} token={long} after\r\n", "x ".repeat(4000)),
        format!("Authorization: Bearer {long}\r\nafter\r\n"),
        format!("-----BEGIN PRIVATE KEY-----\\n{long}\\n-----END PRIVATE KEY----- after\r\n"),
        format!("\x1b]0;token={long}\x07after\r\n"),
    ] {
        let out = whole(&text);
        assert!(!out.contains("a1B2"), "{:?}", &text[..40]);
        assert!(out.trim_end().ends_with("after"), "{:?}", &text[..40]);
    }
}

// -- private keys ---------------------------------------------------------------

fn key_lines(n: usize) -> Vec<String> {
    (0..n)
        .map(|i| {
            format!(
                "{:A<64}",
                format!("QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVo{i:03}")
            )
        })
        .collect()
}

#[test]
fn a_private_keys_lines_are_left_out_however_it_is_cut_or_shown() {
    let lines = key_lines(12);
    let key = |prefix: &str, end: &str| {
        let mut out = format!("{prefix}-----BEGIN RSA PRIVATE KEY-----{end}");
        for line in &lines {
            out += &format!("{prefix}{line}{end}");
        }
        out + &format!("{prefix}Zm9v{end}{prefix}-----END RSA PRIVATE KEY-----{end}")
    };
    for (what, text) in [
        ("plain", key("", "\r\n")),
        ("coloured", key("\x1b[32m", "\x1b[0m\r\n")),
        ("diff", key("+", "\n")),
        ("numbered", key("    12\t", "\n")),
        ("grep", key("id_rsa:", "\n")),
        ("quoted", key("  \"", "\\n\" +\n")),
        ("on a screen", key("\x1b[5;9H", "\x1b[K")),
    ] {
        let text = format!("before\r\n{text}after\r\n");
        for cut in (0..text.len()).step_by(13) {
            let out = through(text.as_bytes(), &[cut]);
            assert!(!out.contains("QUJDREVG"), "{what}, cut at {cut}: {out}");
            assert!(out.starts_with("before\r\n"), "{what}: {out}");
            assert!(out.ends_with("after\r\n"), "{what}: {out}");
        }
    }
    // With a header, and one the output stopped inside.
    let out = whole(&format!(
        "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,00\n\n{}",
        lines.join("\n")
    ));
    assert!(!out.contains("QUJDREVG"), "{out}");
}

#[test]
fn a_keys_first_line_alone_hides_nothing_after_it() {
    let text = format!(
        "-----BEGIN PRIVATE KEY-----\r\n{}",
        "an ordinary line\r\nready\r\n".repeat(400)
    );
    assert_eq!(
        whole(&text),
        format!(
            "<redacted>\r\n{}",
            "an ordinary line\r\nready\r\n".repeat(400)
        )
    );
}

#[test]
fn looking_at_what_is_held_changes_nothing() {
    let mut redactor = StreamRedactor::default();
    assert_eq!(redactor.push(b"one\r\n$ \x1b[3"), b"one\r\n");
    assert_eq!(redactor.held(), b"$ \x1b[3");
    assert_eq!(redactor.held_len(), 5);
    assert_eq!(redactor.push(b"1mls\r\n"), b"$ \x1b[31mls\r\n");
}

#[test]
fn names_that_aws_prints_are_known_in_every_casing() {
    let aws = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
    for name in [
        "SecretAccessKey",
        "secretAccessKey",
        "secret_access_key",
        "SECRET_ACCESS_KEY",
        "aws_secret_access_key",
        "AWS_SECRET_ACCESS_KEY",
        "secret-access-key",
        "SessionToken",
    ] {
        for text in [
            format!("        \"{name}\": \"{aws}\",\r\n"),
            format!("{{\"AccessKeyId\":\"AKIAIOSFODNN7EXAMPLE\",\"{name}\":\"{aws}\"}}\r\n"),
            format!("{name}={aws}\r\n"),
        ] {
            let out = whole(&text);
            assert!(!out.contains(&aws[4..]), "{text} gave {out}");
        }
    }
}
