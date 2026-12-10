//! The one parser that turns raw PTY bytes into attention signals.
//!
//! Agent CLIs do not have a private channel to their terminal: everything they
//! can say about "I need you" travels in the same byte stream as their drawing.
//! Four conventions carry it, and which one arrives depends on what the CLI
//! decided the terminal supports:
//!
//! * `BEL` (`0x07`) — Claude Code's `terminal_bell` channel and Codex's `bel`
//!   notification method, which is also Codex's fallback when its OSC 9 probe
//!   fails.
//! * `OSC 9` — `ESC ] 9 ; <message> ST`, iTerm2's notification command. Claude
//!   Code's `iterm2` channel and Codex's `osc9` method both emit it.
//! * `OSC 777` — `ESC ] 777 ; notify ; <title> ; <body> ST`, the rxvt
//!   convention that Ghostty and kitty also accept.
//! * `OSC 99` — kitty's desktop notification protocol, which Claude Code's
//!   `kitty` channel emits. Chunked and optionally base64.
//!
//! Three properties matter more than breadth of coverage here:
//!
//! 1. **A read boundary is not a token boundary.** A PTY read splits an escape
//!    sequence wherever it likes, so this is a resumable state machine over the
//!    whole session rather than a search over one buffer.
//! 2. **A payload that did not fit is not a payload.** Every accumulator is
//!    bounded, and an overflowed one is *discarded* at its terminator rather
//!    than delivered short — a notification body cut in half is a lie about
//!    what the agent said.
//! 3. **A `BEL` is only a bell in the ground state.** `BEL` is also the legal
//!    terminator of an OSC string, so a parser that scanned for the byte alone
//!    would ring once for every window title an agent sets.
//!
//! The conspicuous non-signal is `OSC 9 ; 4` — ConEmu's progress report, which
//! Windows Terminal and Claude Code's own progress bar both emit, many times a
//! second, for the whole length of a task. It shares an identifier with the
//! notification form and it is the single loudest thing this module must not
//! mistake for a message.

use super::text::sanitize;

/// What a CLI asked the terminal to tell the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signal {
    /// Which convention carried it. Reported so the UI and the logs can say
    /// what the agent actually did, not what we inferred it meant.
    pub channel: Channel,
    /// The heading the CLI supplied, when it supplied one.
    pub title: Option<String>,
    /// The message the CLI supplied, when it supplied one. A bare `BEL`
    /// carries neither, and that absence is deliberately not filled in here.
    pub body: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Bell,
    Osc9,
    Osc777,
    Osc99,
}

impl Channel {
    pub fn label(self) -> &'static str {
        match self {
            Self::Bell => "bell",
            Self::Osc9 => "osc9",
            Self::Osc777 => "osc777",
            Self::Osc99 => "osc99",
        }
    }

    pub fn urgency(self) -> super::bridge::Urgency {
        match self {
            Self::Bell | Self::Osc9 | Self::Osc777 | Self::Osc99 => {
                super::bridge::Urgency::Informational
            }
        }
    }

    pub fn is_bare_bell(self) -> bool {
        matches!(self, Self::Bell)
    }
}

/// Largest OSC payload assembled before the sequence is abandoned.
///
/// Four kibibytes is far past any real notification and far short of a memory
/// problem. Past it the scanner keeps tracking the terminator — it must, or
/// the rest of the stream would be parsed as if it were still inside the
/// string — but drops what it has and emits nothing.
const MAX_OSC_BYTES: usize = 4096;

/// Largest identifier accepted before an OSC is treated as malformed.
const MAX_IDENT_BYTES: usize = 8;

/// Largest assembled kitty notification, across all of its chunks.
const MAX_CHUNKED_BYTES: usize = 4096;

/// How many chunks one kitty notification may be split into.
const MAX_CHUNKS: usize = 64;

/// How many part-assembled kitty notifications are tracked at once. A CLI that
/// starts notifications and never finishes them cannot grow this map.
const MAX_PENDING_CHUNKED: usize = 4;

/// Signals returned from a single [`Scanner::feed`].
///
/// A read of nothing but `BEL` would otherwise produce thousands of signals
/// for a hub that is going to coalesce them into one anyway. The overflow is
/// counted rather than dropped silently.
const MAX_SIGNALS_PER_FEED: usize = 16;

/// Structured shell/agent telemetry events retained between drains.
const MAX_TELEMETRY_BUFFER: usize = 32;

/// Maximum ground-state bytes buffered per line when scanning for loopback URLs.
const MAX_LINE_SCAN_BYTES: usize = 512;

/// Semantic shell prompt/command boundary markers (`OSC 133`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ShellMark {
    PromptStart,
    CommandStart,
    CommandExecuted,
    CommandFinished { exit_code: Option<i32> },
}

/// Herdr-compatible terminal agent coordination states (`OSC 7501`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HerdrState {
    Working,
    Blocked,
    Idle,
    Done,
    Error,
}

impl HerdrState {
    pub fn parse(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "working" | "running" => Some(Self::Working),
            "blocked" | "waiting" | "needs_input" => Some(Self::Blocked),
            "idle" => Some(Self::Idle),
            "done" | "completed" => Some(Self::Done),
            "error" | "failed" => Some(Self::Error),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Blocked => "blocked",
            Self::Idle => "idle",
            Self::Done => "done",
            Self::Error => "error",
        }
    }

    pub fn urgency(self) -> super::bridge::Urgency {
        match self {
            Self::Working | Self::Idle => super::bridge::Urgency::Clear,
            Self::Blocked => super::bridge::Urgency::Blocking,
            Self::Done => super::bridge::Urgency::Informational,
            Self::Error => super::bridge::Urgency::Error,
        }
    }

    /// Maps a Herdr state onto the closed [`super::bridge::EVENTS`] vocabulary
    /// so terminal-emitted agent statuses update GitPulse's native notifications
    /// and Agents attention store without widening the wire event table.
    pub fn bridge_event(self) -> &'static str {
        match self {
            Self::Working | Self::Idle => "prompt_submitted",
            Self::Blocked => "agent_needs_input",
            Self::Done => "agent_completed",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HerdrStatus {
    pub state: HerdrState,
    pub detail: Option<String>,
}

/// Structured terminal telemetry observed alongside attention signals on the
/// same single-pass resumable byte scanner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TelemetryEvent {
    OscTitle(String),
    Osc7Cwd(String),
    Osc133(ShellMark),
    Osc7501(HerdrStatus),
    Osc7501Clear,
    Osc7501Probe,
    LoopbackUrl(String),
    /// Sticky DECSET/DECRST `?2004h` / `?2004l` bracketed paste mode state.
    BracketedPasteMode(bool),
    /// An interactive agent dialog is waiting on the user (see
    /// [`Scanner::observe_prompt_line`]); `detail` is the command it names.
    AgentPrompt {
        detail: String,
    },
    /// A Claude Code or Codex usage-limit / rate-limit banner detected in PTY output.
    UsageLimit {
        provider: Option<String>,
        resets_at_ms: Option<u64>,
        retry_after_secs: Option<u64>,
        message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Ground,
    /// Saw `ESC` in the ground state.
    Escape,
    /// Inside `CSI …`, consuming until a final byte.
    Csi,
    /// Inside an OSC identifier, before the first `;`.
    OscIdent,
    /// Inside an OSC payload, after the first `;`.
    OscBody,
    /// Inside a DCS/SOS/PM/APC string, which is consumed and discarded.
    Ignored,
    /// Saw `ESC` inside a string. `\` terminates it; anything else was a
    /// literal ESC and the string named by `resume` continues.
    StringEscape,
}

#[derive(Debug, Clone)]
struct Chunked {
    id: String,
    title: Vec<u8>,
    body: Vec<u8>,
    chunks: usize,
    /// True once any part overflowed. A chunked notification that lost a
    /// middle chunk is discarded whole rather than delivered with a hole.
    spoiled: bool,
}

/// One session's resumable view of its own output stream.
#[derive(Debug)]
pub struct Scanner {
    state: State,
    /// The string state a `StringEscape` returns to. Kept explicitly because
    /// "which string am I in" is not recoverable from the accumulators, and
    /// guessing it is how an ignored DCS payload becomes a notification.
    resume: State,
    ident: Vec<u8>,
    payload: Vec<u8>,
    overflowed: bool,
    pending: Vec<Chunked>,
    /// Signals this scanner produced but did not return, for the caller to
    /// report rather than discover from a count that does not add up.
    dropped: u64,
    /// Structured OSC 7 / 133 / 7501 and loopback server URLs observed since
    /// the last [`Self::drain_telemetry`] call.
    telemetry: Vec<TelemetryEvent>,
    /// Ground-state printable bytes on the current line, stripped of ANSI
    /// control sequences, used to detect loopback dev-server readiness URLs.
    line_buf: Vec<u8>,
    line_overflowed: bool,
    last_loopback_url: Option<String>,
    last_osc_title: Option<String>,
    last_usage_limit_line: Option<String>,
    /// Whether to watch for an agent's interactive permission dialog.
    agent_prompts: bool,
    /// A "Requesting permission for:" line was seen and its question has not
    /// been: the command lines collected so far, and how many lines passed.
    prompt_arm: Option<PromptArm>,
    /// Bounded CSI parameter/intermediate accumulator (only used to detect
    /// DECSET/DECRST `?2004h`/`?2004l` bracketed paste mode).
    csi_buf: [u8; 16],
    csi_len: u8,
}

/// Marker lines of agy's command permission / confirmation dialogs, as the CLI
/// renders them (ANSI stripped): a request line, the command/action, the
/// question, numbered options.
const PROMPT_REQUEST: &str = "Requesting permission for:";
const PROMPT_REQUEST_PREFIXES: [&str; 5] = [
    PROMPT_REQUEST,
    "Do you trust the files in this folder?",
    "Trust this workspace",
    "Allow tool call:",
    "Confirm overwrite:",
];
const PROMPT_QUESTION: &str = "Run this command?";
const PROMPT_OPTION: &str = "1. Yes, run command";
const PROMPT_CONFIRM_PREFIXES: [&str; 6] = [
    PROMPT_QUESTION,
    PROMPT_OPTION,
    "1. Yes,",
    "1. Allow",
    "Allow once",
    "Yes, I trust this folder",
];
/// Lines between the request and its question before the request is dropped.
const MAX_PROMPT_LINES: u8 = 16;
/// Bytes of command text kept for a prompt's detail.
const MAX_PROMPT_DETAIL_BYTES: usize = 480;

#[derive(Debug, Default)]
struct PromptArm {
    detail: String,
    lines: u8,
}

impl Default for Scanner {
    fn default() -> Self {
        Self::new()
    }
}

impl Scanner {
    pub fn new() -> Self {
        Self {
            state: State::Ground,
            resume: State::Ground,
            ident: Vec::new(),
            payload: Vec::new(),
            overflowed: false,
            pending: Vec::new(),
            dropped: 0,
            telemetry: Vec::new(),
            line_buf: Vec::new(),
            line_overflowed: false,
            last_loopback_url: None,
            last_osc_title: None,
            last_usage_limit_line: None,
            agent_prompts: true,
            prompt_arm: None,
            csi_buf: [0; 16],
            csi_len: 0,
        }
    }

    /// Turns the agent-dialog detector on or off. On by default; a session
    /// whose agent already reports its prompts through hooks turns it off.
    pub fn set_agent_prompts(&mut self, enabled: bool) {
        self.agent_prompts = enabled;
        if !enabled {
            self.prompt_arm = None;
        }
    }

    /// Reads one finished screen line (ANSI already stripped into `line_buf`).
    /// The dialog spans lines, so an armed state carries between them; it is
    /// bounded by [`MAX_PROMPT_LINES`] and [`MAX_PROMPT_DETAIL_BYTES`], and
    /// lives in the scanner so a split between two reads cannot lose it.
    fn observe_prompt_line(&mut self) {
        if !self.agent_prompts {
            return;
        }
        let line = String::from_utf8_lossy(&self.line_buf);
        let line = line.trim();
        if let Some(rest) = PROMPT_REQUEST_PREFIXES
            .iter()
            .find_map(|prefix| line.strip_prefix(prefix))
        {
            let mut arm = PromptArm::default();
            let detail = if line.starts_with(PROMPT_REQUEST) {
                rest.trim()
            } else {
                line
            };
            push_prompt_detail(&mut arm.detail, detail);
            self.prompt_arm = Some(arm);
            return;
        }
        let Some(arm) = self.prompt_arm.as_mut() else {
            return;
        };
        let option = line.trim_start_matches('>').trim_start();
        if PROMPT_CONFIRM_PREFIXES
            .iter()
            .any(|p| line == *p || option.starts_with(p))
        {
            let detail = std::mem::take(&mut arm.detail);
            self.prompt_arm = None;
            self.record_telemetry(TelemetryEvent::AgentPrompt { detail });
            return;
        }
        if line.is_empty() {
            return;
        }
        arm.lines += 1;
        if arm.lines > MAX_PROMPT_LINES {
            self.prompt_arm = None;
            return;
        }
        push_prompt_detail(&mut arm.detail, line);
    }

    /// Inspects one finished ANSI-stripped screen line for Claude Code or Codex
    /// usage-limit / rate-limit banners and emits [`TelemetryEvent::UsageLimit`].
    fn observe_usage_limit_line(&mut self) {
        if self.line_buf.is_empty() {
            return;
        }
        let line = String::from_utf8_lossy(&self.line_buf);
        let trimmed = line.trim();
        if trimmed.len() < 10 {
            return;
        }
        let Some((provider, resets_at_ms, retry_after_secs)) = detect_usage_limit_banner(trimmed)
        else {
            return;
        };
        if self.last_usage_limit_line.as_deref() == Some(trimmed) {
            return;
        }
        self.last_usage_limit_line = Some(trimmed.to_owned());
        self.record_telemetry(TelemetryEvent::UsageLimit {
            provider,
            resets_at_ms,
            retry_after_secs,
            message: trimmed.chars().take(MAX_PROMPT_DETAIL_BYTES).collect(),
        });
    }

    /// Signals this scanner produced but could not return within a feed's cap.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Drains structured telemetry events (`OSC 7`, `OSC 133`, `OSC 7501`, and
    /// loopback server URLs) accumulated by [`Self::feed`].
    pub fn drain_telemetry(&mut self) -> Vec<TelemetryEvent> {
        std::mem::take(&mut self.telemetry)
    }

    fn record_telemetry(&mut self, event: TelemetryEvent) {
        if self.telemetry.len() < MAX_TELEMETRY_BUFFER {
            self.telemetry.push(event);
        }
    }

    fn record_osc_title(&mut self, title: String) {
        if self.last_osc_title.is_none() && title.is_empty() {
            return;
        }
        if self.last_osc_title.as_deref() == Some(title.as_str()) {
            return;
        }
        self.last_osc_title = Some(title.clone());
        if let Some(existing) = self.telemetry.iter_mut().find_map(|ev| match ev {
            TelemetryEvent::OscTitle(slot) => Some(slot),
            _ => None,
        }) {
            *existing = title;
            return;
        }
        self.record_telemetry(TelemetryEvent::OscTitle(title));
    }

    fn flush_line_token(&mut self, clear_line: bool) {
        if !self.line_overflowed && !self.line_buf.is_empty() {
            if let Some(url) = extract_loopback_url(&self.line_buf) {
                if self.last_loopback_url.as_deref() != Some(url.as_str()) {
                    self.last_loopback_url = Some(url.clone());
                    self.record_telemetry(TelemetryEvent::LoopbackUrl(url));
                }
            }
        }
        if clear_line {
            self.line_buf.clear();
            self.line_overflowed = false;
        }
    }

    /// Consumes one PTY read and returns whatever completed inside it.
    ///
    /// Bytes that complete nothing leave state behind for the next call; that
    /// is the whole point of the type.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Signal> {
        let mut out = Vec::new();
        for &byte in bytes {
            if let Some(signal) = self.step(byte) {
                if out.len() < MAX_SIGNALS_PER_FEED {
                    out.push(signal);
                } else {
                    self.dropped += 1;
                }
            }
        }
        out
    }

    fn step(&mut self, byte: u8) -> Option<Signal> {
        match self.state {
            State::Ground => match byte {
                0x07 => {
                    return Some(Signal {
                        channel: Channel::Bell,
                        title: None,
                        body: None,
                    })
                }
                0x1b => self.state = State::Escape,
                b'\r' | b'\n' => {
                    self.observe_prompt_line();
                    self.observe_usage_limit_line();
                    self.flush_line_token(true);
                }
                b' ' | b'\t' | b')' | b']' | b'>' | b'"' | b'\'' => {
                    self.flush_line_token(false);
                    if !self.line_overflowed && self.line_buf.len() < MAX_LINE_SCAN_BYTES {
                        self.line_buf.push(byte);
                    } else {
                        self.line_overflowed = true;
                    }
                }
                0x21..=0x7e => {
                    if !self.line_overflowed && self.line_buf.len() < MAX_LINE_SCAN_BYTES {
                        self.line_buf.push(byte);
                    } else {
                        self.line_overflowed = true;
                    }
                }
                _ => {}
            },
            State::Escape => match byte {
                b']' => {
                    self.state = State::OscIdent;
                    self.ident.clear();
                    self.payload.clear();
                    self.overflowed = false;
                }
                b'[' => {
                    self.state = State::Csi;
                    self.csi_len = 0;
                }
                // DCS, SOS, PM, APC: string sequences whose payload may contain
                // anything, including bytes that would otherwise read as a bell.
                b'P' | b'X' | b'^' | b'_' => self.state = State::Ignored,
                // A second ESC restarts the introducer rather than dropping it.
                0x1b => {}
                _ => self.state = State::Ground,
            },
            State::Csi => {
                // Parameter and intermediate bytes are 0x20-0x3F; a final byte
                // in 0x40-0x7E ends the sequence.
                if (0x40..=0x7e).contains(&byte) {
                    let len = usize::from(self.csi_len);
                    if len <= self.csi_buf.len() && &self.csi_buf[..len] == b"?2004" {
                        if byte == b'h' {
                            self.record_telemetry(TelemetryEvent::BracketedPasteMode(true));
                        } else if byte == b'l' {
                            self.record_telemetry(TelemetryEvent::BracketedPasteMode(false));
                        }
                    }
                    self.csi_len = 0;
                    self.state = State::Ground;
                } else {
                    let idx = usize::from(self.csi_len);
                    if idx < self.csi_buf.len() {
                        self.csi_buf[idx] = byte;
                        self.csi_len += 1;
                    } else {
                        self.csi_len = u8::MAX;
                    }
                }
            }
            State::OscIdent => match byte {
                b';' => self.state = State::OscBody,
                0x07 => {
                    self.state = State::Ground;
                    return self.complete();
                }
                0x1b => {
                    self.resume = State::OscIdent;
                    self.state = State::StringEscape;
                }
                _ => {
                    if self.ident.len() < MAX_IDENT_BYTES {
                        self.ident.push(byte);
                    } else {
                        self.overflowed = true;
                    }
                }
            },
            State::OscBody => match byte {
                0x07 => {
                    self.state = State::Ground;
                    return self.complete();
                }
                0x1b => {
                    self.resume = State::OscBody;
                    self.state = State::StringEscape;
                }
                _ => {
                    if self.payload.len() < MAX_OSC_BYTES {
                        self.payload.push(byte);
                    } else {
                        self.overflowed = true;
                    }
                }
            },
            State::Ignored => match byte {
                0x07 => self.state = State::Ground,
                0x1b => {
                    self.resume = State::Ignored;
                    self.state = State::StringEscape;
                }
                _ => {}
            },
            State::StringEscape => {
                if byte == b'\\' {
                    // ST. Whether it completes anything depends on which
                    // string it closed, which `resume` is the only record of.
                    let osc = matches!(self.resume, State::OscIdent | State::OscBody);
                    self.state = State::Ground;
                    self.resume = State::Ground;
                    if osc {
                        return self.complete();
                    }
                    return None;
                }
                // A literal ESC inside the string. Put it back where it came
                // from; the string has not ended.
                match self.resume {
                    State::OscBody => {
                        self.state = State::OscBody;
                        if self.payload.len() + 2 <= MAX_OSC_BYTES {
                            self.payload.push(0x1b);
                            self.payload.push(byte);
                        } else {
                            self.overflowed = true;
                        }
                    }
                    State::OscIdent => {
                        // An identifier is digits. An ESC in the middle of one
                        // means we no longer know what this sequence is, so it
                        // is marked unreadable rather than parsed as if the
                        // ESC had been a separator.
                        self.state = State::OscBody;
                        self.overflowed = true;
                    }
                    _ => self.state = State::Ignored,
                }
                self.resume = State::Ground;
            }
        }
        None
    }

    fn complete(&mut self) -> Option<Signal> {
        let ident = std::mem::take(&mut self.ident);
        let payload = std::mem::take(&mut self.payload);
        let overflowed = std::mem::replace(&mut self.overflowed, false);
        if overflowed {
            // The sequence was longer, or less well-formed, than we are willing
            // to hold. We tracked its terminator so the stream stays in sync,
            // but we do not know what it said and will not guess.
            return None;
        }
        match ident.as_slice() {
            b"0" | b"2" => {
                if let Ok(raw) = std::str::from_utf8(&payload) {
                    let clean = sanitize_osc_title(raw);
                    self.record_osc_title(clean);
                }
                None
            }
            b"7" => {
                if let Some(cwd) = osc7(&payload) {
                    self.record_telemetry(TelemetryEvent::Osc7Cwd(cwd));
                }
                None
            }
            b"9" => osc9(&payload),
            b"99" => self.osc99(&payload),
            b"133" => {
                if let Some(mark) = osc133(&payload) {
                    self.record_telemetry(TelemetryEvent::Osc133(mark));
                }
                None
            }
            b"777" => osc777(&payload),
            b"7501" => {
                if let Some(ev) = osc7501(&payload) {
                    self.record_telemetry(ev);
                }
                None
            }
            _ => None,
        }
    }

    /// kitty's protocol, reduced to the part that carries a notification.
    ///
    /// `ESC ] 99 ; <metadata> ; <payload> ST`, where metadata is a
    /// colon-separated `key=value` list. The keys that change what the payload
    /// means are `p` (`title` or `body`), `e` (`1` for base64), `d` (`0` when
    /// more chunks follow) and `i` (the identity chunks are joined by).
    fn osc99(&mut self, payload: &[u8]) -> Option<Signal> {
        let (meta, data) = match payload.iter().position(|&b| b == b';') {
            Some(index) => (&payload[..index], &payload[index + 1..]),
            None => (payload, &[][..]),
        };
        let meta = std::str::from_utf8(meta).ok()?;
        let mut id = String::new();
        let mut part = "title";
        let mut base64 = false;
        let mut done = true;
        for field in meta.split(':') {
            let Some((key, value)) = field.split_once('=') else {
                continue;
            };
            match key {
                "i" if value.len() <= 64 => id = value.to_owned(),
                "p" => part = value,
                "e" => base64 = value == "1",
                "d" => done = value != "0",
                _ => {}
            }
        }
        if !matches!(part, "title" | "body") {
            // `p=alive`, `p=close` and the query forms are protocol traffic,
            // not text. Ignoring them is not the same as failing to parse.
            return None;
        }
        let decoded = if base64 {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD
                .decode(data)
                .ok()?
        } else {
            data.to_vec()
        };

        let slot = match self.pending.iter().position(|c| c.id == id) {
            Some(index) => index,
            None => {
                if done {
                    // The common case: one self-contained chunk. It never
                    // touches the pending table at all.
                    let text = text_of(&decoded)?;
                    return Some(if part == "body" {
                        Signal {
                            channel: Channel::Osc99,
                            title: None,
                            body: Some(text),
                        }
                    } else {
                        Signal {
                            channel: Channel::Osc99,
                            title: Some(text),
                            body: None,
                        }
                    });
                }
                if self.pending.len() >= MAX_PENDING_CHUNKED {
                    // Refuse the new identity rather than evicting an old one:
                    // evicting would deliver a notification missing a chunk.
                    return None;
                }
                self.pending.push(Chunked {
                    id: id.clone(),
                    title: Vec::new(),
                    body: Vec::new(),
                    chunks: 0,
                    spoiled: false,
                });
                self.pending.len() - 1
            }
        };

        {
            let entry = &mut self.pending[slot];
            entry.chunks += 1;
            if entry.chunks > MAX_CHUNKS {
                entry.spoiled = true;
            }
            let target = if part == "body" {
                &mut entry.body
            } else {
                &mut entry.title
            };
            if target.len() + decoded.len() > MAX_CHUNKED_BYTES {
                entry.spoiled = true;
            } else {
                target.extend_from_slice(&decoded);
            }
        }
        if !done {
            return None;
        }
        let entry = self.pending.remove(slot);
        if entry.spoiled {
            return None;
        }
        let title = text_of(&entry.title);
        let body = text_of(&entry.body);
        if title.is_none() && body.is_none() {
            return None;
        }
        Some(Signal {
            channel: Channel::Osc99,
            title,
            body,
        })
    }
}

/// iTerm2's `OSC 9`, minus the identifier it shares with ConEmu's control set.
///
/// `9;4;…` is a progress report, emitted continuously by Windows Terminal and
/// by Claude Code's own progress bar; `9;9;…` reports the working directory.
/// Both would otherwise read as notification text. Every other payload is the
/// message form, including one that merely starts with a digit.
fn osc9(payload: &[u8]) -> Option<Signal> {
    let text = text_of(payload)?;
    let control = text
        .split_once(';')
        .map(|(head, _)| head)
        .unwrap_or(text.as_str());
    if matches!(control, "4" | "9") {
        return None;
    }
    Some(Signal {
        channel: Channel::Osc9,
        title: None,
        body: Some(text),
    })
}

/// `OSC 777 ; notify ; <title> ; <body>`.
///
/// `777` also carries other verbs in rxvt's scheme, so the `notify` keyword is
/// required rather than assumed.
fn osc777(payload: &[u8]) -> Option<Signal> {
    let text = std::str::from_utf8(payload).ok()?;
    let rest = text.strip_prefix("notify;")?;
    let (title, body) = match rest.split_once(';') {
        Some((title, body)) => (title, Some(body)),
        None => (rest, None),
    };
    let title = sanitize(title);
    let body = body.map(sanitize).filter(|b| !b.is_empty());
    if title.is_empty() && body.is_none() {
        return None;
    }
    Some(Signal {
        channel: Channel::Osc777,
        title: (!title.is_empty()).then_some(title),
        body,
    })
}

fn text_of(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    let text = sanitize(std::str::from_utf8(bytes).ok()?);
    (!text.is_empty()).then_some(text)
}

const MAX_OSC_TITLE_CHARS: usize = 120;

fn is_transient_spinner_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{2800}'
            ..='\u{28ff}'
                | '◐'
                | '◓'
                | '◑'
                | '◒'
                | '◴'
                | '◷'
                | '◶'
                | '◵'
                | '✢'
                | '✶'
                | '✻'
                | '✽'
                | '·'
    )
}

/// Sanitizes an `OSC 0` / `OSC 2` terminal title and strips transient 8–12 Hz
/// CLI spinner frames (Braille dots, quarter-circle/clock spinners, and starburst/dot
/// glyphs) while keeping static status symbols such as `✳` and mid-title `·` intact.
pub fn sanitize_osc_title(raw: &str) -> String {
    let sanitized = sanitize(raw);
    if sanitized.is_empty() {
        return String::new();
    }
    let mut slice = sanitized.as_str();
    loop {
        let mut chars = slice.chars();
        let Some(first) = chars.next() else {
            return String::new();
        };
        if is_transient_spinner_char(first) {
            let rest = chars.as_str();
            if rest.is_empty() {
                return String::new();
            }
            if rest.starts_with(char::is_whitespace) {
                slice = rest.trim_start();
                continue;
            }
        }
        break;
    }
    loop {
        let mut chars = slice.chars();
        let Some(last) = chars.next_back() else {
            return String::new();
        };
        if is_transient_spinner_char(last) {
            let head = chars.as_str();
            if head.is_empty() {
                return String::new();
            }
            if head.ends_with(char::is_whitespace) {
                slice = head.trim_end();
                continue;
            }
        }
        break;
    }
    let trimmed = slice.trim();
    if trimmed.chars().count() <= MAX_OSC_TITLE_CHARS {
        trimmed.to_owned()
    } else {
        trimmed.chars().take(MAX_OSC_TITLE_CHARS).collect()
    }
}

/// Decodes `OSC 7 ; file://<host>/<percent-encoded-path>`.
fn osc7(payload: &[u8]) -> Option<String> {
    let raw = std::str::from_utf8(payload).ok()?.trim();
    let rest = raw.strip_prefix("file://")?;
    let slash = rest.find('/')?;
    if !osc7_host_is_local(&rest[..slash]) {
        return None;
    }
    let encoded = &rest[slash..];
    let decoded = percent_decode(encoded)?;
    if decoded.is_empty() || decoded.bytes().any(|b| b == 0 || b < 0x20 || b == 0x7f) {
        return None;
    }
    // `/C:/repo` on Windows URI syntax normalizes to `C:/repo`.
    let normalized = if decoded.len() >= 4
        && decoded.as_bytes()[0] == b'/'
        && decoded.as_bytes()[1].is_ascii_alphabetic()
        && decoded.as_bytes()[2] == b':'
        && decoded.as_bytes()[3] == b'/'
    {
        &decoded[1..]
    } else {
        decoded.as_str()
    };
    let trimmed = if normalized.len() > 1 {
        normalized.trim_end_matches('/')
    } else {
        normalized
    };
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Whether the authority of an `OSC 7` `file://` URI names this machine.
///
/// A shell on a remote host reports its own hostname, so its cwd is not a
/// local path and must not become one. Local means empty, `localhost`, or this
/// machine's own name (also its short form and `<short>.local`), compared
/// ASCII case-insensitively. Userinfo (`user@host`) and ports never match.
/// When the machine's name cannot be read only empty and `localhost` are
/// local: an unknown host is treated as foreign.
///
/// The names are cached, but a miss reads the hostname again before calling
/// the host foreign: macOS can rename the machine when the network changes,
/// and a shell started after that reports the new name. Every name this
/// machine has had while the app ran stays local: a shell started before the
/// rename keeps reporting the name it started under, and it is still a shell
/// on this machine.
fn osc7_host_is_local(host: &str) -> bool {
    let mut cached = SEEN_NAMES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    host_is_local_with(host, &mut cached, || host_names_from(local_hostname()))
}

/// Every name this machine has had since the app started, newest last.
static SEEN_NAMES: std::sync::Mutex<Option<Vec<String>>> = std::sync::Mutex::new(None);

/// How many names [`SEEN_NAMES`] keeps. Each rename adds up to three (the
/// name, its short form and `<short>.local`), so this covers several renames
/// in one run; past it the oldest names go first, never the current ones.
const MAX_SEEN_NAMES: usize = 24;

/// Adds `fresh`, the names read just now, to the remembered ones. They move to
/// the end, so trimming to [`MAX_SEEN_NAMES`] drops only names the machine no
/// longer has.
fn remember_names(cached: &mut Option<Vec<String>>, fresh: Vec<String>) {
    let names = cached.get_or_insert_with(Vec::new);
    names.retain(|name| !fresh.contains(name));
    names.extend(fresh);
    if names.len() > MAX_SEEN_NAMES {
        let excess = names.len() - MAX_SEEN_NAMES;
        names.drain(..excess);
    }
}

/// [`osc7_host_is_local`] with the cache and the hostname reader given, so a
/// rename can be driven in a test. `read` runs on first use and on each miss.
fn host_is_local_with(
    host: &str,
    cached: &mut Option<Vec<String>>,
    read: impl Fn() -> Vec<String>,
) -> bool {
    let host = host.to_ascii_lowercase();
    if host.is_empty() || host == "localhost" {
        return true;
    }
    if cached.is_none() {
        remember_names(cached, read());
    }
    if cached.as_ref().is_some_and(|names| names.contains(&host)) {
        return true;
    }
    remember_names(cached, read());
    cached.as_ref().is_some_and(|names| names.contains(&host))
}

/// This machine's own names as the OSC 7 check compares them (its hostname,
/// the short form and `<short>.local`, lowercased), read fresh on each call
/// and added to every name it has had since the app started ([`SEEN_NAMES`]).
/// Empty when the hostname has never been readable, which leaves only an empty
/// host and `localhost` local, as [`osc7_host_is_local`] does. The terminal
/// frontend asks for these (`cmd_terminal_local_hostnames`), so its OSC 7
/// parser and this scanner hold one definition of "this machine".
pub(crate) fn local_host_names() -> Vec<String> {
    let mut cached = SEEN_NAMES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    local_host_names_with(&mut cached, host_names_from(local_hostname()))
}

/// [`local_host_names`] with the cache and the fresh read given.
fn local_host_names_with(cached: &mut Option<Vec<String>>, fresh: Vec<String>) -> Vec<String> {
    remember_names(cached, fresh);
    let mut names = cached.clone().unwrap_or_default();
    names.sort();
    names
}

/// This machine's own name, its short form and `<short>.local`, lowercased.
fn host_names_from(own: Option<String>) -> Vec<String> {
    let Some(own) = own else {
        return Vec::new();
    };
    let own = own.trim().trim_end_matches('.').to_ascii_lowercase();
    if own.is_empty() {
        return Vec::new();
    }
    let short = own.split('.').next().unwrap_or(&own).to_owned();
    let mut names = vec![format!("{short}.local"), short, own];
    // Empty and `localhost` are local whatever the machine is called; a host
    // literally named so adds nothing.
    names.retain(|name| !name.is_empty() && name != "localhost");
    names.sort();
    names.dedup();
    names
}

#[cfg(unix)]
fn local_hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is a live, writable 256-byte buffer and the length passed
    // is its size; `gethostname` writes at most that many bytes.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return None;
    }
    // A truncated name is not NUL-terminated; take what was written.
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8(buf[..end].to_vec())
        .ok()
        .filter(|name| !name.is_empty())
}

#[cfg(not(unix))]
fn local_hostname() -> Option<String> {
    std::env::var("COMPUTERNAME")
        .ok()
        .filter(|name| !name.is_empty())
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_nibble(bytes[i + 1])?;
            let lo = hex_nibble(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Parses FinalTerm / Kitty / VS Code `OSC 133` prompt & command markers.
fn osc133(payload: &[u8]) -> Option<ShellMark> {
    let raw = std::str::from_utf8(payload).ok()?.trim();
    let mut parts = raw.split(';');
    match parts.next()? {
        "A" => Some(ShellMark::PromptStart),
        "B" => Some(ShellMark::CommandStart),
        "C" => Some(ShellMark::CommandExecuted),
        "D" => {
            let exit_code = parts
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|s| s.parse::<i32>().ok());
            Some(ShellMark::CommandFinished { exit_code })
        }
        _ => None,
    }
}

/// Parses Herdr terminal agent coordination sequences (`OSC 7501`).
///
/// Accepts positional (`7501;[status;]<state>[;<detail>]`), colon-positional
/// (`7501;[status:]<state>[:<detail>]`), key-value (`state=...;msg=...` or
/// `state=...:title_b64=...`), `7501;clear` / `state=clear`, and `7501;?` probe.
fn osc7501(payload: &[u8]) -> Option<TelemetryEvent> {
    let raw = std::str::from_utf8(payload).ok()?.trim();
    if raw.is_empty() {
        return None;
    }
    if raw == "?" || raw.eq_ignore_ascii_case("probe") || raw.eq_ignore_ascii_case("status;?") {
        return Some(TelemetryEvent::Osc7501Probe);
    }
    if raw.eq_ignore_ascii_case("clear")
        || raw.eq_ignore_ascii_case("reset")
        || raw.eq_ignore_ascii_case("status;clear")
        || raw.eq_ignore_ascii_case("status:clear")
    {
        return Some(TelemetryEvent::Osc7501Clear);
    }

    let rest = if raw.len() >= 7
        && raw[..6].eq_ignore_ascii_case("status")
        && matches!(raw.as_bytes()[6], b';' | b':')
    {
        raw[7..].trim()
    } else {
        raw
    };

    let sep = if rest.contains(';') { ';' } else { ':' };
    let first_seg = rest.split(sep).next().unwrap_or(rest).trim();
    if first_seg.contains('=') {
        let mut state_token: Option<&str> = None;
        let mut detail_plain: Option<&str> = None;
        let mut detail_b64: Option<&str> = None;
        for part in rest.split(sep) {
            let Some((k, v)) = part.split_once('=') else {
                continue;
            };
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "state" | "status" => state_token = Some(val),
                "msg" | "message" | "detail" | "title" | "text" => detail_plain = Some(val),
                "msg_b64" | "message_b64" | "detail_b64" | "title_b64" | "text_b64" => {
                    detail_b64 = Some(val)
                }
                _ => {}
            }
        }
        let token = state_token?;
        if token.eq_ignore_ascii_case("clear") || token.eq_ignore_ascii_case("reset") {
            return Some(TelemetryEvent::Osc7501Clear);
        }
        let state = HerdrState::parse(token)?;
        let decoded_detail = if let Some(b64) = detail_b64 {
            decode_osc7501_b64(b64)
        } else {
            detail_plain.map(sanitize)
        }
        .filter(|text| !text.is_empty());
        return Some(TelemetryEvent::Osc7501(HerdrStatus {
            state,
            detail: decoded_detail,
        }));
    }

    let (state_raw, detail_raw) = match rest.split_once(sep) {
        Some((head, tail)) => (head, Some(tail)),
        None => (rest, None),
    };
    if state_raw.trim().eq_ignore_ascii_case("clear")
        || state_raw.trim().eq_ignore_ascii_case("reset")
    {
        return Some(TelemetryEvent::Osc7501Clear);
    }
    let state = HerdrState::parse(state_raw)?;
    let detail = detail_raw.map(sanitize).filter(|text| !text.is_empty());
    Some(TelemetryEvent::Osc7501(HerdrStatus { state, detail }))
}

fn decode_osc7501_b64(encoded: &str) -> Option<String> {
    use base64::Engine as _;
    let trimmed = encoded.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_OSC_BYTES {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(trimmed))
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(trimmed))
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(trimmed))
        .ok()?;
    let utf8 = std::str::from_utf8(&bytes).ok()?;
    let clean = sanitize(utf8);
    (!clean.is_empty()).then_some(clean)
}

/// Appends `line` to a prompt's command text, space separated, within
/// [`MAX_PROMPT_DETAIL_BYTES`] and on a character boundary.
fn push_prompt_detail(detail: &mut String, line: &str) {
    if line.is_empty() || detail.len() >= MAX_PROMPT_DETAIL_BYTES {
        return;
    }
    if !detail.is_empty() {
        detail.push(' ');
    }
    for ch in line.chars() {
        if detail.len() + ch.len_utf8() > MAX_PROMPT_DETAIL_BYTES {
            break;
        }
        detail.push(ch);
    }
}

/// Extracts a valid `http(s)://localhost:<port>` / `127.0.0.1:<port>` /
/// `[::1]:<port>` URL from ANSI-stripped ground bytes.
fn extract_loopback_url(bytes: &[u8]) -> Option<String> {
    let line = std::str::from_utf8(bytes).ok()?;
    for prefix in ["http://", "https://"] {
        let mut offset = 0;
        while let Some(pos) = line[offset..].find(prefix) {
            let start = offset + pos;
            let rest = &line[start..];
            let end = rest
                .find(|c: char| {
                    c.is_whitespace()
                        || matches!(
                            c,
                            ')' | ']'
                                | '>'
                                | '<'
                                | '"'
                                | '\''
                                | '`'
                                | ','
                                | '\\'
                                | '{'
                                | '}'
                                | '|'
                                | '^'
                        )
                })
                .unwrap_or(rest.len());
            let candidate = rest[..end].trim_end_matches(['.', ';', '!']);
            if is_loopback_url_with_port(candidate) {
                return Some(candidate.to_owned());
            }
            offset = start + prefix.len();
        }
    }
    None
}

fn is_loopback_url_with_port(candidate: &str) -> bool {
    let after_scheme = candidate
        .strip_prefix("http://")
        .or_else(|| candidate.strip_prefix("https://"));
    let Some(after_scheme) = after_scheme else {
        return false;
    };
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(after_scheme);
    let port_str = if let Some(rest) = authority.strip_prefix("[::1]:") {
        rest
    } else if let Some(rest) = authority.strip_prefix("localhost:") {
        rest
    } else if let Some(rest) = authority.strip_prefix("127.0.0.1:") {
        rest
    } else {
        return false;
    };
    if port_str.is_empty() || port_str.len() > 5 || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    matches!(port_str.parse::<u32>(), Ok(1..=65535))
}

/// Detects Claude Code or Codex usage-limit / rate-limit banners in an ANSI-stripped
/// terminal line and extracts an optional provider hint and reset timestamp / duration.
pub(crate) fn detect_usage_limit_banner(
    line: &str,
) -> Option<(Option<String>, Option<u64>, Option<u64>)> {
    let lower = line.to_ascii_lowercase();
    let is_limit = lower.contains("usage limit reached")
        || lower.contains("hit your limit")
        || lower.contains("hit your usage limit")
        || lower.contains("claude usage limit")
        || lower.contains("codex usage limit")
        || lower.contains("rate limit exceeded")
        || lower.contains("rate_limit_error")
        || lower.contains("429 too many requests")
        || (lower.contains("too many requests")
            && (lower.contains("429") || lower.contains("limit") || lower.contains("retry")))
        || (lower.contains("quota exceeded")
            && (lower.contains("codex") || lower.contains("claude") || lower.contains("api")));
    if !is_limit {
        return None;
    }
    let provider = if lower.contains("codex") {
        Some("codex".to_owned())
    } else if lower.contains("claude") {
        Some("claude".to_owned())
    } else {
        None
    };
    let (resets_at_ms, retry_after_secs) =
        crate::workbench::cooldown_scheduler::parse_reset_from_text(line);
    Some((provider, resets_at_ms, retry_after_secs))
}

#[cfg(test)]
mod tests {
    use super::super::text::MAX_TEXT_CHARS;
    use super::*;

    fn scan(input: &[u8]) -> Vec<Signal> {
        Scanner::new().feed(input)
    }

    fn bodies(signals: &[Signal]) -> Vec<Option<&str>> {
        signals.iter().map(|s| s.body.as_deref()).collect()
    }

    fn bell() -> Signal {
        Signal {
            channel: Channel::Bell,
            title: None,
            body: None,
        }
    }

    #[test]
    fn a_bare_bell_is_the_signal_every_cli_can_send() {
        assert_eq!(scan(b"working\x07done"), vec![bell()]);
    }

    #[test]
    fn a_bell_that_terminates_an_osc_title_is_not_a_bell() {
        // This is the whole reason the parser has states. `ESC ] 0 ; … BEL` is
        // how a shell sets the window title, several times per prompt.
        assert_eq!(scan(b"\x1b]0;~/code\x07$ "), vec![]);
        assert_eq!(scan(b"\x1b]2;claude\x07"), vec![]);
    }

    #[test]
    fn a_bell_inside_a_device_control_string_is_not_a_bell() {
        assert_eq!(scan(b"\x1bP1$r0m\x1b\\after"), vec![]);
        assert_eq!(scan(b"\x1b_Ga=T\x07tail"), vec![]);
        // An APC payload containing a literal ESC that is not ST stays inside
        // the string, so its later BEL still terminates rather than rings.
        assert_eq!(scan(b"\x1b_G\x1bXpayload\x07"), vec![]);
    }

    #[test]
    fn osc9_carries_the_message_an_iterm2_style_cli_sends() {
        assert_eq!(
            bodies(&scan(b"\x1b]9;Claude needs your permission\x07")),
            vec![Some("Claude needs your permission")]
        );
        // ST rather than BEL terminates it just as legally.
        assert_eq!(
            bodies(&scan(b"\x1b]9;Turn complete\x1b\\")),
            vec![Some("Turn complete")]
        );
    }

    #[test]
    fn osc9_progress_reports_are_never_notifications() {
        // Claude Code's progress bar and Windows Terminal both emit 9;4 many
        // times a second. One notification per update would be unusable.
        assert_eq!(scan(b"\x1b]9;4;1;40\x07"), vec![]);
        assert_eq!(scan(b"\x1b]9;4;0;0\x07"), vec![]);
        assert_eq!(scan(b"\x1b]9;9;/Users/me/code\x07"), vec![]);
        // A message that merely begins with a digit is still a message.
        assert_eq!(
            bodies(&scan(b"\x1b]9;3 files need review\x07")),
            vec![Some("3 files need review")]
        );
        assert_eq!(
            bodies(&scan(b"\x1b]9;42\x07")),
            vec![Some("42")],
            "a bare number is a message, not a control word"
        );
    }

    #[test]
    fn osc777_needs_its_verb_and_splits_title_from_body() {
        let signals = scan(b"\x1b]777;notify;Codex;Turn complete\x1b\\");
        assert_eq!(signals.len(), 1);
        assert_eq!(signals[0].title.as_deref(), Some("Codex"));
        assert_eq!(signals[0].body.as_deref(), Some("Turn complete"));
        // A different 777 verb is not a notification.
        assert_eq!(scan(b"\x1b]777;precmd\x07"), vec![]);
    }

    #[test]
    fn osc99_accepts_one_shot_base64_and_plain_chunks() {
        use base64::Engine as _;
        let encoded = base64::engine::general_purpose::STANDARD.encode("Needs input");
        let sequence = format!("\x1b]99;i=1:p=title:e=1;{encoded}\x1b\\");
        let signals = scan(sequence.as_bytes());
        assert_eq!(signals.len(), 1);
        assert_eq!(signals[0].title.as_deref(), Some("Needs input"));
        assert_eq!(signals[0].channel, Channel::Osc99);

        let mut scanner = Scanner::new();
        assert_eq!(
            scanner.feed(b"\x1b]99;i=a:d=0:p=title;Claude\x1b\\"),
            vec![]
        );
        let done = scanner.feed(b"\x1b]99;i=a:d=1:p=body; is waiting\x1b\\");
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].title.as_deref(), Some("Claude"));
        assert_eq!(done[0].body.as_deref(), Some("is waiting"));
    }

    #[test]
    fn osc99_protocol_traffic_is_not_text() {
        assert_eq!(scan(b"\x1b]99;i=1:p=alive;1\x1b\\"), vec![]);
        assert_eq!(scan(b"\x1b]99;i=1:p=close;\x1b\\"), vec![]);
        // Undecodable base64 is dropped rather than shown as raw base64.
        assert_eq!(
            scan(b"\x1b]99;i=1:e=1:p=title;!!!!not base64\x1b\\"),
            vec![]
        );
    }

    #[test]
    fn a_sequence_split_across_reads_is_still_one_sequence() {
        let whole = b"\x1b]9;Permission needed for Bash\x07";
        for cut in 1..whole.len() {
            let mut scanner = Scanner::new();
            let mut signals = scanner.feed(&whole[..cut]);
            signals.extend(scanner.feed(&whole[cut..]));
            assert_eq!(
                bodies(&signals),
                vec![Some("Permission needed for Bash")],
                "split at {cut} lost the sequence"
            );
        }
    }

    #[test]
    fn every_channel_survives_being_split_one_byte_at_a_time() {
        for whole in [
            &b"\x1b]777;notify;Codex;Done\x1b\\"[..],
            &b"\x1b]99;i=7:p=title;Claude\x1b\\"[..],
            &b"\x1b]0;title\x07\x07"[..],
        ] {
            let mut every = Scanner::new();
            let mut byte_at_a_time = Vec::new();
            for &byte in whole {
                byte_at_a_time.extend(every.feed(&[byte]));
            }
            assert_eq!(
                byte_at_a_time,
                scan(whole),
                "byte-at-a-time disagreed with one read"
            );
        }
    }

    #[test]
    fn an_oversized_payload_is_discarded_not_truncated() {
        let mut sequence = b"\x1b]9;".to_vec();
        sequence.extend_from_slice(&vec![b'x'; MAX_OSC_BYTES * 2]);
        sequence.push(0x07);
        sequence.push(0x07);
        // The giant OSC produced nothing, and the bell *after* it still
        // registered: the parser stayed in sync through the overflow.
        assert_eq!(scan(&sequence), vec![bell()]);
    }

    #[test]
    fn an_unterminated_sequence_cannot_grow_without_bound() {
        let mut scanner = Scanner::new();
        for _ in 0..512 {
            scanner.feed(&[b'x'; 1024]);
        }
        scanner.feed(b"\x1b]9;");
        for _ in 0..512 {
            scanner.feed(&[b'y'; 1024]);
        }
        assert!(scanner.payload.len() <= MAX_OSC_BYTES);
        assert!(scanner.overflowed);
    }

    #[test]
    fn unfinished_chunked_notifications_cannot_accumulate() {
        let mut scanner = Scanner::new();
        for id in 0..64 {
            scanner.feed(format!("\x1b]99;i={id}:d=0:p=title;x\x1b\\").as_bytes());
        }
        assert!(scanner.pending.len() <= MAX_PENDING_CHUNKED);
        let held: usize = scanner
            .pending
            .iter()
            .map(|c| c.title.len() + c.body.len())
            .sum();
        assert!(held <= MAX_PENDING_CHUNKED * MAX_CHUNKED_BYTES);
    }

    #[test]
    fn a_chunked_notification_that_overflowed_is_dropped_whole() {
        let mut scanner = Scanner::new();
        let filler = "y".repeat(2048);
        for _ in 0..4 {
            scanner.feed(format!("\x1b]99;i=z:d=0:p=body;{filler}\x1b\\").as_bytes());
        }
        assert_eq!(scanner.feed(b"\x1b]99;i=z:d=1:p=body;tail\x1b\\"), vec![]);
        assert!(scanner.pending.is_empty(), "spoiled entry was not released");
    }

    #[test]
    fn a_body_cannot_smuggle_control_bytes_into_the_os_banner() {
        let signals = scan(b"\x1b]777;notify;A\tB;line\x1b[31mone\x0c\x1b\\");
        assert_eq!(signals.len(), 1);
        assert_eq!(signals[0].title.as_deref(), Some("A B"));
        let body = signals[0].body.as_deref().unwrap();
        assert!(!body.contains('\x1b') && !body.contains('\x0c'), "{body}");
    }

    #[test]
    fn sanitize_bounds_the_length_it_returns() {
        let long = "a".repeat(10_000);
        assert!(sanitize(&long).chars().count() <= MAX_TEXT_CHARS + 1);
        let spaced = "a b ".repeat(10_000);
        assert!(sanitize(&spaced).chars().count() <= MAX_TEXT_CHARS + 1);
    }

    #[test]
    fn csi_parameters_are_not_mistaken_for_ground_bytes() {
        // A truecolor SGR carries `;` and digits; none of it is an OSC.
        assert_eq!(scan(b"\x1b[38;2;255;0;0mred\x1b[0m"), vec![]);
    }

    #[test]
    fn signals_returned_per_read_are_capped_and_the_remainder_counted() {
        let mut scanner = Scanner::new();
        let signals = scanner.feed(&[0x07; 100]);
        assert_eq!(signals.len(), MAX_SIGNALS_PER_FEED);
        assert_eq!(scanner.dropped(), 100 - MAX_SIGNALS_PER_FEED as u64);
    }

    #[test]
    fn arbitrary_bytes_never_panic_and_never_retain_more_than_their_bounds() {
        // Not a fuzzer, but the shapes a fuzzer finds first: every byte value,
        // every introducer, in an order no CLI would produce.
        let mut scanner = Scanner::new();
        let mut seed = 0x9e3779b97f4a7c15u64;
        let mut chunk = Vec::with_capacity(4096);
        for _ in 0..256 {
            chunk.clear();
            for _ in 0..4096 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                chunk.push((seed >> 33) as u8);
            }
            scanner.feed(&chunk);
            assert!(scanner.payload.len() <= MAX_OSC_BYTES);
            assert!(scanner.ident.len() <= MAX_IDENT_BYTES);
            assert!(scanner.pending.len() <= MAX_PENDING_CHUNKED);
            assert!(scanner.line_buf.len() <= MAX_LINE_SCAN_BYTES);
            assert!(scanner.telemetry.len() <= MAX_TELEMETRY_BUFFER);
        }
    }

    #[test]
    fn osc7_with_a_foreign_host_is_ignored() {
        let cwd_of = |payload: &str| {
            let mut scanner = Scanner::new();
            scanner.feed(format!("\x1b]7;{payload}\x07").as_bytes());
            scanner.drain_telemetry()
        };
        let none: Vec<TelemetryEvent> = Vec::new();
        // A remote shell reports its own hostname; its path is not a local one.
        assert_eq!(cwd_of("file://build-box.example.com/home/ci/repo"), none);
        assert_eq!(cwd_of("file://localhost.evil.example/Users/dev/repo"), none);
        assert_eq!(cwd_of("file://user@localhost/Users/dev/repo"), none);
        // A `.local` (mDNS) name is foreign unless it is this machine's own.
        assert_eq!(
            cwd_of("file://not-this-mac-7f3a.local/Users/dev/repo"),
            none
        );
        assert_eq!(cwd_of("file://localhost:22/Users/dev/repo"), none);
        // Empty, localhost (any case) and this machine's own hostname are local.
        let local = vec![TelemetryEvent::Osc7Cwd("/Users/dev/repo".into())];
        assert_eq!(cwd_of("file:///Users/dev/repo"), local);
        assert_eq!(cwd_of("file://localhost/Users/dev/repo"), local);
        assert_eq!(cwd_of("file://LOCALHOST/Users/dev/repo"), local);
        if let Some(own) = local_hostname() {
            let short = own.split('.').next().unwrap().to_owned();
            assert_eq!(cwd_of(&format!("file://{own}/Users/dev/repo")), local);
            assert_eq!(
                cwd_of(&format!("file://{}/Users/dev/repo", own.to_uppercase())),
                local
            );
            assert_eq!(cwd_of(&format!("file://{short}/Users/dev/repo")), local);
            assert_eq!(
                cwd_of(&format!("file://{short}.local/Users/dev/repo")),
                local
            );
            // Own name with a different domain suffix is another machine.
            assert_eq!(
                cwd_of(&format!("file://{short}.evil.example/Users/dev/repo")),
                none
            );
        }
    }

    #[test]
    fn local_host_names_are_the_names_the_scanner_accepts() {
        let names = local_host_names();
        assert_eq!(names.is_empty(), local_hostname().is_none());
        for name in &names {
            assert_eq!(name, &name.to_ascii_lowercase());
            assert!(
                osc7_host_is_local(name),
                "{name} is in the list but the scanner calls it foreign"
            );
        }
        assert!(!names.iter().any(|n| n.is_empty() || n == "localhost"));
        // A machine named "localhost" adds only its `.local` form.
        assert_eq!(
            host_names_from(Some("LocalHost".into())),
            vec!["localhost.local".to_string()]
        );
    }

    #[test]
    fn osc7_host_rereads_the_hostname_after_a_rename() {
        use std::cell::{Cell, RefCell};
        // The machine was "old-mac" when the cache filled, and is "new-mac" now.
        let current = RefCell::new(Some("old-mac.example".to_owned()));
        let reads = Cell::new(0u32);
        let read = || {
            reads.set(reads.get() + 1);
            host_names_from(current.borrow().clone())
        };
        let mut cached = None;
        assert!(host_is_local_with("OLD-MAC", &mut cached, read));
        assert_eq!(reads.get(), 1, "the first look fills the cache");
        assert!(host_is_local_with("old-mac.local", &mut cached, read));
        assert_eq!(reads.get(), 1, "a cached name is not read again");

        *current.borrow_mut() = Some("new-mac.example".to_owned());
        assert!(
            host_is_local_with("new-mac", &mut cached, read),
            "a shell started after the rename reports the new name, which is still this machine"
        );
        assert_eq!(reads.get(), 2, "a miss reads the hostname once more");
        assert!(host_is_local_with("new-mac.example", &mut cached, read));
        assert_eq!(reads.get(), 2, "the refreshed names are cached");
        assert!(
            host_is_local_with("old-mac", &mut cached, read),
            "a shell started before the rename still reports the old name, and is still here"
        );
        assert_eq!(reads.get(), 2, "the old name is remembered, not re-read");
        assert!(!host_is_local_with(
            "build-box.example.com",
            &mut cached,
            read
        ));
        // Still local whatever the reader says.
        assert!(host_is_local_with("", &mut cached, read));
        assert!(host_is_local_with("LocalHost", &mut cached, read));
        // An unreadable hostname leaves only empty and localhost local.
        *current.borrow_mut() = None;
        let mut empty = None;
        assert!(!host_is_local_with("new-mac", &mut empty, read));
    }

    /// The frontend's list is the scanner's list: every name seen, current
    /// ones included, and a long run of renames trims only the oldest.
    #[test]
    fn remembered_host_names_keep_the_current_ones_and_drop_the_oldest() {
        let mut cached = None;
        let first = local_host_names_with(
            &mut cached,
            host_names_from(Some("old-mac.example".to_owned())),
        );
        assert_eq!(first, ["old-mac", "old-mac.example", "old-mac.local"]);
        let both = local_host_names_with(&mut cached, host_names_from(Some("new-mac".to_owned())));
        assert!(both.contains(&"old-mac".to_owned()), "{both:?}");
        assert!(both.contains(&"new-mac.local".to_owned()), "{both:?}");
        // An unreadable hostname adds nothing and forgets nothing.
        let same = local_host_names_with(&mut cached, Vec::new());
        assert_eq!(same, both);

        for rename in 0..20 {
            remember_names(
                &mut cached,
                host_names_from(Some(format!("mac-{rename}.example"))),
            );
        }
        let names = cached.clone().unwrap_or_default();
        assert_eq!(names.len(), MAX_SEEN_NAMES);
        assert!(!names.contains(&"old-mac".to_owned()), "{names:?}");
        for current in ["mac-19", "mac-19.example", "mac-19.local"] {
            assert!(names.contains(&current.to_owned()), "{names:?}");
        }
        // Re-reading a name already held moves it to the newest end, so it is
        // not the one trimmed next.
        remember_names(&mut cached, vec!["mac-12".to_owned()]);
        assert_eq!(
            cached.as_ref().and_then(|n| n.last()).map(String::as_str),
            Some("mac-12")
        );
    }

    #[test]
    fn telemetry_osc7_osc133_osc7501_and_loopback_urls_survive_byte_splits() {
        let stream = concat!(
            "\x1b]7;file://localhost/Users/dev/my%20repo/src-tauri\x07",
            "\x1b]133;A\x07$ cargo run\r\n",
            "\x1b]133;C\x07",
            "  ➜  Local:   \x1b[36mhttp://localhost:5173/\x1b[39m\r\n",
            "\x1b]7501;status;blocked;Approve migration\x1b\\",
            "\x1b]133;D;0\x07",
        );

        let mut whole_scanner = Scanner::new();
        whole_scanner.feed(stream.as_bytes());
        let expected = whole_scanner.drain_telemetry();

        assert_eq!(
            expected,
            vec![
                TelemetryEvent::Osc7Cwd("/Users/dev/my repo/src-tauri".into()),
                TelemetryEvent::Osc133(ShellMark::PromptStart),
                TelemetryEvent::Osc133(ShellMark::CommandExecuted),
                TelemetryEvent::LoopbackUrl("http://localhost:5173/".into()),
                TelemetryEvent::Osc7501(HerdrStatus {
                    state: HerdrState::Blocked,
                    detail: Some("Approve migration".into()),
                }),
                TelemetryEvent::Osc133(ShellMark::CommandFinished { exit_code: Some(0) }),
            ]
        );

        let mut split_scanner = Scanner::new();
        let mut by_byte = Vec::new();
        for &byte in stream.as_bytes() {
            split_scanner.feed(&[byte]);
            by_byte.extend(split_scanner.drain_telemetry());
        }
        assert_eq!(by_byte, expected);
    }

    #[test]
    fn herdr_bridge_events_belong_to_closed_bridge_vocabulary() {
        for state in [
            HerdrState::Working,
            HerdrState::Blocked,
            HerdrState::Idle,
            HerdrState::Done,
            HerdrState::Error,
        ] {
            let name = state.bridge_event();
            let ev = crate::alerts::bridge::event(name).unwrap_or_else(|| {
                panic!("Herdr state {state:?} mapped to unknown bridge event {name}")
            });
            assert_eq!(ev.urgency, state.urgency(), "{state:?}");
        }
        assert_eq!(HerdrState::Working.bridge_event(), "prompt_submitted");
        assert_eq!(HerdrState::Idle.bridge_event(), "prompt_submitted");
        assert_eq!(HerdrState::Blocked.bridge_event(), "agent_needs_input");
        assert_eq!(HerdrState::Done.bridge_event(), "agent_completed");
        assert_eq!(HerdrState::Error.bridge_event(), "error");

        assert_eq!(
            HerdrState::Working.urgency(),
            super::super::bridge::Urgency::Clear
        );
        assert_eq!(
            HerdrState::Idle.urgency(),
            super::super::bridge::Urgency::Clear
        );
        assert_eq!(
            HerdrState::Blocked.urgency(),
            super::super::bridge::Urgency::Blocking
        );
        assert_eq!(
            HerdrState::Done.urgency(),
            super::super::bridge::Urgency::Informational
        );
        assert_eq!(
            HerdrState::Error.urgency(),
            super::super::bridge::Urgency::Error
        );

        assert!(Channel::Bell.is_bare_bell());
        for osc in [Channel::Osc9, Channel::Osc777, Channel::Osc99] {
            assert!(!osc.is_bare_bell());
        }
        for ch in [
            Channel::Bell,
            Channel::Osc9,
            Channel::Osc777,
            Channel::Osc99,
        ] {
            assert_eq!(ch.urgency(), super::super::bridge::Urgency::Informational);
        }
    }

    #[test]
    fn osc7501_parses_key_value_and_colon_separators() {
        let mut scanner = Scanner::new();
        scanner.feed(b"\x1b]7501;state=working;message=Running cargo test\x07");
        scanner.feed(b"\x1b]7501;state=done:title_b64=QWxsIHRlc3RzIHBhc3NlZA==\x1b\\");
        scanner.feed(b"\x1b]7501;clear\x07\x1b]7501;?\x07");
        let events = scanner.drain_telemetry();
        assert_eq!(
            events,
            vec![
                TelemetryEvent::Osc7501(HerdrStatus {
                    state: HerdrState::Working,
                    detail: Some("Running cargo test".into()),
                }),
                TelemetryEvent::Osc7501(HerdrStatus {
                    state: HerdrState::Done,
                    detail: Some("All tests passed".into()),
                }),
                TelemetryEvent::Osc7501Clear,
                TelemetryEvent::Osc7501Probe,
            ]
        );
    }

    #[test]
    fn osc_title_deduplicates_spinner_frames_preserves_static_icons_and_never_crowds_buffer() {
        let mut scanner = Scanner::new();
        // 8-12 Hz Braille spinner frames collapse to one title event.
        scanner.feed("\x1b]0;⠋ Refactoring split panes\x07".as_bytes());
        scanner.feed("\x1b]2;⠙ Refactoring split panes\x1b\\".as_bytes());
        scanner.feed("\x1b]0;⠹ Refactoring split panes\x07".as_bytes());
        assert_eq!(
            scanner.drain_telemetry(),
            vec![TelemetryEvent::OscTitle("Refactoring split panes".into())]
        );

        // Starburst and dot spinner frames produce zero extra title events once normalized.
        for glyph in ['✢', '✶', '✻', '✽', '·'] {
            scanner.feed(format!("\x1b]2;{glyph} Refactoring split panes\x07").as_bytes());
        }
        assert!(scanner.drain_telemetry().is_empty());

        // Mid-title `·` separator and non-whitespace prefixes stay intact.
        scanner.feed("\x1b]2;api · worker\x07".as_bytes());
        assert_eq!(
            scanner.drain_telemetry(),
            vec![TelemetryEvent::OscTitle("api · worker".into())]
        );

        // Static status prefixes such as `✳` are preserved intact.
        scanner.feed("\x1b]2;✳ Running cargo test\x07".as_bytes());
        assert_eq!(
            scanner.drain_telemetry(),
            vec![TelemetryEvent::OscTitle("✳ Running cargo test".into())]
        );

        // Even 50 distinct OSC title updates in a single read chunk coalesce in-place
        // and never crowd out a subsequent OSC 7501 blocked status.
        let mut burst = String::new();
        for idx in 0..50 {
            burst.push_str(&format!("\x1b]2;Step {idx}\x07"));
        }
        burst.push_str("\x1b]7501;status;blocked;Approve schema\x07");
        scanner.feed(burst.as_bytes());
        assert_eq!(
            scanner.drain_telemetry(),
            vec![
                TelemetryEvent::OscTitle("Step 49".into()),
                TelemetryEvent::Osc7501(HerdrStatus {
                    state: HerdrState::Blocked,
                    detail: Some("Approve schema".into()),
                }),
            ]
        );
    }
    /// What agy 1.5 renders for a command permission dialog, as recorded in a
    /// real host transcript: colour, erase-to-end-of-line and CRLF line ends.
    const AGY_DIALOG: &str = "\x1b[33;1mCommand\x1b[m\x1b[K\r\n\
\x1b[37;1mRequesting permission for:\x1b[m\x1b[K\r\n\
\x1b[37m   git -C /w/repo diff --\x1b[m\x1b[K\r\n\
\x1b[37mdocs/ARCHITECTURE.md\x1b[m\r\n\r\n\
\x1b[1mRun this command?\x1b[m\x1b[K\r\n\
\x1b[94m> 1. Yes, run command\x1b[K\x1b[m\r\n\
  2. Yes, and always allow in this conversation\r\n  4. No, cancel\r\n";

    fn prompt_events(events: &[TelemetryEvent]) -> Vec<String> {
        events
            .iter()
            .map(|event| format!("{event:?}"))
            .filter(|text| text.contains("AgentPrompt"))
            .collect()
    }

    #[test]
    fn an_agy_permission_dialog_is_one_agent_prompt_however_the_reads_split() {
        for chunk in [AGY_DIALOG.len(), 7, 1] {
            let mut scanner = Scanner::new();
            let mut events = Vec::new();
            for piece in AGY_DIALOG.as_bytes().chunks(chunk) {
                scanner.feed(piece);
                events.extend(scanner.drain_telemetry());
            }
            let prompts = prompt_events(&events);
            assert_eq!(prompts.len(), 1, "chunk {chunk}: {events:?}");
            assert!(prompts[0].contains("git -C /w/repo diff --"), "{prompts:?}");
            assert!(prompts[0].contains("docs/ARCHITECTURE.md"), "{prompts:?}");
        }
    }

    #[test]
    fn text_that_only_mentions_the_dialog_is_not_a_prompt() {
        let mut scanner = Scanner::new();
        // The marker mid-line (a shell echoing a command, a diff), the question
        // with no request before it, and a request that is never asked.
        scanner.feed(b"$ printf 'Requesting permission for:' && echo 'Run this command?'\r\n");
        scanner.feed(b"Run this command?\r\n> 1. Yes, run command\r\n");
        scanner.feed(b"Requesting permission for:\r\n   ls\r\n$ \r\n");
        assert!(prompt_events(&scanner.drain_telemetry()).is_empty());
    }
}
