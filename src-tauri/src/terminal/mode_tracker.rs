//! Lightweight host-side terminal mode tracker.
//!
//! Inspects PTY output chunks in the reader loop without allocating a cell grid
//! and records only the active terminal modes needed to restore a reattaching
//! xterm.js view cleanly:
//! - Alternate screen buffer (`?1049`, `?1047`, `?47`)
//! - Bracketed paste (`?2004`)
//! - Mouse reporting (`?9`, `?1000`, `?1001`, `?1002`, `?1003`) and extensions
//!   (`?1004` focus events, `?1005` UTF-8, `?1006` SGR, `?1015` urxvt, `?1016` SGR-pixels)
//! - Application cursor keys (DECCKM `?1`)
//! - Cursor visibility (DECTCEM `?25`)
//! - Window title (OSC `0;` / `2;`)
//!
//! All state is O(1) bounded in memory (under 1 KiB per session) and handles
//! escape sequences split across arbitrary chunk boundaries.

/// Maximum bytes retained for a session's window title.
const MAX_TITLE_BYTES: usize = 512;
/// Maximum parameter bytes buffered for a single CSI sequence.
const MAX_CSI_PARAM_BYTES: usize = 64;
/// Maximum intermediate bytes buffered for a single CSI sequence.
const MAX_CSI_INTERMEDIATE_BYTES: usize = 4;

/// Active mouse tracking protocol (mutually exclusive in xterm).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum MouseTracking {
    #[default]
    None,
    /// DECSET `?9` (X10 mouse reporting)
    X10,
    /// DECSET `?1000` (VT200 normal tracking)
    Normal,
    /// DECSET `?1001` (VT200 highlight tracking)
    Highlight,
    /// DECSET `?1002` (button-event tracking)
    ButtonEvent,
    /// DECSET `?1003` (any-event tracking)
    AnyEvent,
}

impl MouseTracking {
    fn dec_mode(self) -> Option<u16> {
        match self {
            Self::None => None,
            Self::X10 => Some(9),
            Self::Normal => Some(1000),
            Self::Highlight => Some(1001),
            Self::ButtonEvent => Some(1002),
            Self::AnyEvent => Some(1003),
        }
    }
}

/// Snapshot of active terminal modes for a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TerminalModes {
    pub alternate_screen: bool,
    pub bracketed_paste: bool,
    pub mouse_tracking: MouseTracking,
    pub focus_events: bool,
    pub utf8_mouse: bool,
    pub sgr_mouse: bool,
    pub urxvt_mouse: bool,
    pub sgr_pixels_mouse: bool,
    pub application_cursor_keys: bool,
    pub cursor_visible: bool,
    pub window_title: Option<String>,
}

impl Default for TerminalModes {
    fn default() -> Self {
        Self {
            alternate_screen: false,
            bracketed_paste: false,
            mouse_tracking: MouseTracking::None,
            focus_events: false,
            utf8_mouse: false,
            sgr_mouse: false,
            urxvt_mouse: false,
            sgr_pixels_mouse: false,
            application_cursor_keys: false,
            cursor_visible: true,
            window_title: None,
        }
    }
}

impl TerminalModes {
    /// Clean mode-reset preamble prepended before replaying historical bytes
    /// so xterm.js starts from known default modes and SGR attributes.
    pub(super) fn reset_preamble() -> &'static [u8] {
        b"\x1b[?1049l\x1b[?2004l\x1b[?9l\x1b[?1000l\x1b[?1001l\x1b[?1002l\x1b[?1003l\x1b[?1004l\x1b[?1005l\x1b[?1006l\x1b[?1015l\x1b[?1016l\x1b[?1l\x1b[?25h\x1b[0m"
    }

    /// Emits the ANSI escape sequences needed to restore all non-default active
    /// modes tracked for this session before live output resumes.
    pub(super) fn restore_sequence(&self) -> Vec<u8> {
        let mut out = Vec::new();
        if self.alternate_screen {
            out.extend_from_slice(b"\x1b[?1049h");
        }
        if self.bracketed_paste {
            out.extend_from_slice(b"\x1b[?2004h");
        }
        if let Some(code) = self.mouse_tracking.dec_mode() {
            out.extend_from_slice(format!("\x1b[?{code}h").as_bytes());
        }
        if self.focus_events {
            out.extend_from_slice(b"\x1b[?1004h");
        }
        if self.utf8_mouse {
            out.extend_from_slice(b"\x1b[?1005h");
        }
        if self.sgr_mouse {
            out.extend_from_slice(b"\x1b[?1006h");
        }
        if self.urxvt_mouse {
            out.extend_from_slice(b"\x1b[?1015h");
        }
        if self.sgr_pixels_mouse {
            out.extend_from_slice(b"\x1b[?1016h");
        }
        if self.application_cursor_keys {
            out.extend_from_slice(b"\x1b[?1h");
        }
        if !self.cursor_visible {
            out.extend_from_slice(b"\x1b[?25l");
        }
        if let Some(title) = &self.window_title {
            out.extend_from_slice(b"\x1b]2;");
            for byte in title.as_bytes() {
                // Never allow C0 controls or DEL inside an OSC title payload.
                if *byte >= 0x20 && *byte != 0x7f {
                    out.push(*byte);
                }
            }
            out.push(0x07);
        }
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParserState {
    Ground,
    Escape,
    /// Saw UTF-8 C1 lead byte `0xC2` in Ground state.
    Utf8C1,
    Csi,
    Osc,
    /// Saw `ESC` inside an OSC string (expecting `\` for ST).
    OscEsc,
    /// Saw `0xC2` inside an OSC string (checking for `0x9C` UTF-8 ST).
    OscUtf8C1,
}

/// Streaming VT/xterm mode tracker.
#[derive(Debug)]
pub(super) struct ModeTracker {
    modes: TerminalModes,
    state: ParserState,
    csi_prefix: Option<u8>,
    csi_params: Vec<u8>,
    csi_intermediates: Vec<u8>,
    csi_overflow: bool,
    osc_buf: Vec<u8>,
    osc_overflow: bool,
}

impl Default for ModeTracker {
    fn default() -> Self {
        Self {
            modes: TerminalModes::default(),
            state: ParserState::Ground,
            csi_prefix: None,
            csi_params: Vec::with_capacity(32),
            csi_intermediates: Vec::with_capacity(MAX_CSI_INTERMEDIATE_BYTES),
            csi_overflow: false,
            osc_buf: Vec::with_capacity(64),
            osc_overflow: false,
        }
    }
}

impl ModeTracker {
    /// Inspects a chunk of PTY output bytes, updating tracked modes across
    /// arbitrary chunk boundaries.
    pub(super) fn feed(&mut self, data: &[u8]) {
        for &byte in data {
            self.step(byte);
        }
    }

    /// Returns a snapshot of the currently active terminal modes.
    pub(super) fn snapshot(&self) -> TerminalModes {
        self.modes.clone()
    }

    fn reset_csi(&mut self) {
        self.csi_prefix = None;
        self.csi_params.clear();
        self.csi_intermediates.clear();
        self.csi_overflow = false;
    }

    fn reset_osc(&mut self) {
        self.osc_buf.clear();
        self.osc_overflow = false;
    }

    fn enter_csi(&mut self) {
        self.reset_csi();
        self.state = ParserState::Csi;
    }

    fn enter_osc(&mut self) {
        self.reset_osc();
        self.state = ParserState::Osc;
    }

    fn step(&mut self, byte: u8) {
        match self.state {
            ParserState::Ground => match byte {
                0x1b => self.state = ParserState::Escape,
                0xc2 => self.state = ParserState::Utf8C1,
                _ => {}
            },
            ParserState::Utf8C1 => match byte {
                0x9b => self.enter_csi(),
                0x9d => self.enter_osc(),
                0x1b => self.state = ParserState::Escape,
                0xc2 => self.state = ParserState::Utf8C1,
                _ => self.state = ParserState::Ground,
            },
            ParserState::Escape => match byte {
                b'[' => self.enter_csi(),
                b']' => self.enter_osc(),
                // RIS (Full Reset)
                b'c' => {
                    self.modes = TerminalModes::default();
                    self.state = ParserState::Ground;
                }
                0x1b => self.state = ParserState::Escape,
                // Intermediate bytes in ESC sequences (e.g. ESC ( B) — ignore and wait
                0x20..=0x2f => {}
                _ => self.state = ParserState::Ground,
            },
            ParserState::Csi => match byte {
                0x1b => self.state = ParserState::Escape,
                0x18 | 0x1a => self.state = ParserState::Ground,
                // C0 controls execute in place inside CSI without aborting it.
                0x00..=0x1f | 0x7f => {}
                b'<'..=b'?' => {
                    if self.csi_prefix.is_none()
                        && self.csi_params.is_empty()
                        && self.csi_intermediates.is_empty()
                    {
                        self.csi_prefix = Some(byte);
                    } else {
                        self.csi_overflow = true;
                    }
                }
                b'0'..=b'9' | b';' | b':' => {
                    if !self.csi_intermediates.is_empty() {
                        self.csi_overflow = true;
                    } else if self.csi_params.len() < MAX_CSI_PARAM_BYTES {
                        self.csi_params.push(byte);
                    } else {
                        self.csi_overflow = true;
                    }
                }
                0x20..=0x2f => {
                    if self.csi_intermediates.len() < MAX_CSI_INTERMEDIATE_BYTES {
                        self.csi_intermediates.push(byte);
                    } else {
                        self.csi_overflow = true;
                    }
                }
                0x40..=0x7e => {
                    if !self.csi_overflow {
                        self.dispatch_csi(byte);
                    }
                    self.state = ParserState::Ground;
                }
                _ => self.state = ParserState::Ground,
            },
            ParserState::Osc => match byte {
                // BEL terminates OSC
                0x07 => {
                    self.dispatch_osc();
                    self.state = ParserState::Ground;
                }
                0x1b => self.state = ParserState::OscEsc,
                0xc2 => self.state = ParserState::OscUtf8C1,
                0x18 | 0x1a => {
                    self.reset_osc();
                    self.state = ParserState::Ground;
                }
                _ => {
                    if self.osc_buf.len() < MAX_TITLE_BYTES + 16 {
                        self.osc_buf.push(byte);
                    } else {
                        self.osc_overflow = true;
                    }
                }
            },
            ParserState::OscEsc => match byte {
                // 7-bit ST (`ESC \`) terminates OSC
                b'\\' => {
                    self.dispatch_osc();
                    self.state = ParserState::Ground;
                }
                // Another ESC sequence interrupted the OSC: finalize and re-dispatch.
                b'[' => {
                    self.dispatch_osc();
                    self.enter_csi();
                }
                b']' => {
                    self.dispatch_osc();
                    self.enter_osc();
                }
                0x1b => {
                    self.dispatch_osc();
                    self.state = ParserState::Escape;
                }
                _ => {
                    self.dispatch_osc();
                    self.state = ParserState::Ground;
                }
            },
            ParserState::OscUtf8C1 => match byte {
                // UTF-8 C1 ST (`0xC2 0x9C`) terminates OSC
                0x9c => {
                    self.dispatch_osc();
                    self.state = ParserState::Ground;
                }
                // Other C1 controls interrupt OSC
                0x80..=0x9f => {
                    self.reset_osc();
                    match byte {
                        0x9b => self.enter_csi(),
                        0x9d => self.enter_osc(),
                        _ => self.state = ParserState::Ground,
                    }
                }
                // Ordinary UTF-8 character beginning with 0xC2 (e.g. U+00A0..U+00BF)
                _ => {
                    if self.osc_buf.len() + 2 <= MAX_TITLE_BYTES + 16 {
                        self.osc_buf.push(0xc2);
                        self.osc_buf.push(byte);
                    } else {
                        self.osc_overflow = true;
                    }
                    self.state = ParserState::Osc;
                }
            },
        }
    }

    fn dispatch_csi(&mut self, final_byte: u8) {
        // DECSTR (Soft Terminal Reset): `CSI ! p`
        if self.csi_prefix.is_none()
            && self.csi_params.is_empty()
            && self.csi_intermediates.as_slice() == b"!"
            && final_byte == b'p'
        {
            self.modes.bracketed_paste = false;
            self.modes.mouse_tracking = MouseTracking::None;
            self.modes.focus_events = false;
            self.modes.utf8_mouse = false;
            self.modes.sgr_mouse = false;
            self.modes.urxvt_mouse = false;
            self.modes.sgr_pixels_mouse = false;
            self.modes.application_cursor_keys = false;
            self.modes.cursor_visible = true;
            return;
        }

        // DEC private mode set/reset: `CSI ? Ps ; Ps ... h/l`
        if self.csi_prefix != Some(b'?')
            || !self.csi_intermediates.is_empty()
            || !matches!(final_byte, b'h' | b'l')
        {
            return;
        }
        let enable = final_byte == b'h';
        let mut params = std::mem::take(&mut self.csi_params);
        for part in params.split(|&b| b == b';') {
            if part.is_empty() || part.contains(&b':') {
                continue;
            }
            let Ok(text) = std::str::from_utf8(part) else {
                continue;
            };
            let Ok(code) = text.parse::<u16>() else {
                continue;
            };
            self.apply_dec_private_mode(code, enable);
        }
        params.clear();
        self.csi_params = params;
    }

    fn apply_dec_private_mode(&mut self, code: u16, enable: bool) {
        match code {
            // DECCKM: application cursor keys
            1 => self.modes.application_cursor_keys = enable,
            // DECTCEM: cursor visibility
            25 => self.modes.cursor_visible = enable,
            // Alternate screen buffer variants
            47 | 1047 | 1049 => self.modes.alternate_screen = enable,
            // Mouse tracking protocols
            9 => self.set_mouse_tracking(MouseTracking::X10, enable),
            1000 => self.set_mouse_tracking(MouseTracking::Normal, enable),
            1001 => self.set_mouse_tracking(MouseTracking::Highlight, enable),
            1002 => self.set_mouse_tracking(MouseTracking::ButtonEvent, enable),
            1003 => self.set_mouse_tracking(MouseTracking::AnyEvent, enable),
            // Mouse / focus extensions
            1004 => self.modes.focus_events = enable,
            1005 => self.modes.utf8_mouse = enable,
            1006 => self.modes.sgr_mouse = enable,
            1015 => self.modes.urxvt_mouse = enable,
            1016 => self.modes.sgr_pixels_mouse = enable,
            // Bracketed paste
            2004 => self.modes.bracketed_paste = enable,
            _ => {}
        }
    }

    fn set_mouse_tracking(&mut self, mode: MouseTracking, enable: bool) {
        if enable {
            self.modes.mouse_tracking = mode;
        } else if self.modes.mouse_tracking == mode {
            self.modes.mouse_tracking = MouseTracking::None;
        }
    }

    fn dispatch_osc(&mut self) {
        if let Some(sep) = self.osc_buf.iter().position(|&b| b == b';') {
            let cmd = &self.osc_buf[..sep];
            if matches!(cmd, b"0" | b"2") {
                let raw_title = &self.osc_buf[sep + 1..];
                let mut title = String::from_utf8_lossy(raw_title).into_owned();
                if title.len() > MAX_TITLE_BYTES {
                    let mut end = MAX_TITLE_BYTES;
                    while !title.is_char_boundary(end) {
                        end -= 1;
                    }
                    title.truncate(end);
                }
                self.modes.window_title = if title.is_empty() { None } else { Some(title) };
            }
        }
        self.reset_osc();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_alt_screen_bracketed_paste_mouse_cursor_and_title() {
        let mut tracker = ModeTracker::default();
        assert_eq!(tracker.snapshot(), TerminalModes::default());

        tracker
            .feed(b"\x1b[?1049h\x1b[?2004h\x1b[?1002;1006h\x1b[?1h\x1b[?25l\x1b]2;vim main.rs\x07");
        let snap = tracker.snapshot();
        assert!(snap.alternate_screen);
        assert!(snap.bracketed_paste);
        assert_eq!(snap.mouse_tracking, MouseTracking::ButtonEvent);
        assert!(snap.sgr_mouse);
        assert!(snap.application_cursor_keys);
        assert!(!snap.cursor_visible);
        assert_eq!(snap.window_title.as_deref(), Some("vim main.rs"));

        let restore = String::from_utf8(snap.restore_sequence()).unwrap();
        assert!(restore.contains("\x1b[?1049h"));
        assert!(restore.contains("\x1b[?2004h"));
        assert!(restore.contains("\x1b[?1002h"));
        assert!(restore.contains("\x1b[?1006h"));
        assert!(restore.contains("\x1b[?1h"));
        assert!(restore.contains("\x1b[?25l"));
        assert!(restore.contains("\x1b]2;vim main.rs\x07"));

        // Disable modes
        tracker.feed(b"\x1b[?1049l\x1b[?2004l\x1b[?1002l\x1b[?1006l\x1b[?1l\x1b[?25h\x1b]0;\x1b\\");
        let after = tracker.snapshot();
        assert_eq!(after, TerminalModes::default());
        assert!(after.restore_sequence().is_empty());
    }

    #[test]
    fn tracks_modes_accurately_across_one_byte_chunk_boundaries() {
        let stream = concat!(
            "hello world",
            "\x1b[?1049h",
            "\x1b[?2004h",
            "\x1b[?1003;1006;1004h",
            "\x1b[?1h",
            "\x1b[?25l",
            "\x1b]0;build \u{00a9} 2026\x1b\\",
        )
        .as_bytes();

        let mut whole = ModeTracker::default();
        whole.feed(stream);

        let mut byte_by_byte = ModeTracker::default();
        for b in stream {
            byte_by_byte.feed(&[*b]);
        }

        assert_eq!(whole.snapshot(), byte_by_byte.snapshot());
        let snap = byte_by_byte.snapshot();
        assert!(snap.alternate_screen);
        assert!(snap.bracketed_paste);
        assert_eq!(snap.mouse_tracking, MouseTracking::AnyEvent);
        assert!(snap.sgr_mouse);
        assert!(snap.focus_events);
        assert!(snap.application_cursor_keys);
        assert!(!snap.cursor_visible);
        assert_eq!(snap.window_title.as_deref(), Some("build \u{00a9} 2026"));

        // Now exit alt screen and disable bracketed paste + mouse split byte-by-byte
        let exit_stream = b"\x1b[?1049l\x1b[?2004l\x1b[?1003l";
        for b in exit_stream {
            byte_by_byte.feed(&[*b]);
        }
        let after = byte_by_byte.snapshot();
        assert!(!after.alternate_screen);
        assert!(!after.bracketed_paste);
        assert_eq!(after.mouse_tracking, MouseTracking::None);
    }

    #[test]
    fn handles_utf8_c1_introducers_and_resets() {
        let mut tracker = ModeTracker::default();
        // UTF-8 C1 CSI (0xC2 0x9B) and OSC (0xC2 0x9D) terminated by C1 ST (0xC2 0x9C)
        tracker.feed(b"\xc2\x9b?1047h\xc2\x9b?2004h\xc2\x9d2;c1 title\xc2\x9c");
        let snap = tracker.snapshot();
        assert!(snap.alternate_screen);
        assert!(snap.bracketed_paste);
        assert_eq!(snap.window_title.as_deref(), Some("c1 title"));

        // Soft reset DECSTR resets cursor/mouse/paste/app-cursor
        tracker.feed(b"\x1b[!p");
        assert!(!tracker.snapshot().bracketed_paste);
        assert!(tracker.snapshot().cursor_visible);

        // Full reset RIS resets everything including alt screen and title
        tracker.feed(b"\x1bc");
        assert_eq!(tracker.snapshot(), TerminalModes::default());
    }

    #[test]
    fn mouse_mode_replacement_and_bounded_title() {
        let mut tracker = ModeTracker::default();
        tracker.feed(b"\x1b[?1000h\x1b[?1002h");
        assert_eq!(
            tracker.snapshot().mouse_tracking,
            MouseTracking::ButtonEvent
        );
        // Disabling 1000 while 1002 is active must not clear 1002
        tracker.feed(b"\x1b[?1000l");
        assert_eq!(
            tracker.snapshot().mouse_tracking,
            MouseTracking::ButtonEvent
        );
        tracker.feed(b"\x1b[?1002l");
        assert_eq!(tracker.snapshot().mouse_tracking, MouseTracking::None);

        // Overly long OSC title is bounded
        let long = format!("\x1b]2;{}\x07", "x".repeat(4096));
        tracker.feed(long.as_bytes());
        assert_eq!(
            tracker.snapshot().window_title.as_deref().map(str::len),
            Some(MAX_TITLE_BYTES)
        );
    }
}
