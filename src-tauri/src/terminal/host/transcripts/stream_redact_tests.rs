// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

const TOKEN: &str = "ghp_0123456789abcdefghijklmnopqrstuvwxyzA";
const HIDDEN: &str = "0123456789abcdefghijklmnopqrstuvwxyzA";

fn through(text: &[u8], cuts: &[usize]) -> String {
    through_at(0, text, cuts)
}

/// As a terminal `columns` wide printed it.
fn through_at(columns: u16, text: &[u8], cuts: &[usize]) -> String {
    let mut redactor = StreamRedactor::default();
    redactor.resize(columns);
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

/// The same in a terminal `columns` wide.
fn however_cut_at(columns: u16, text: &str) -> String {
    let expected = through_at(columns, text.as_bytes(), &[]);
    let every: Vec<usize> = (1..text.len()).collect();
    assert_eq!(through_at(columns, text.as_bytes(), &every), expected);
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

const VALUE: &str = "hunter2secretvalue";

#[test]
fn a_passphrase_and_a_password_given_as_a_flag_are_hidden() {
    for (text, expected) in [
        ("passphrase: V ok", "passphrase: <redacted> ok"),
        ("SSH_PASSPHRASE=V ok", "SSH_PASSPHRASE=<redacted> ok"),
        (
            "{\"keyPassphrase\":\"V\"}",
            "{\"keyPassphrase\":\"<redacted>\"}",
        ),
        ("mysql --password=V db", "mysql --password=<redacted> db"),
        (
            "Enter passphrase for key '/u/id': ",
            "Enter passphrase for key '/u/id': ",
        ),
    ] {
        let text = text.replace('V', VALUE) + "\r\n";
        assert_eq!(however_cut(&text), format!("{expected}\r\n"));
    }
}

/// Eight lines like a private key's, of 64 characters.
fn random_key() -> Vec<String> {
    let base64 = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    (0..8)
        .map(|_| {
            (0..64)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    char::from(base64[(seed >> 20) as usize % 64])
                })
                .collect()
        })
        .collect()
}

#[test]
fn a_private_key_is_hidden_whatever_is_drawn_around_its_lines() {
    let lines = random_key();
    type Frame = fn(&str) -> String;
    let frames: [(&str, Frame); 14] = [
        ("cat -e", |l| format!("{l}$")),
        ("a box", |l| format!("\u{2502} {l} \u{2502}")),
        ("an ascii box", |l| format!("| {l} |")),
        ("side by side", |l| format!("  3 {l}  \u{2502}  3 {l}")),
        ("less, CRLF", |l| format!("{l}\x1b[7m^M\x1b[27m")),
        ("word diff", |l| format!("\x1b[32m{{+{l}+}}\x1b[m")),
        ("diff", |l| format!("\x1b[32m+\x1b[m\x1b[32m{l}\x1b[m")),
        ("a comment", |l| format!("{l} .")),
        ("html", |l| format!("{l}<br>")),
        ("quoted", |l| format!("  \"{l}\\n\" +")),
        ("grep", |l| format!("dir/id_rsa:12:{l}")),
        ("a log", |l| {
            format!("2026-12-21T17:02:03Z INFO app: {l} (stdin)")
        }),
        ("numbered", |l| format!("    12\t{l}")),
        ("wrapped at 32", |l| {
            let (first, rest) = l.split_at(l.len().min(32));
            format!("{first}\r\n{rest}")
        }),
    ];
    for (what, frame) in frames {
        let all = ["-----BEGIN PRIVATE KEY-----"]
            .into_iter()
            .chain(lines.iter().map(String::as_str))
            .chain(["-----END PRIVATE KEY-----"]);
        let key: String = all.map(|line| frame(line) + "\r\n").collect();
        for columns in [0, 80] {
            for cut in (0..key.len()).step_by(17) {
                let out = through_at(columns, (key.clone() + "after\r\n").as_bytes(), &[cut]);
                for line in &lines {
                    for part in [&line[..12], &line[20..32], &line[40..]] {
                        assert!(!out.contains(part), "{what}, cut at {cut}: {out}");
                    }
                }
                assert!(out.ends_with("after\r\n"), "{what}: {out}");
            }
        }
    }
}

/// The first line alone, before output that has long words in it too.
#[test]
fn a_keys_first_line_alone_hides_little_of_what_looks_like_nothing() {
    let text = "    Compiling app v0.1.0 (/Users/dev/Code/app)\r\n\
        test host::transcripts::tests::a_case_that_holds ... ok\r\n\
        let redactor = StreamRedactorOptions::default();\r\n"
        .repeat(50);
    let out = whole(&format!("-----BEGIN PRIVATE KEY-----\r\n{text}"));
    let shown = out.lines().filter(|line| text.contains(*line)).count();
    assert!(shown >= 147, "{shown} of 150 lines");
}

#[test]
fn a_value_in_brackets_is_hidden_to_the_bracket_that_closes_it() {
    for (text, expected) in [
        (
            format!("{{\"secret\":[\"{VALUE}\",\"b\"]}}\r\n"),
            "{\"secret\":<redacted>}\r\n",
        ),
        (
            format!("{{\"token\": {{\"value\": \"{VALUE}\"}}}}\r\n"),
            "{\"token\": <redacted>}\r\n",
        ),
        (
            format!("{{\"credentials\":{{\"user\":\"bob\",\"pw\":\"{VALUE}\"}},\"n\":[1]}} ok\r\n"),
            "{\"credentials\":<redacted>,\"n\":[1]} ok\r\n",
        ),
        // Brackets and quotes in its strings are not its own.
        (
            format!("{{\"token\":{{\"a\":\"}}]\",\"b\":\"\\\"}}\",\"c\":\"\\\\\",\"d\":\"{VALUE}\"}},\"n\":1}}\n"),
            "{\"token\":<redacted>,\"n\":1}\n",
        ),
        // JSON in a string of JSON, a Python dict, YAML, a colour.
        (
            format!("{{\"body\":\"{{\\\"token\\\":{{\\\"v\\\":\\\"{VALUE}\\\"}},\\\"n\\\":1}}\",\"m\":2}}\n"),
            "{\"body\":\"{\\\"token\\\":<redacted>,\\\"n\\\":1}\",\"m\":2}\n",
        ),
        (
            format!("{{'secret': ['{VALUE}', 'b'], 'n': 1}}\n"),
            "{'secret': <redacted>, 'n': 1}\n",
        ),
        (
            format!("api_key: [{VALUE}, other] # two\n"),
            "api_key: <redacted> # two\n",
        ),
        (
            format!("\x1b[34;1m\"secret\"\x1b[0m:\x1b[1;39m[\x1b[0;32m\"{VALUE}\"\x1b[0m\x1b[1;39m]\x1b[0m\r\n"),
            "\x1b[34;1m\"secret\"\x1b[0m:\x1b[1;39m<redacted>\x1b[0;32m\x1b[0m\x1b[1;39m\x1b[0m\r\n",
        ),
        // Never closed: to the end of the line, and no further.
        (
            format!("token={{{VALUE} and more\r\nnext\r\n"),
            "token=<redacted>\r\nnext\r\n",
        ),
    ] {
        assert_eq!(however_cut(&text), expected, "{text}");
    }
}

#[test]
fn a_value_in_brackets_over_several_lines_is_hidden_and_what_follows_is_not() {
    let json = format!(
        "{{\r\n  \"credentials\": {{\r\n    \"user\": \"bob\",\r\n    \"list\": [\r\n      \"{VALUE}\"\r\n    ],\r\n    \"it's\": 1\r\n  }},\r\n  \"kept\": \"yes\"\r\n}}\r\n"
    );
    let hidden = "{\r\n  \"credentials\": <redacted>\r\n    <redacted>\r\n    <redacted>\r\n      <redacted>\r\n    <redacted>\r\n    <redacted>\r\n  <redacted>,\r\n  \"kept\": \"yes\"\r\n}\r\n";
    assert_eq!(however_cut(&json), hidden);
    let boxed: String = json
        .lines()
        .map(|line| format!("\u{2502} {line:40} \u{2502}\r\n"))
        .collect();
    let out = whole(&boxed);
    assert!(!out.contains("bob") && !out.contains(VALUE), "{out}");
    assert!(out.contains("\"kept\": \"yes\""), "{out}");
    // Cut off, as `head` does: hidden for as long as it may go on, but not past
    // the next prompt, another screen, or its bound.
    let open = format!("  \"credentials\": {{\r\n    \"pw\": \"{VALUE}\",\r\n");
    for end in ["\x1b[?2004h$ ls\r\n", "\x1b[?1049hls\r\n", "\x1b[2Jls\r\n"] {
        let out = whole(&format!("{open}{end}"));
        assert!(!out.contains(VALUE), "{out}");
        assert!(out.ends_with("ls\r\n"), "{out}");
    }
    let out = whole(&format!("{open}{}", "\"x\": 1,\r\n".repeat(4000)));
    let shown = out.matches("\"x\": 1").count();
    assert!((1500..3000).contains(&shown), "{shown} of 4000");
}

/// What follows the bracket on its line does not matter: a comment, a first
/// value, in any of the languages a settings file is written in.
#[test]
fn a_block_of_values_is_hidden_whatever_follows_its_bracket() {
    for opening in [
        "credentials: {",
        "credentials: {  // prod",
        "credentials: { // it's {prod}",
        "\"credentials\": { /* prod */",
        "credentials = { # prod",
        "credentials = {  -- prod",
        "credentials = { user = \"bob\"",
        "credentials: { user: 'bob'",
        "secret: [ # prod",
        "\u{2502} credentials: {  // prod \u{2502}",
    ] {
        let text = format!("{opening}\r\n  pw: \"{VALUE}\",\r\n}} ]\r\nshown\r\n");
        // A bracket in a comment may keep it open for longer, never shorter.
        let out = however_cut(&text);
        assert!(!out.contains(VALUE), "{text} gave {out}");
        if !opening.contains("{prod}") && !opening.contains("it's") {
            assert!(out.ends_with("shown\r\n"), "{text} gave {out}");
        }
    }
    for prose in [
        "token: [1/3 of them\r\n",
        "waiting for a token (or a secret: {maybe\r\n",
    ] {
        let out = however_cut(&format!("{prose}shown\r\n"));
        assert!(out.ends_with("\r\nshown\r\n"), "{out}");
    }
}

/// A block is hidden for 16 KiB at most, and a key that starts in it may be longer.
#[test]
fn a_private_key_is_hidden_past_the_end_of_the_block_it_starts_in() {
    // Three times the same lines, each time turned by a few characters.
    let body: Vec<String> = [0, 11, 23]
        .iter()
        .flat_map(|by| {
            random_key()
                .into_iter()
                .map(|line| format!("{}{}", &line[*by..], &line[..*by]))
        })
        .collect();
    let key = format!(
        "-----BEGIN PRIVATE KEY-----\r\n{}\r\n-----END PRIVATE KEY-----",
        body.join("\r\n")
    );
    let note = format!("  note: \"{}\",\r\n", "n".repeat(60));
    for opening in ["credentials: {", "credentials: {  // prod"] {
        for before in [0, 190, 205, 215, 230, 240] {
            let notes = note.repeat(before);
            let text = format!("{opening}\r\n{notes}  pem: `{key}`\r\n}}\r\nshown\r\n");
            let out = whole(&text);
            let left = body.iter().filter(|line| out.contains(*line)).count();
            assert_eq!(left, 0, "{opening}, {before} lines before: lines are left");
            assert!(out.ends_with("shown\r\n"), "{}", &out[out.len() - 80..]);
        }
    }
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

// -- lines wrapped at the terminal's edge ---------------------------------------

/// What each program sent to a terminal 80 columns wide, as captured, for
/// `GITHUB_TOKEN=` and a token that crosses its edge.
#[test]
fn a_token_wrapped_at_the_edge_is_hidden_as_shells_and_pagers_draw_it() {
    for (what, text) in [
        ("zsh, typed", "$ \x1b[K\x1b[?2004he\x08echo aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa GITHUB_TOKEN=ghp_0123456789abcdefg \r\x1b[Kh\rhijklmnopqrstuvwxyzA\x1b[?2004l\r\r\n"),
        ("bash, typed", "$ echo aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa GITHUB_TOKEN=ghp_0123456789abcdefg \rhijklmnopqrstuvwxyzA\r\n"),
        ("bash, pasted", "$ \x0700~echo aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa GITHUB_TOKEN=ghp_0123456789abcd \refghijklmnopqrstuvwxyzA\x0701~\r\n"),
        ("less", "\x1b[?1049h\x1b[24;1H\x1b[?1h\x1b=\rA=1\r\nxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx GITHUB_TOKEN=ghp_0123456789ab \x08cdefghijklmnopqrstuvwxyzA tail\r\nB=2"),
        ("less, after a search", "\x1b[?1049h\x1b[24;1H\x1b[?1h\x1b=\rA=1\x1b[m\r\nxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx GITHUB_TOKEN=ghp_0123456789ab\x1b[m \x08cdefghijklmnopqrstuvwxyzA tail\x1b[m\r\nB=2"),
        ("less, drawn again", "\x1b[1;1H\x1b[KA=1\x1b[m\r\n\x1b[2;1H\x1b[Kxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx GITHUB_TOKEN=ghp_0123456789ab\x1b[m \x08\x1b[3;1H\x1b[KcdefghijklmnopqrstuvwxyzA tail\x1b[m\r\n\x1b[4;1H"),
        ("vim", "\x1b[1;1HA=1\r\nxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx GITHUB_TOKEN=ghp_0123456789abb\x1b[3;1HcdefghijklmnopqrstuvwxyzA tail\r\nB=2"),
        ("zsh, pasted", "$ \x1b[K\x1b[?2004h\x1b[7mecho aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa GITHUB_TOKEN=ghp_0123456789abcdefg\x1b[7mh\x1b[7mijklmnopqrstuvwxyzA\x1b[27m\x1b[K\x1b[A\x1b[18D\x1b[27me\x1b[27mc\x1b[27mh\x1b[27mo\x1b[27m \x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27ma\x1b[27m \x1b[27mG\x1b[27mI\x1b[27mT\x1b[27mH\x1b[27mU\x1b[27mB\x1b[27m_\x1b[27mT\x1b[27mO\x1b[27mK\x1b[27mE\x1b[27mN\x1b[27m=\x1b[27mg\x1b[27mh\x1b[27mp\x1b[27m_\x1b[27m0\x1b[27m1\x1b[27m2\x1b[27m3\x1b[27m4\x1b[27m5\x1b[27m6\x1b[27m7\x1b[27m8\x1b[27m9\x1b[27ma\x1b[27mb\x1b[27mc\x1b[27md\x1b[27me\x1b[27mf\x1b[27mgh\x1b[27mi\x1b[27mj\x1b[27mk\x1b[27ml\x1b[27mm\x1b[27mn\x1b[27mo\x1b[27mp\x1b[27mq\x1b[27mr\x1b[27ms\x1b[27mt\x1b[27mu\x1b[27mv\x1b[27mw\x1b[27mx\x1b[27my\x1b[27mz\x1b[27mA\x1b[?2004l"),
    ] {
        let every: Vec<usize> = (1..text.len()).collect();
        let expected = through_at(80, text.as_bytes(), &[]);
        assert_eq!(through_at(80, text.as_bytes(), &every), expected, "{what}");
        // No four of the token's characters in a row, wherever they are.
        let shown = printed(&expected).concat();
        for part in HIDDEN.as_bytes().windows(4) {
            let part = std::str::from_utf8(part).unwrap();
            assert!(!shown.contains(part), "{what}: {part} in {expected:?}");
        }
        assert!(expected.contains("GITHUB_TOKEN"), "{what}: {expected:?}");
        assert_eq!(controls(&expected), controls(text), "{what}");
    }
}

#[test]
fn a_value_on_the_row_after_its_name_is_hidden() {
    let start = "$ export DB_PASSWORD=";
    for (what, between) in [
        ("a shell", " \r"),
        ("zsh", " \r\x1b[Kh\r"),
        ("less", " \x08"),
        ("a full row and a new one", "\r\n"),
        ("a move to the next row", "\x1b[2;1H"),
    ] {
        let columns = start.len() as u16;
        let text = format!("{start}{between}{VALUE}\r\nnext\r\n");
        let out = through_at(columns, text.as_bytes(), &[]);
        assert!(!out.contains(&VALUE[1..]), "{what}: {out:?}");
        assert!(out.ends_with("\r\nnext\r\n"), "{what}: {out:?}");
    }
    // The same in a wider terminal is two lines, and in a table two cells.
    let text = format!("{start}\r\nready\r\n");
    assert_eq!(through_at(80, text.as_bytes(), &[]), text);
    let row = "| password: |\r\n| ready     |\r\n";
    let out = through_at(13, row.as_bytes(), &[]);
    assert!(out.contains("ready"), "{out}");
    let padded = "Password:           \x1b[2;1Hrow two\r\n";
    assert_eq!(through_at(20, padded.as_bytes(), &[]), padded);
}

/// A line put together by moving in its row, then taken off the screen.
#[test]
fn a_secret_put_together_in_its_row_is_hidden_and_other_text_there_is_not() {
    for text in [
        format!("password:\x1b[1C{VALUE}\r\n"),
        format!("password:\x1b[20G{VALUE}\r\n"),
        format!("password=hun\x08\x08\x08{VALUE}\r\n"),
        format!("password:\x1b[1C{VALUE}\r\x1b[Kdone\r\n"),
        format!("password:\x1b[1C{VALUE}\rall of that is written over now\r\n"),
    ] {
        let out = however_cut_at(80, &text);
        assert!(!out.contains(&VALUE[3..]), "{text:?} gave {out:?}");
        assert_eq!(controls(&out), controls(&text), "{text:?}");
    }
    for text in [
        "\rloading 1%\rloading 20%\rloading 100%\r\n",
        "token usage 1\rtoken usage 2\r\x1b[Kdone\r\n",
        "a\x08b\x1b[5Cc\x1b[3Dd\x1b[2Ke\x1b[Af\r\n",
    ] {
        assert_eq!(however_cut_at(80, text), text);
        assert_eq!(however_cut_at(7, text), text);
    }
}

// -- output lost to a full queue --------------------------------------------------

#[test]
fn what_follows_a_gap_in_a_secret_is_hidden() {
    for (before, after, kept) in [
        (
            "push ghp_0123456789",
            "abcdefghijklmnopqrstuvwxyzA now\r\n",
            " now\r\n",
        ),
        ("password=", "hunter2secretvalue now\r\n", " now\r\n"),
        ("password=hunt", "hunter2secretvalue now\r\n", " now\r\n"),
        (
            "password=",
            "\x1b[1m  hunter2secretvalue\x1b[0m now\r\n",
            " now\r\n",
        ),
        (
            "password=\"a b ",
            "c hunter2secretvalue\" now\r\n",
            "\" now\r\n",
        ),
        (
            "Cookie: a=b; ",
            "c=hunter2secretvalue; d=e\r\nnow\r\n",
            "\r\nnow\r\n",
        ),
        (
            "{\"token\": {\"a\": 1, ",
            "\"b\": \"hunter2secretvalue\"} now\r\n",
            " now\r\n",
        ),
        // The name itself is in what was lost.
        ("ready", "hunter2secretvalue now\r\n", " now\r\n"),
        ("ready\r\n", "hunter2secretvalue now\r\n", " now\r\n"),
    ] {
        let mut redactor = StreamRedactor::default();
        let mut out = redactor.push(before.as_bytes());
        out.extend(redactor.gap());
        let earlier = String::from_utf8(out).unwrap();
        assert!(!earlier.contains("0123456789"), "{earlier}");
        let mut out = redactor.push(after.as_bytes());
        out.extend(redactor.finish());
        let out = String::from_utf8(out).unwrap();
        assert!(
            !out.contains("hunter2") && !out.contains("mnopqrstuv"),
            "{before:?}: {out:?}"
        );
        assert!(out.ends_with(kept), "{before:?}: {out:?}");
    }
}

// -- values longer than what is held ------------------------------------------------

#[test]
fn a_long_value_with_spaces_is_hidden_to_its_own_end() {
    let words = format!("word {VALUE} ").repeat(1500);
    let pairs = format!("a={VALUE}; ").repeat(1500);
    for (text, end) in [
        (format!("password=\"{words}\" after\r\n"), "\" after\r\n"),
        (format!("password='{words}' after\r\n"), "' after\r\n"),
        (
            format!("{} password=\"{words}\" after\r\n", "x ".repeat(6000)),
            "\" after\r\n",
        ),
        (
            format!("{{\"password\":\"{words}\",\"x\":1}}\r\n"),
            "\",\"x\":1}\r\n",
        ),
        (
            format!("{{\"token\":{{\"a\":\"{words}\"}},\"x\":1}}\r\n"),
            ",\"x\":1}\r\n",
        ),
        (format!("Cookie: {pairs}\r\nafter\r\n"), "\r\nafter\r\n"),
        (
            format!("Authorization: Digest {pairs}\r\nafter\r\n"),
            "\r\nafter\r\n",
        ),
        (
            format!("password=\"{}", words.replace("word", "\x1b[1mword\x1b[0m")),
            "\x1b[0m",
        ),
    ] {
        for size in [1024, 40_000] {
            let cuts: Vec<usize> = (1..text.len()).step_by(size).collect();
            let out = through_at(80, text.as_bytes(), &cuts);
            assert!(!out.contains(VALUE), "{:?}", &text[..30]);
            assert!(
                out.trim_end_matches(' ').ends_with(end),
                "{:?}",
                &text[..30]
            );
        }
    }
}

/// Any mixture at all, bytes that are not text and moves over what is there
/// included: read alike however it is cut, at any width.
#[test]
fn any_output_is_read_alike_however_it_is_cut_at_every_width() {
    let long = "x".repeat(200);
    let words = "x y ".repeat(300);
    let pieces: [&[u8]; 44] = [
        b"\r",
        b"\n",
        b"\x08",
        b"\x1b[K",
        b"\x1b[1K",
        b"\x1b[2K",
        b"\x1b[A",
        b"\x1b[2A",
        b"\x1b[B",
        b"\x1b[3C",
        b"\x1b[5D",
        b"\x1b[7G",
        b"\x1b[2;1H",
        b"\x1b[H",
        b"\x1b[2J",
        b"\x1b[J",
        b"\x1b[1m",
        b"\x1b[?2004h",
        b"\x1b[?1049h",
        b"\x1b7",
        b"\x1bM",
        b"\x1bD",
        b"\x1bE",
        b"\t",
        b" ",
        b"\x1b]0;token=abc\x07",
        "\u{6f22}\u{5b57}".as_bytes(),
        b"\xff",
        b"\xe6\xbc",
        b"a",
        TOKEN.as_bytes(),
        b"password=",
        b"\"token\": {",
        b"\"a\": \"b\",",
        b"}",
        b"]",
        b"\"",
        b"\\",
        b"Cookie: a=b; c=d",
        b"-----BEGIN PRIVATE KEY-----",
        b"-----END PRIVATE KEY-----",
        b"QUJDREVGR0hJSktMTU5PUFFSU1RV",
        long.as_bytes(),
        words.as_bytes(),
    ];
    let mut seed = 0x1234_5678_9abc_def1u64;
    let mut next = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let read = |columns: u16, output: &[u8], size: usize| {
        let mut redactor = StreamRedactor::default();
        redactor.resize(columns);
        let mut out = Vec::new();
        for chunk in output.chunks(size) {
            out.extend(redactor.push(chunk));
        }
        out.extend(redactor.finish());
        out
    };
    for round in 0..400 {
        let output: Vec<u8> = (0..next(80) + 1)
            .flat_map(|_| pieces[next(pieces.len())])
            .copied()
            .collect();
        for columns in [0, 20, 80] {
            let expected = read(columns, &output, usize::MAX);
            for size in [1, 7, 1024] {
                assert!(
                    read(columns, &output, size) == expected,
                    "round {round}, {columns} columns, {size} at a time: {:?}",
                    String::from_utf8_lossy(&output)
                );
            }
        }
    }
}

/// Every sequence that is read, with numbers no terminal has: what is held for a
/// line is bounded (`place` asserts it), nothing panics, and nothing is lost.
#[test]
fn numbers_no_terminal_has_cost_no_memory_and_lose_nothing() {
    let numbers = [
        "0",
        "1",
        "79",
        "80",
        "81",
        "4096",
        "4097",
        "65535",
        "65536",
        "20000000",
        "4294967296",
        "9223372036854775807",
        "18446744073709551614",
        "18446744073709551615",
        "99999999999999999999999999999999999999999999",
    ];
    let after = [
        "a\x08\x1b[K",
        "ab\x1b[1K",
        "\x1b[2K\t\x08b",
        "\u{6f22}\rx",
        "\r\nc",
    ];
    for last in "ABCDEFGHIJKLMPSTXZ`abcdefghlmnrsu".chars() {
        for number in numbers {
            for sequence in [
                format!("\x1b[{number}{last}"),
                format!("\x1b[1;{number}{last}"),
                format!("\x1b[{number};{number};{number}{last}"),
                format!("\x1b[?{number}{last}"),
            ] {
                let text: String = after
                    .iter()
                    .map(|after| format!("ab{sequence}{after}{sequence}"))
                    .collect();
                for columns in [0, 1, 2, 80, 4096, 4097, u16::MAX] {
                    let out = through_at(columns, text.as_bytes(), &[7]);
                    assert_eq!(out, text, "{columns} columns");
                }
            }
        }
    }
}

/// The same numbers in random output, between all that moves the cursor, resized
/// as it goes. `place` asserts what is held for the line; this, all the rest.
#[test]
fn random_output_with_extreme_numbers_is_bounded_and_loses_nothing() {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut below = |most: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % most as u64) as usize
    };
    let numbers = [
        0,
        1,
        2,
        7,
        79,
        80,
        81,
        4095,
        4096,
        4097,
        65_535,
        65_536,
        10_000_000,
        1 << 32,
        1 << 63,
        (1 << 64) - 2,
        (1 << 64) - 1,
        u128::MAX,
    ];
    let lasts = b"ABCDEFGHIJKLMPSTXZ`abcdefghlmnrsu";
    let long = "x".repeat(300);
    let prints = [
        "a", "\x08", "\r", "\t", "\n", "\r\n", "token: ", "\u{6f22}", "\x1b[K", " ", "\x1bM", &long,
    ];
    let widths = [0, 1, 2, 80, 200, 4096, 4097, u16::MAX];
    let count = |text: &[u8], of: u8| text.iter().filter(|byte| **byte == of).count();
    for case in 0..120 {
        let mut redactor = StreamRedactor::default();
        let (mut printed, mut out) = (Vec::new(), Vec::new());
        for _ in 0..60 {
            if below(8) == 0 || printed.is_empty() {
                redactor.resize(widths[below(widths.len())]);
            }
            let mut chunk = String::new();
            for _ in 0..1 + below(40) {
                if below(2) == 0 {
                    chunk.push_str(prints[below(prints.len())]);
                    continue;
                }
                chunk.push_str(["\x1b[", "\x1b[?"][below(8) / 7]);
                for part in 0..1 + below(3) {
                    let number = numbers[below(numbers.len())];
                    chunk.push_str(&format!("{}{number}", if part > 0 { ";" } else { "" }));
                }
                chunk.push(char::from(lasts[below(lasts.len())]));
            }
            printed.extend_from_slice(chunk.as_bytes());
            out.extend(redactor.push(chunk.as_bytes()));
            let held = redactor.raw.capacity() + redactor.view.capacity();
            assert!(held < 1 << 20, "case {case}: {held} bytes are held");
        }
        out.extend(redactor.finish());
        for control in *b"\x1b\r\n\x08" {
            let (was, is) = (count(&printed, control), count(&out, control));
            assert_eq!(was, is, "case {case}: {control:#x}");
        }
    }
}

/// The program does not know of the new size when it prints on.
#[test]
fn a_resize_in_the_middle_of_a_secret_does_not_split_it() {
    let resized = |before: &str, after: &str| {
        let mut redactor = StreamRedactor::default();
        redactor.resize(80);
        let mut out = redactor.push(before.as_bytes());
        for columns in [120, 60, 60] {
            redactor.resize(columns);
        }
        out.extend(redactor.push(after.as_bytes()));
        out.extend(redactor.finish());
        String::from_utf8(out).unwrap()
    };
    for text in [
        format!("password={VALUE} ok\r\nnext\r\n"),
        format!("push {TOKEN} ok\r\nnext\r\n"),
        format!("password=\"a {VALUE} b\" ok\r\nnext\r\n"),
        format!("password:\x1b[1C{VALUE} ok\r\nnext\r\n"),
        format!("password=\x1b[1m{VALUE}\x1b[0m ok\r\nnext\r\n"),
        format!("Cookie: a=b;\x1b[1Cc={VALUE}\r\nnext\r\n"),
        format!("{{\"token\": {{\"a\": 1,\r\n \"b\": \"{VALUE}\"}}}}\r\nnext\r\n"),
        format!(
            "{} {} \r{} ok\r\nnext\r\n",
            "x".repeat(59),
            &TOKEN[..20],
            &TOKEN[20..]
        ),
    ] {
        // A row that wraps for the old size after the new one is known does not
        // look full, so that line is only resized once it has wrapped.
        let from = if text.starts_with('x') { 82 } else { 0 };
        for (at, _) in text.char_indices().skip(from) {
            let out = resized(&text[..at], &text[at..]);
            for part in VALUE
                .as_bytes()
                .windows(8)
                .chain(HIDDEN.as_bytes().windows(8))
            {
                let part = std::str::from_utf8(part).unwrap();
                assert!(!out.contains(part), "resized at {at} of {text:?}: {out:?}");
            }
            assert!(out.ends_with("next\r\n"), "{out:?}");
        }
    }
}

/// Looking at a long line again for every character printed over it takes time
/// that every session waits for. Past a bound the rest of the line is hidden, if
/// there is anything about it that a secret has.
#[test]
fn a_line_printed_over_too_often_is_hidden_to_its_end_and_no_further() {
    let name = format!("{} token: ", "x".repeat(3900));
    let over = "a\x08b\x08".repeat(3000);
    // CPU time, so that a busy machine does not count.
    let started = crate::sysload::try_thread_cpu();
    let out = however_cut_in(80, &format!("{name}{over}{VALUE}\r\nshown\r\n"), 1000);
    assert!(!out.contains(VALUE), "saved after {over:.8}");
    assert!(
        out.ends_with("\r\nshown\r\n"),
        "{:?}",
        &out[out.len() - 40..]
    );
    // Nor printed whole again and again, by what looks for more each time.
    let whole = ["x", "y"].map(|fill| format!("token: {}\r", fill.repeat(3990)));
    let text = format!("{}{VALUE}\r\nshown\r\n", whole.concat().repeat(150));
    let mut redactor = StreamRedactor::default();
    let mut out = redactor.push(text.as_bytes());
    out.extend(redactor.finish());
    let out = String::from_utf8(out).unwrap();
    assert!(!out.contains(VALUE) && out.ends_with("\r\nshown\r\n"));
    assert!(out.len() < text.len() / 10, "{} bytes are left", out.len());
    // Nor many lines, each printed over less often than that.
    let line = format!("{}\r\n", whole.concat().repeat(4));
    let out = through_at(4096, line.repeat(100).as_bytes(), &[]);
    assert_eq!(out.matches("\r\n").count(), 100);
    crate::sysload::if_clock(
        "a_line_printed_over_too_often_is_hidden_to_its_end_and_no_further",
        started.map(crate::sysload::cpu_since),
        |took| {
            let most = crate::test_support::coverage_relaxed(std::time::Duration::from_secs(10));
            assert!(took < most, "{took:?}");
        },
    );
    // One with nothing like a secret on it is saved as it is.
    let clean = format!("{}{over}\r\nshown\r\n", "x".repeat(3900));
    assert!(however_cut_in(80, &clean, 1000) == clean);
    // Nor is a short one, such as a progress bar, soon.
    let progress = "\rrefreshing the token: 45%".repeat(300);
    let out = however_cut_in(80, &progress, 1000);
    assert!(out.matches("refreshing").count() == 300);
}

/// What was printed last before the line is hidden is looked at too, on whichever
/// redraw that comes: here the 17th.
#[test]
fn a_value_printed_just_before_a_line_is_hidden_is_not_saved() {
    let line = format!("{} password: {}\r", "x".repeat(3890), ".".repeat(20));
    let there = "\x1b[3902G";
    for redraws in 1..40 {
        let mut text = line.clone();
        for redraw in 0..redraws {
            text += there;
            text += &["a", "b"][redraw % 2].repeat(20);
        }
        text += &format!("{there}{VALUE}\x1b[1C!\r\nshown\r\n");
        let out = through_at(4096, text.as_bytes(), &[]);
        assert!(!out.contains(VALUE), "{redraws} redraws");
        assert!(out.ends_with("shown\r\n"));
    }
}

/// The same whole, and in pieces of `size`.
fn however_cut_in(columns: u16, text: &str, size: usize) -> String {
    let whole = through_at(columns, text.as_bytes(), &[]);
    let cuts: Vec<usize> = (1..text.len()).step_by(size).collect();
    assert!(through_at(columns, text.as_bytes(), &cuts) == whole);
    whole
}
