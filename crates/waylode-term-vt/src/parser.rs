// SPDX-FileCopyrightText: 2026 Stencil Labs, Inc.
// SPDX-FileCopyrightText: 2012-2019 The xterm.js authors, SourceLair and Christopher Jeffrey
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT

//! The escape sequence parser.
//!
//! The states and what each character does in them are xterm.js's
//! (`parser/EscapeSequenceParser.ts`), so what a malformed sequence swallows or prints is the
//! same. The result never depends on where the input is cut. Speed comes from Tern's two
//! shortcuts: text is handed over in runs, and a CSI sequence that lies whole in the input is read
//! in one loop.

/// Most bytes an OSC payload may have; a longer one is dropped whole.
const OSC_LIMIT: usize = 64 * 1024;
/// The limit for OSC 52, whose payload is a clipboard in base64.
const CLIPBOARD_LIMIT: usize = 1_400_000;
/// Most bytes of a DECRQSS request kept: the known ones have two.
const DCS_LIMIT: usize = 16;

/// What the parser drives.
pub(crate) trait Handler {
    /// Printable ASCII, not empty.
    fn print_ascii(&mut self, text: &[u8]);
    /// Prints the characters leading `text` and returns the bytes they took, stopping before
    /// the first that [`decode`] refuses or that is an ASCII control.
    fn print_text(&mut self, text: &[u8]) -> usize;
    /// A C0 or C1 control character. 0 also stands for the end of a string, which like any
    /// control keeps the next combining mark from joining what was printed before.
    fn control(&mut self, code: u8);
    /// `intermediates << 8 | final`, each intermediate a byte.
    fn esc(&mut self, key: u32);
    /// The key as in [`esc`](Self::esc), a private marker counting as the first intermediate.
    fn csi(&mut self, key: u32, params: &Params);
    /// A complete OSC sequence. The payload is valid UTF-8 without control characters.
    fn osc(&mut self, code: u32, payload: &[u8]);
    /// DECRQSS.
    fn request_status(&mut self, what: &[u8]);
    /// Whether to stop after the sequence just handled. Asked after each one.
    fn paused(&self) -> bool {
        false
    }
}

/// Parameters of a CSI sequence: at least one, which is 0 when none was given.
#[derive(Debug)]
pub(crate) struct Params {
    values: [i32; 32],
    len: u8,
    subs: [i32; 32],
    subs_len: u8,
    /// Range in `subs` of each parameter's subparameters.
    ranges: [(u8, u8); 32],
    in_sub: bool,
    full: bool,
    subs_full: bool,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            values: [0; 32],
            len: 1,
            subs: [0; 32],
            subs_len: 0,
            ranges: [(0, 0); 32],
            in_sub: false,
            full: false,
            subs_full: false,
        }
    }
}

impl Params {
    fn clear(&mut self) {
        self.values[0] = 0;
        self.len = 1;
        self.subs_len = 0;
        self.ranges[0] = (0, 0);
        self.in_sub = false;
        self.full = false;
        self.subs_full = false;
    }

    #[inline]
    fn push(&mut self, byte: u8) {
        match byte {
            b';' => {
                self.in_sub = false;
                if self.len as usize == self.values.len() {
                    self.full = true;
                    return;
                }
                self.ranges[self.len as usize] = (self.subs_len, self.subs_len);
                self.values[self.len as usize] = 0;
                self.len += 1;
            }
            b':' => {
                self.in_sub = true;
                if self.full || self.subs_len as usize == self.subs.len() {
                    self.subs_full = true;
                    return;
                }
                if self.subs_len == 0 {
                    // Kept only from the first subparameter on; see `subs`.
                    self.ranges = [(0, 0); 32];
                }
                // An omitted subparameter is -1.
                self.subs[self.subs_len as usize] = -1;
                self.subs_len += 1;
                self.ranges[self.len as usize - 1].1 += 1;
            }
            _ => {
                let value = if self.full || self.in_sub && self.subs_full {
                    return;
                } else if self.in_sub {
                    &mut self.subs[self.subs_len as usize - 1]
                } else {
                    &mut self.values[self.len as usize - 1]
                };
                let digit = i32::from(byte - b'0');
                *value = if *value == -1 {
                    digit
                } else {
                    value.saturating_mul(10).saturating_add(digit)
                };
            }
        }
    }

    /// Reads numbers and semicolons into empty parameters; returns the bytes used. What it leaves,
    /// [`push`](Self::push) takes.
    #[inline]
    fn read(&mut self, bytes: &[u8]) -> usize {
        let (mut value, mut len, mut at) = (0_u32, 0, 0);
        for &byte in bytes {
            match byte {
                // Seven digits fit without a check.
                b'0'..=b'9' if value < 1_000_000 => value = value * 10 + u32::from(byte - b'0'),
                b';' if len + 1 < self.values.len() => {
                    self.values[len] = value as i32;
                    len += 1;
                    value = 0;
                }
                _ => break,
            }
            at += 1;
        }
        self.values[len] = value as i32;
        self.len = len as u8 + 1;
        at
    }

    pub(crate) fn len(&self) -> usize {
        self.len as usize
    }

    pub(crate) fn values(&self) -> &[i32] {
        &self.values[..self.len as usize]
    }

    pub(crate) fn first(&self) -> i32 {
        self.values[0]
    }

    /// The first parameter as a count, 0 meaning 1.
    pub(crate) fn count(&self) -> usize {
        self.values[0].max(1) as usize
    }

    pub(crate) fn get(&self, index: usize) -> i32 {
        self.values().get(index).copied().unwrap_or(0)
    }

    pub(crate) fn subs(&self, index: usize) -> &[i32] {
        if self.is_flat() {
            return &[];
        }
        let (from, to) = self.ranges[index];
        &self.subs[from as usize..to as usize]
    }

    /// No parameter has subparameters.
    pub(crate) fn is_flat(&self) -> bool {
        self.subs_len == 0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    Ground,
    Escape,
    EscapeIntermediate,
    CsiEntry,
    CsiParam,
    CsiIntermediate,
    CsiIgnore,
    /// SOS and PM.
    Ignored,
    Osc,
    DcsEntry,
    DcsParam,
    DcsIntermediate,
    DcsIgnore,
    DcsPassthrough,
    ApcEntry,
    ApcIntermediate,
    ApcPassthrough,
}

/// A UTF-8 character of which only some bytes have come.
#[derive(Debug, Default)]
struct Partial {
    code: u32,
    len: u8,
    missing: u8,
}

/// An OSC payload being collected.
#[derive(Debug, Default)]
struct Osc {
    data: Vec<u8>,
    dropped: bool,
}

impl Osc {
    fn start(&mut self) {
        self.data.clear();
        self.dropped = false;
    }

    fn put(&mut self, bytes: &[u8]) {
        if self.dropped {
            return;
        }
        let len = self.data.len() + bytes.len();
        if len > OSC_LIMIT {
            // The number decides the limit; a run may bring it together with the payload.
            let head = self.data.iter().chain(bytes).take(3);
            let limit = if head.eq(b"52;") {
                CLIPBOARD_LIMIT + 3
            } else {
                OSC_LIMIT
            };
            if len > limit {
                self.data = Vec::new();
                self.dropped = true;
                return;
            }
        }
        self.data.extend_from_slice(bytes);
    }

    /// The number and the payload; `None` for a sequence without a number.
    fn split(&self) -> Option<(u32, &[u8])> {
        let digits = self.data.iter().take_while(|b| b.is_ascii_digit()).count();
        let payload = match self.data.get(digits) {
            Some(b';') => &self.data[digits + 1..],
            Some(_) => return None,
            None => &[],
        };
        let number = std::str::from_utf8(&self.data[..digits])
            .ok()?
            .parse()
            .ok()?;
        Some((number, payload))
    }
}

#[derive(Debug, Default)]
pub(crate) struct Parser {
    state: State,
    /// Private marker and intermediates, the latest in the low byte.
    collected: u32,
    params: Params,
    osc: Osc,
    dcs: Vec<u8>,
    /// The device control string is DECRQSS.
    dcs_wanted: bool,
    partial: Partial,
}

/// The character leading `bytes` and its length, when it is complete, valid, U+00A0 or above and not
/// U+FEFF, which xterm drops wherever it stands.
#[inline]
pub(crate) fn decode(bytes: &[u8]) -> Option<(u32, usize)> {
    let tail = |i: usize| match bytes.get(i) {
        Some(&b) if b & 0xc0 == 0x80 => Some(u32::from(b & 0x3f)),
        _ => None,
    };
    let lead = u32::from(*bytes.first()?);
    let (code, len) = match lead {
        0xe0..=0xef => ((lead & 0x0f) << 12 | tail(1)? << 6 | tail(2)?, 3),
        0xc2..=0xdf => ((lead & 0x1f) << 6 | tail(1)?, 2),
        0xf0..=0xf4 => (
            (lead & 0x07) << 18 | tail(1)? << 12 | tail(2)? << 6 | tail(3)?,
            4,
        ),
        _ => return None,
    };
    let least = [0xa0, 0x800, 0x1_0000][len - 2];
    (code >= least && code != 0xfeff && char::from_u32(code).is_some()).then_some((code, len))
}

/// How many printable ASCII bytes `bytes` starts with.
#[inline]
pub(crate) fn ascii_prefix(bytes: &[u8]) -> usize {
    const ONES: u64 = u64::MAX / 0xff;
    let mut at = 0;
    while let Some(word) = bytes[at..].first_chunk::<8>() {
        let word = u64::from_le_bytes(*word);
        let low = word & (0x7f * ONES);
        // The top bit of each byte that is 0x7f or above, or below 0x20.
        let stops = (word | (low + ONES) | !((word | (0x80 * ONES)) - 0x20 * ONES)) & (0x80 * ONES);
        if stops != 0 {
            return at + stops.trailing_zeros() as usize / 8;
        }
        at += 8;
    }
    at + bytes[at..]
        .iter()
        .take_while(|b| (0x20..0x7f).contains(*b))
        .count()
}

impl Parser {
    /// Returns the bytes used: all of them, unless `handler` paused.
    pub(crate) fn feed(&mut self, handler: &mut impl Handler, bytes: &[u8]) -> usize {
        let mut at = 0;
        while let Some(&byte) = bytes.get(at) {
            if self.state == State::Ground && self.partial.missing == 0 {
                let rest = &bytes[at..];
                match byte {
                    0x20..0x7f => {
                        let len = ascii_prefix(rest);
                        handler.print_ascii(&rest[..len]);
                        at += len;
                        continue;
                    }
                    0x1b => {
                        at += self.escape(handler, rest);
                        if handler.paused() {
                            return at;
                        }
                        continue;
                    }
                    0..0x20 => {
                        handler.control(byte);
                        at += 1;
                        continue;
                    }
                    0x80.. => {
                        let len = handler.print_text(rest);
                        if len > 0 {
                            at += len;
                            continue;
                        }
                    }
                    0x7f => {}
                }
            }
            if byte < 0x80 {
                // Whatever character was under way is dropped.
                self.partial.missing = 0;
                at += self.ascii(handler, byte, &bytes[at..]);
            } else {
                if let Some(code) = self.decode_byte(byte) {
                    self.wide(handler, code);
                }
                at += 1;
            }
            if handler.paused() {
                return at;
            }
        }
        at
    }

    /// An ESC in ground state. Returns the bytes used: the whole sequence when it is a CSI
    /// that ends in `bytes`, otherwise as far as the states below should go on from.
    #[inline]
    fn escape(&mut self, handler: &mut impl Handler, bytes: &[u8]) -> usize {
        self.clear();
        if bytes.get(1) != Some(&b'[') {
            self.state = State::Escape;
            return 1;
        }
        let mut at = 2;
        self.state = State::CsiEntry;
        if let Some(&marker @ b'<'..=b'?') = bytes.get(at) {
            self.collected = u32::from(marker);
            self.state = State::CsiParam;
            at += 1;
        }
        at += self.params.read(&bytes[at..]);
        if at > 2 {
            self.state = State::CsiParam;
        }
        while let Some(&byte) = bytes.get(at) {
            match byte {
                b'0'..=b';' => {
                    self.params.push(byte);
                    self.state = State::CsiParam;
                }
                0x40..0x7f => {
                    self.state = State::Ground;
                    handler.csi(self.collected << 8 | u32::from(byte), &self.params);
                    return at + 1;
                }
                _ => break,
            }
            at += 1;
        }
        at
    }

    fn clear(&mut self) {
        self.params.clear();
        self.collected = 0;
    }

    fn collect(&mut self, byte: u8) {
        self.collected = self.collected << 8 | u32::from(byte);
    }

    fn key(&self, last: u8) -> u32 {
        self.collected << 8 | u32::from(last)
    }

    /// Takes one more byte of a character; the code point once it is complete and valid.
    fn decode_byte(&mut self, byte: u8) -> Option<u32> {
        let partial = &mut self.partial;
        if byte & 0xc0 != 0x80 {
            let len = byte.leading_ones() as u8;
            *partial = if (2..=4).contains(&len) {
                Partial {
                    code: u32::from(byte) & (0x7f >> len),
                    len,
                    missing: len - 1,
                }
            } else {
                Partial::default()
            };
            return None;
        }
        if partial.missing == 0 {
            return None;
        }
        partial.code = partial.code << 6 | u32::from(byte & 0x3f);
        partial.missing -= 1;
        let least = [0x80, 0x800, 0x1_0000][partial.len as usize - 2];
        let code = partial.code;
        let complete = partial.missing == 0 && code >= least && code != 0xfeff;
        (complete && char::from_u32(code).is_some()).then_some(code)
    }

    /// Ends the string being collected. CAN and SUB drop it.
    fn end_string(&mut self, handler: &mut impl Handler, keep: bool) {
        match self.state {
            State::Osc if keep && !self.osc.dropped => {
                if let Some((code, payload)) = self.osc.split() {
                    handler.osc(code, payload);
                }
            }
            State::DcsPassthrough if keep && self.dcs_wanted => handler.request_status(&self.dcs),
            _ => {}
        }
        if matches!(
            self.state,
            State::Osc | State::DcsPassthrough | State::ApcPassthrough
        ) {
            handler.control(0);
        }
        if self.state == State::Osc && self.osc.data.capacity() > OSC_LIMIT {
            self.osc.data = Vec::new();
        }
    }

    fn start_dcs(&mut self, last: u8) {
        self.dcs.clear();
        self.dcs_wanted = self.key(last) == u32::from(b'$') << 8 | u32::from(b'q');
        self.state = State::DcsPassthrough;
    }

    /// One ASCII character in any state; returns the bytes used, more than one for a run inside
    /// a string.
    fn ascii(&mut self, handler: &mut impl Handler, byte: u8, rest: &[u8]) -> usize {
        use State::*;
        match byte {
            0x1b => {
                self.end_string(handler, true);
                self.clear();
                self.state = Escape;
                return 1;
            }
            0x18 | 0x1a => {
                self.end_string(handler, false);
                self.state = Ground;
                handler.control(byte);
                return 1;
            }
            0..0x20 => {
                match self.state {
                    Ground | Escape | EscapeIntermediate | CsiEntry | CsiParam
                    | CsiIntermediate | CsiIgnore => handler.control(byte),
                    Osc if byte == 0x07 => {
                        self.end_string(handler, true);
                        self.state = Ground;
                    }
                    DcsPassthrough => self.put_dcs(&[byte]),
                    _ => {}
                }
                return 1;
            }
            _ => {}
        }
        match (self.state, byte) {
            (Osc, _) => {
                let len = rest
                    .iter()
                    .take_while(|b| (0x20..0x80).contains(*b))
                    .count();
                self.osc.put(&rest[..len]);
                return len;
            }
            (Ignored | CsiIgnore | DcsIgnore, 0x7f) | (Ignored | DcsIgnore | ApcPassthrough, _) => {
            }
            (_, 0x7f) => {}
            (Ground, _) => {
                let len = ascii_prefix(rest);
                handler.print_ascii(&rest[..len]);
                return len;
            }
            (Escape, b'[') => {
                self.clear();
                self.state = CsiEntry;
            }
            (Escape, b']') => {
                self.osc.start();
                self.state = Osc;
            }
            (Escape, b'P') => {
                self.clear();
                self.state = DcsEntry;
            }
            (Escape, b'_') => {
                self.clear();
                self.state = ApcEntry;
            }
            (Escape, b'X' | b'^') => self.state = Ignored,
            (Escape | EscapeIntermediate, 0x20..0x30) => {
                self.collect(byte);
                self.state = EscapeIntermediate;
            }
            (Escape | EscapeIntermediate, _) => {
                self.state = Ground;
                handler.esc(self.key(byte));
            }
            (CsiEntry | CsiParam, b'0'..=b';') => {
                self.params.push(byte);
                self.state = CsiParam;
            }
            (CsiEntry, b'<'..=b'?') => {
                self.collect(byte);
                self.state = CsiParam;
            }
            (CsiParam, b'<'..=b'?') | (CsiIntermediate, 0x30..0x40) => self.state = CsiIgnore,
            (CsiEntry | CsiParam | CsiIntermediate, 0x20..0x30) => {
                self.collect(byte);
                self.state = CsiIntermediate;
            }
            (CsiEntry | CsiParam | CsiIntermediate, _) => {
                self.state = Ground;
                handler.csi(self.key(byte), &self.params);
            }
            (CsiIgnore, 0x40..) => self.state = Ground,
            (CsiIgnore, _) => {}
            (DcsEntry | DcsParam, b'0'..=b';') => self.state = DcsParam,
            (DcsEntry, b'<'..=b'?') => {
                self.collect(byte);
                self.state = DcsParam;
            }
            (DcsParam, b'<'..=b'?') | (DcsIntermediate, 0x30..0x40) => self.state = DcsIgnore,
            (DcsEntry | DcsParam | DcsIntermediate, 0x20..0x30) => {
                self.collect(byte);
                self.state = DcsIntermediate;
            }
            (DcsEntry | DcsParam | DcsIntermediate, _) => self.start_dcs(byte),
            (DcsPassthrough, _) => self.put_dcs(&[byte]),
            (ApcEntry | ApcIntermediate, 0x20..0x30) => self.state = ApcIntermediate,
            (ApcEntry | ApcIntermediate, _) => self.state = ApcPassthrough,
        }
        1
    }

    fn put_dcs(&mut self, bytes: &[u8]) {
        if self.dcs_wanted && self.dcs.len() <= DCS_LIMIT {
            self.dcs.extend_from_slice(bytes);
        }
    }

    /// A character above ASCII in any state.
    fn wide(&mut self, handler: &mut impl Handler, code: u32) {
        use State::*;
        let mut utf8 = [0; 4];
        let ch = char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER);
        let text = ch.encode_utf8(&mut utf8).as_bytes();
        if code >= 0xa0 {
            match self.state {
                Ground => {
                    handler.print_text(text);
                }
                Osc => self.osc.put(text),
                DcsPassthrough => self.put_dcs(text),
                CsiIgnore | DcsIgnore | ApcPassthrough => {}
                // Not expected here: the sequence is given up and the character with it.
                _ => self.state = Ground,
            }
            return;
        }
        // A C1 control acts in every state, and in a string it is the end of it.
        match code as u8 {
            0x9c => {
                self.end_string(handler, true);
                self.state = Ground;
            }
            control => {
                let next = match control {
                    0x90 => DcsEntry,
                    0x98 | 0x9e => Ignored,
                    0x9b => CsiEntry,
                    0x9d => Osc,
                    0x9f => ApcEntry,
                    _ => Ground,
                };
                self.state = next;
                match next {
                    Ground => handler.control(control),
                    Osc => self.osc.start(),
                    Ignored => {}
                    _ => self.clear(),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes down what the parser asks for.
    #[derive(Default)]
    struct Log(String);

    impl Handler for Log {
        fn print_ascii(&mut self, text: &[u8]) {
            assert!(!text.is_empty());
            self.0.push_str(std::str::from_utf8(text).unwrap());
        }

        fn print_text(&mut self, text: &[u8]) -> usize {
            let mut at = 0;
            while let Some((code, len)) = decode(&text[at..]) {
                self.0.push(char::from_u32(code).unwrap());
                at += len;
            }
            at
        }

        fn control(&mut self, code: u8) {
            if !matches!(code, 0 | 0x18) {
                self.0 += &format!("<{code:02x}>");
            }
        }

        fn esc(&mut self, key: u32) {
            self.0 += &format!("<esc {key:x}>");
        }

        fn csi(&mut self, key: u32, params: &Params) {
            self.0 += &format!("<csi {key:x}");
            for (i, value) in params.values().iter().enumerate() {
                self.0 += &format!(" {value}{:?}", params.subs(i));
            }
            self.0.push('>');
        }

        fn osc(&mut self, code: u32, payload: &[u8]) {
            self.0 += &format!(
                "<osc {code} {} {:?}>",
                payload.len(),
                &payload[..payload.len().min(9)]
            );
        }

        fn request_status(&mut self, what: &[u8]) {
            self.0 += &format!("<decrqss {what:?}>");
        }
    }

    fn whole(bytes: &[u8]) -> String {
        let mut log = Log::default();
        Parser::default().feed(&mut log, bytes);
        log.0
    }

    /// The answer, after checking that no cut changes it.
    fn parse(bytes: &[u8]) -> String {
        let expected = whole(bytes);
        for cut in 0..=bytes.len() {
            let (mut parser, mut log) = (Parser::default(), Log::default());
            parser.feed(&mut log, &bytes[..cut]);
            parser.feed(&mut log, &bytes[cut..]);
            assert_eq!(log.0, expected, "cut at {cut} of {bytes:?}");
        }
        let (mut parser, mut log) = (Parser::default(), Log::default());
        bytes.iter().for_each(|b| {
            parser.feed(&mut log, &[*b]);
        });
        assert_eq!(log.0, expected, "byte at a time: {bytes:?}");
        expected
    }

    #[test]
    fn sequences_come_apart() {
        let cases: &[(&[u8], &str)] = &[
            (b"ab\r\ncd", "ab<0d><0a>cd"),
            (b"\x1b[1;22m", "<csi 6d 1[] 22[]>"),
            (b"\x1b[m", "<csi 6d 0[]>"),
            (b"\x1b[;m", "<csi 6d 0[] 0[]>"),
            (b"\x1b[?25l", "<csi 3f6c 25[]>"),
            (b"\x1b[?2026$p", "<csi 3f2470 2026[]>"),
            (b"\x1b[38:2::1:2:3m", "<csi 6d 38[2, -1, 1, 2, 3]>"),
            (b"\x1b[ q", "<csi 2071 0[]>"),
            (b"\x1b(0", "<esc 2830>"),
            (b"\x1b\\", "<esc 5c>"),
            (b"\x1b]0;t\x07x", "<osc 0 1 [116]>x"),
            (b"\x1b]8;;u\x1b\\x", "<osc 8 2 [59, 117]><esc 5c>x"),
            (b"\x1b]7\x07", "<osc 7 0 []>"),
            (b"\x1b]x;y\x07z", "z"),
            (b"\x1bP$qm\x1b\\", "<decrqss [109]><esc 5c>"),
            (b"\x1bP1;2|xyz\x1b\\a", "<esc 5c>a"),
            (b"\x1b_Gabc\x1b\\d", "<esc 5c>d"),
            (b"\x1bXabc\x1b\\d", "<esc 5c>d"),
            // Controls act inside a sequence, CAN gives it up without printing.
            (b"\x1b[1\x072m", "<07><csi 6d 12[]>"),
            (b"\x1b[\x07?25l", "<07><csi 3f6c 25[]>"),
            (b"\x1b[12\x18m", "m"),
            (b"\x1b[?2026\x18x", "x"),
            (b"\x1b]52;c;QQ\x18x", "x"),
            // A misplaced marker spoils the sequence up to its end.
            (b"\x1b[1?2h3", "3"),
            (b"\x1b[ 1mx", "x"),
            // DEL is nothing.
            (b"a\x7fb\x1b[1\x7f2m", "ab<csi 6d 12[]>"),
            ("é漢🚀".as_bytes(), "é漢🚀"),
            // C1 controls come as two UTF-8 bytes; a bare byte is invalid and vanishes.
            ("\u{9b}5m\u{84}".as_bytes(), "<csi 6d 5[]><84>"),
            (b"a\x9b5mb", "a5mb"),
            (b"a\xffb\xc3c\xe6\xbcd\xf0\x9f\x1b[m", "abcd<csi 6d 0[]>"),
            (b"\xed\xa0\x80\xc0\x80\xef\xbb\xbfx", "x"),
            // A character above ASCII gives a sequence up and goes with it.
            ("\x1b[1é2mx".as_bytes(), "2mx"),
            ("\x1b]2;é\u{9c}x".as_bytes(), "<osc 2 2 [195, 169]>x"),
        ];
        for (bytes, expected) in cases {
            assert_eq!(
                parse(bytes),
                *expected,
                "{:?}",
                String::from_utf8_lossy(bytes)
            );
        }
    }

    #[test]
    fn parameters_are_bounded() {
        let many = [b"\x1b[".as_slice(), &b"7;".repeat(40), b"m"].concat();
        assert_eq!(whole(&many).matches(" 7[]").count(), 32);
        let subs = [b"\x1b[4".as_slice(), &b":1".repeat(40), b"m"].concat();
        assert_eq!(whole(&subs).matches('1').count(), 32);
        assert_eq!(parse(b"\x1b[99999999999m"), "<csi 6d 2147483647[]>");
    }

    #[test]
    fn a_payload_over_its_limit_is_dropped_whole() {
        for (code, limit) in [("7", OSC_LIMIT - 2), ("52", CLIPBOARD_LIMIT)] {
            for (len, kept) in [(limit, true), (limit + 1, false)] {
                let input = format!("\x1b]{code};{}\x07end", "x".repeat(len));
                let log = whole(input.as_bytes());
                assert_eq!(log.starts_with("<osc"), kept, "OSC {code} with {len}");
                assert!(log.ends_with("end"));
                // In small pieces, where the number arrives long before the limit is met.
                let (mut parser, mut log) = (Parser::default(), Log::default());
                input.as_bytes().chunks(1000).for_each(|c| {
                    parser.feed(&mut log, c);
                });
                assert_eq!(
                    log.0.starts_with("<osc"),
                    kept,
                    "OSC {code} with {len} in pieces"
                );
                assert!(parser.osc.data.capacity() <= OSC_LIMIT);
            }
        }
    }

    #[test]
    fn the_ascii_scan_finds_the_first_other_byte() {
        for len in 0..40 {
            for at in 0..len {
                for stop in [0x00, 0x1f, 0x7f, 0x80, 0xff] {
                    let mut bytes = vec![b'~'; len];
                    bytes[at] = stop;
                    assert_eq!(ascii_prefix(&bytes), at);
                }
            }
            assert_eq!(ascii_prefix(&vec![b' '; len]), len);
        }
    }
}
