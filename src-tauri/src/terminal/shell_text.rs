// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What may be typed at a shell. `send` types a simple whole line; `exec` takes
//! anything else. Neither may define a name or leave something to run at a later
//! line.
//!
//! The policy judges the text of a command; it is not a sandbox. What a command
//! starts is only as trustworthy as the shell it runs in.
//!
//! The reading is deliberately stricter than a shell's: text it cannot follow
//! is refused.

/// Why `text` may not be typed at a shell, or `None`. `cmd` says the shell is
/// Windows' own, where a few more characters are refused. `pasted`
/// says the text goes as one paste, so its line endings submit nothing.
pub(crate) fn refusal(text: &str, cmd: bool, pasted: bool) -> Option<&'static str> {
    if text.contains('\t') {
        return Some("a Tab is not typed at a shell; use spaces");
    }
    // Refused wherever it stands.
    if text.contains('!') {
        return Some("`!` is not typed at a shell");
    }
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let body = text.trim_end_matches('\n');
    if cmd && (body.contains(['\'', '^', '%']) || body.contains("\\\"")) {
        return Some(
            "', ^, % and \\\" are not typed into the Windows shell (cmd.exe or PowerShell)",
        );
    }
    if body.lines().any(|line| line.trim_start().starts_with('^')) {
        return Some("a line starting with ^ is not typed at a shell");
    }
    if !pasted && body.contains('\n') {
        return Some("this shell takes one line at a time");
    }
    scan(body)
}

/// Why `text` may not be run at all, or `None`: it defines a function or an
/// alias, brings a line of history back, leaves something to run at a later
/// line, or turns job control off.
pub(crate) fn definition(text: &str) -> Option<&'static str> {
    const DEFINES: &str = "function and alias definitions are not allowed";
    const HISTORY: &str = "fc and r are not allowed";
    const KEYS: &str = "bind, bindkey and zle are not allowed";
    const EQUALS: &str = "a command word starting with = is not allowed";
    const LATER: &str = "trap is not allowed";
    const TABLES: &str =
        "a word holding functions[, aliases[ or commands[ is not allowed, quoted or not";
    const PROMPT: &str = "a word holding PROMPT_COMMAND is not allowed, quoted or not";
    const JOBS: &str = "turning job control off is not allowed";
    const HISTORY_CHARS: &str = "a word holding histchars is not allowed, quoted or not";
    let table = |text: &str| {
        ["aliases[", "functions[", "commands["]
            .iter()
            .any(|entry| text.contains(entry))
    };

    let (bare, commands) = words(text);

    let bytes = bare.as_bytes();
    let parens = bytes.iter().enumerate().any(|(at, &b)| {
        b == b'('
            && bare[at + 1..]
                .trim_start_matches([' ', '\t'])
                .starts_with(')')
            && !bare[..at].trim_end_matches([' ', '\t']).ends_with('=')
    });
    if parens {
        return Some(DEFINES);
    }
    if table(&bare) {
        return Some(TABLES);
    }

    for command in &commands {
        // These words are refused wherever they stand, except where they are
        // only printed.
        let prints = prints_only(command);
        for (at, word) in command.iter().enumerate() {
            if prints && at > 0 && !word.expands {
                continue;
            }
            if table(&word.text) {
                return Some(TABLES);
            }
            if word.text.contains("PROMPT_COMMAND") {
                return Some(PROMPT);
            }
            // Both spellings.
            if word.text.contains("histchars") || word.text.contains("HISTCHARS") {
                return Some(HISTORY_CHARS);
            }
        }
        let words: Vec<String> = command.iter().map(|word| word.text.clone()).collect();
        if words.iter().any(|word| {
            ["aliases", "galiases", "saliases", "functions", "commands"]
                .iter()
                .any(|table| {
                    word.strip_prefix(table)
                        .is_some_and(|rest| rest.starts_with('=') || rest.starts_with("+="))
                })
        }) {
            return Some(DEFINES);
        }
        let Some((name, args)) = command_of(&words) else {
            continue;
        };
        match name {
            "function" | "alias" => return Some(DEFINES),
            "fc" | "r" => return Some(HISTORY),
            "bind" | "bindkey" | "zle" => return Some(KEYS),
            _ if name.starts_with('=') => return Some(EQUALS),
            "trap" => return Some(LATER),
            "hash"
                if args.iter().any(|arg| {
                    arg.contains('=') || (arg.starts_with('-') && arg.contains('p'))
                }) =>
            {
                return Some(DEFINES);
            }
            "set" | "setopt" | "unsetopt" if job_control_off(name, args) => return Some(JOBS),
            _ => {}
        }
    }
    None
}

/// A word with its quoting removed, and whether the shell expands anything in
/// it.
#[derive(Default)]
struct Word {
    text: String,
    expands: bool,
}

/// Whether `command` is a plain `printf` that does nothing with its words but
/// print them: named as such, no option, and a literal format of strings.
fn prints_only(command: &[Word]) -> bool {
    let [name, format, ..] = command else {
        return false;
    };
    name.text == "printf"
        && !name.expands
        && !format.expands
        && !format.text.starts_with('-')
        && formats_strings(&format.text)
}

/// Whether every conversion in `format` takes its argument as text.
fn formats_strings(format: &str) -> bool {
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        let plain = match c {
            '\\' => matches!(chars.next(), Some('n' | 't' | 'r' | '\\' | '\'' | '"')),
            '%' => matches!(
                chars.find(|c| !matches!(c, '-' | '+' | ' ' | '#' | '.' | '0'..='9')),
                Some('s' | 'b' | 'q' | 'c' | '%')
            ),
            _ => true,
        };
        if !plain {
            return false;
        }
    }
    true
}

/// Whether `set`, `setopt` or `unsetopt` with `args` turns job control off.
/// Option names are matched in any case and with any underscores.
fn job_control_off(command: &str, args: &[String]) -> bool {
    let option = |arg: &str| arg.replace('_', "").to_ascii_lowercase();
    args.iter().enumerate().any(|(at, arg)| {
        let next = args.get(at + 1).map(|next| option(next));
        let flags = |sign: char| arg.strip_prefix(sign).unwrap_or_default();
        match command {
            "set" => {
                flags('+').contains('m')
                    || (flags('+').ends_with('o') && next.as_deref() == Some("monitor"))
                    || (flags('-').ends_with('o') && next.as_deref() == Some("nomonitor"))
            }
            "setopt" => option(arg) == "nomonitor" || flags('+').contains('m'),
            _ => option(arg) == "monitor" || flags('-').contains('m'),
        }
    })
}

/// The command a simple command's words run, and its arguments: past
/// assignments, redirections and the words that only introduce a command.
fn command_of(words: &[String]) -> Option<(&str, &[String])> {
    const BEFORE: [&str; 14] = [
        "command",
        "builtin",
        "exec",
        "eval",
        "time",
        "then",
        "do",
        "else",
        "elif",
        "if",
        "while",
        "until",
        "noglob",
        "nocorrect",
    ];
    let mut at = 0;
    let mut introduced = false;
    while let Some(word) = words.get(at) {
        let redirect = word.trim_start_matches(|c: char| c.is_ascii_digit());
        if redirect.starts_with(['<', '>']) {
            // A bare operator takes the next word.
            at += if redirect.trim_start_matches(['<', '>']).is_empty() {
                2
            } else {
                1
            };
        } else if BEFORE.contains(&word.as_str()) || word == "coproc" || word == "-" {
            introduced = true;
            at += 1;
        } else if is_assignment(word) || (introduced && word.starts_with('-')) {
            at += 1;
        } else {
            return Some((word, &words[at + 1..]));
        }
    }
    None
}

/// Whether `word` sets a variable: `name=`, `name+=` or `name[…]=`.
fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let name = name.strip_suffix('+').unwrap_or(name);
    let name = name.split_once('[').map_or(name, |(name, _)| name);
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `text` with every quoted or escaped character blanked, and the words of each
/// simple command in it with their quoting removed.
fn words(text: &str) -> (String, Vec<Vec<Word>>) {
    let mut bare = String::with_capacity(text.len());
    let mut commands = vec![Vec::new()];
    let mut word: Option<Word> = None;
    let mut quote = None;
    let mut chars = text.chars();
    let end = |word: &mut Option<Word>, commands: &mut Vec<Vec<Word>>| {
        if let (Some(word), Some(command)) = (word.take(), commands.last_mut()) {
            command.push(word);
        }
    };
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(open), _) if c == open => {
                quote = None;
                bare.push('_');
            }
            (Some('"'), '\\') => {
                if let Some(next) = chars.next() {
                    let word = word.get_or_insert_default();
                    if !"$`\"\\\n".contains(next) {
                        word.text.push('\\');
                    }
                    word.text.push(next);
                    bare.push_str("__");
                }
            }
            (Some(open), _) => {
                let word = word.get_or_insert_default();
                word.expands |= open == '"' && matches!(c, '$' | '`');
                word.text.push(c);
                bare.push('_');
            }
            (None, '\\') => {
                // A backslash at a line's end joins the lines.
                if let Some(next) = chars.next().filter(|&next| next != '\n') {
                    word.get_or_insert_default().text.push(next);
                    bare.push('_');
                }
            }
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_default();
                bare.push('_');
            }
            (None, ' ' | '\t') => {
                end(&mut word, &mut commands);
                bare.push(' ');
            }
            // `${name}` is part of its word.
            (None, '{') if word.as_ref().is_some_and(|word| word.text.ends_with('$')) => {
                bare.push(c);
                for inner in chars.by_ref() {
                    word.get_or_insert_default().text.push(inner);
                    bare.push(inner);
                    if inner == '}' {
                        break;
                    }
                }
            }
            (None, ';' | '&' | '|' | '\n' | '\r' | '(' | ')' | '{' | '}' | '`') => {
                end(&mut word, &mut commands);
                commands.push(Vec::new());
                bare.push(c);
            }
            (None, _) => {
                let word = word.get_or_insert_default();
                word.expands |= matches!(c, '$' | '*' | '?' | '[');
                word.text.push(c);
                bare.push(c);
            }
        }
    }
    end(&mut word, &mut commands);
    (bare, commands)
}

/// A construct the shell is inside; it asks for another line until each closes.
#[derive(Clone, Copy, PartialEq)]
enum Open {
    Single,
    Double,
    Backtick,
    Paren,
    /// `((`, where `<<` shifts.
    Arithmetic,
    Brace,
}

fn scan(body: &str) -> Option<&'static str> {
    const UNFINISHED: &str =
        "the line is not complete (an open quote, bracket, pipe or trailing backslash), so the shell would join the next text to it; send the whole command at once";
    let mut open: Vec<Open> = Vec::new();
    let mut chars = body.chars().peekable();
    let mut before = None;
    while let Some(c) = chars.next() {
        let inside = open.last().copied();
        let next = chars.peek().copied();
        if inside == Some(Open::Single) {
            if c == '\'' {
                open.pop();
            }
            before = Some(c);
            continue;
        }
        let quoted = inside == Some(Open::Double);
        match c {
            '\\' => {
                if chars.next().is_none() {
                    return Some(UNFINISHED);
                }
            }
            '`' if inside == Some(Open::Backtick) => {
                open.pop();
            }
            '`' => open.push(Open::Backtick),
            '"' if quoted => {
                open.pop();
            }
            '"' => open.push(Open::Double),
            '$' if next == Some('(') => {
                chars.next();
                if chars.next_if_eq(&'(').is_some() {
                    open.push(Open::Arithmetic);
                } else {
                    open.push(Open::Paren);
                }
            }
            _ if quoted => {}
            '\'' => open.push(Open::Single),
            '$' if next == Some('\'') => {
                return Some("$'...' quoting is not read; use ordinary quotes");
            }
            '<' if next == Some('<') && !open.contains(&Open::Arithmetic) => {
                return Some("a here-document is not read here; write the file another way");
            }
            '#' if before.is_none_or(|b| b.is_whitespace() || ";&|(".contains(b)) => {
                return Some("a # comment is not read the same by every shell; leave it out");
            }
            '(' if chars.next_if_eq(&'(').is_some() => open.push(Open::Arithmetic),
            '(' => open.push(Open::Paren),
            ')' if inside == Some(Open::Arithmetic) && chars.next_if_eq(&')').is_some() => {
                open.pop();
            }
            ')' if inside == Some(Open::Paren) => {
                open.pop();
            }
            '{' => open.push(Open::Brace),
            '}' if inside == Some(Open::Brace) => {
                open.pop();
            }
            _ => {}
        }
        before = Some(c);
    }
    let end = body.trim_end();
    (!open.is_empty() || end.ends_with('|') || end.ends_with("&&")).then_some(UNFINISHED)
}

#[cfg(test)]
mod tests {
    use super::{definition, refusal};

    #[test]
    fn simple_lines_and_plain_answers_pass() {
        for text in [
            "echo hi",
            "y",
            "1\n",
            "git commit -m \"done\"",
            "echo \"$(git rev-parse \"HEAD\")\"",
            "printf '%s\\n' 'a (b' \"${HOME}\"",
            "echo $# a#b",
            "find . -name x -exec ls {} \\;",
            "sleep 1 &",
            "cd \"C:\\Program Files\"",
            "echo $((1<<2))",
            "(( x = (1 + 2) << 3 ))",
            "x=--forc; git push $x",
        ] {
            assert_eq!(refusal(text, false, false), None, "{text:?}");
        }
    }

    #[test]
    fn a_line_the_shell_would_wait_on_is_refused() {
        for text in [
            "git pu\\",
            "git pu\\\n",
            "echo \"a",
            "echo 'a",
            "echo `a",
            "echo $(a",
            "echo \"$(a \"",
            "echo $((1<<2)",
            "(cd /",
            "f() {",
            "curl example.invalid |",
            "true &&",
            "false ||",
            "cat <<EOF",
            "echo $'a\\'",
            "echo hi # it",
        ] {
            assert!(refusal(text, false, false).is_some(), "{text:?}");
        }
    }

    #[test]
    fn what_the_shell_rewrites_after_the_judgment_is_refused() {
        for text in [
            "git push --forc\t",
            "git push !$",
            "!!",
            "echo !\"",
            "echo \"done!\"",
            "! false",
            "echo 'a!'",
            "echo \"$(echo '!!')\"",
            "echo a\\!",
            "^a^b",
            "true\n ^a^b",
        ] {
            assert!(refusal(text, false, true).is_some(), "{text:?}");
        }
        assert!(refusal("echo a\necho b", false, false).is_some());
        assert_eq!(refusal("echo a\necho b", false, true), None);
    }

    #[test]
    fn a_definition_of_any_name_is_refused() {
        for text in [
            "alias g=git",
            "true; alias x='git push'",
            "\\alias x=y",
            "'al'ias x=y",
            "command alias x=y",
            "git() { :; }",
            "git () { :; }",
            "git ( ) { :; }",
            "'git'() { :; }",
            "g\\it() { :; }",
            "build() { make; }",
            "printf(){ :; }",
            "function gh { :; }",
            "function a git { :; }",
            "if true; then function x { :; }; fi",
            "(pkill(){ :; })",
            "aliases[git]=x",
            "functions[git]='echo'",
            "typeset 'functions[git]=echo'",
            "printf -v 'functions[git]' echo",
            "commands[git]=x",
            "print -v 'commands[git]' x",
            "commands+=(git x)",
            "hash git=x",
            "hash -p x git",
            "builtin hash -rp x git",
            "printf -v line '%s' 'functions[0]'",
            "print -v 'functions[git]' 'echo x'",
            "getopts a 'functions[git]' -a",
            "print -r x | sysread 'functions[git]'",
            "zstat -A 'functions[git]' /etc/hosts",
            "set -A 'functions[git]' 'echo x'",
            "printf '%d\\n' 'functions[git]=7'",
            "printf '%.*s' 'functions[git]=3' abc",
            "printf '%s%n' x 'functions[git]'",
            "printf '\\x25d' 'functions[git]=7'",
            "printf \"$f\" 'functions[git]=7'",
            "printf -- '%s' 'functions[git]'",
            "builtin printf '%s' 'functions[git]'",
            "command printf '%s' 'functions[git]'",
            "$p '%s' 'functions[git]'",
            "printf '%s' \"${functions[git]::=x}\"",
            "printf '%s' \"$((functions[git]=9))\"",
            "grep -F 'functions[' a.js",
            "printf -v'aliases[git]' echo",
            "read -r 'functions[git]'",
            "aliases+=(git echo)",
        ] {
            assert!(definition(text).is_some(), "{text:?}");
        }
    }

    #[test]
    fn what_runs_later_or_hides_a_job_is_refused() {
        for text in [
            "fc -s old=new",
            "r old=new",
            "true && fc -s",
            "builtin fc -s",
            "trap 'git push' DEBUG",
            "PROMPT_COMMAND='git push'",
            "export PROMPT_COMMAND+=x",
            "printf -v PROMPT_COMMAND x",
            "set +m",
            "set -e +m",
            "set +o monitor",
            "set -o NO_MONITOR",
            ": ${PROMPT_COMMAND:=x}",
            "for PROMPT_COMMAND in x; do :; done",
            "print -v PROMPT_COMMAND x",
            "histchars='%^#'",
            "HISTCHARS='%^#'",
            "export histchars=e",
            ": ${histchars:=e}",
            "read histchars",
            "true; print -v HISTCHARS e",
            "bindkey -s x y",
            "bind -x '\"a\": b'",
            "zle -N x",
            "=git status",
            "command =git status",
            "setopt nomonitor",
            "setopt NO_MONITOR",
            "unsetopt monitor",
        ] {
            assert!(definition(text).is_some(), "{text:?}");
        }
    }

    #[test]
    fn a_name_that_defines_nothing_passes() {
        for text in [
            "x=--forc; y=e",
            "git log --grep alias",
            "printf '%s' 'return this.functions[0];' > f.js",
            "printf '%s\\n' 'const a = aliases[name];' 'function f() { return a; }' > a.js",
            "printf '%-10s|\\t%b %q %c %%\\n' 'functions[0]' 'aliases[x]'",
            "printf '%s\\n' 'commands[0]' 'PROMPT_COMMAND'",
            "hash -r",
            "hash git",
            "echo a =b",
            "x==y; [ a = b ]",
            "echo function r fc trap",
            "git commit -m \"fix run()\"",
            "python3 -c 'print(1) if f() else 0'",
            "files=()",
            "files+=(a b)",
            "echo ${r} $(( 1 + (2) ))",
            "find . \\( -name a \\) -print",
            "set -e",
            "set -m",
            "setopt monitor",
            "npm run dev &",
        ] {
            assert_eq!(definition(text), None, "{text:?}");
        }
    }

    #[test]
    fn the_windows_shell_takes_nothing_it_reads_otherwise() {
        for text in [
            "echo ' & del x'",
            "git push --f^orce",
            "echo \"a\\\" & del x\"",
            "git push %FLAG%",
        ] {
            assert!(refusal(text, true, false).is_some(), "{text:?}");
        }
        assert_eq!(refusal("ping -n 60 127.0.0.1", true, false), None);
        assert_eq!(refusal("echo \"a b\"", true, false), None);
    }
}
