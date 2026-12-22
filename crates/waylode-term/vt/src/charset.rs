// SPDX-FileCopyrightText: 2012-2019 The xterm.js authors, SourceLair and Christopher Jeffrey
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT

//! Character sets a program can designate (SCS), with xterm.js's tables (`data/Charsets.ts`).

/// Replacements as pairs of the ASCII character and what it prints.
type Pairs = &'static str;

const GRAPHICS: Pairs = "`◆a▒b␉c␌d␍e␊f°g±h␤i␋j┘k┐l┌m└n┼o⎺p⎻q─r⎼s⎽t├u┤v┴w┬x│y≤z≥{π|≠}£~·";
const BRITISH: Pairs = "#£";
const DUTCH: Pairs = "#£@¾[i\\½]|{¨|f}¼~´";
const FINNISH: Pairs = "[Ä\\Ö]Å^Ü`é{ä|ö}å~ü";
const FRENCH: Pairs = "#£@à[°\\ç]§{é|ù}è~¨";
const FRENCH_CANADIAN: Pairs = "@à[â\\ç]ê^î`ô{é|ù}è~û";
const GERMAN: Pairs = "@§[Ä\\Ö]Ü{ä|ö}ü~ß";
const ITALIAN: Pairs = "#£@§[°\\ç]é`ù{à|ò}è~ì";
const NORWEGIAN: Pairs = "@Ä[Æ\\Ø]Å^Ü`ä{æ|ø}å~ü";
const SPANISH: Pairs = "#£@§[¡\\Ñ]¿{°|ñ}ç";
const SWEDISH: Pairs = "@É[Ä\\Ö]Å^Ü`é{ä|ö}å~ü";
const SWISS: Pairs = "#ù@à[é\\ç]ê^î_è`ô{ä|ö}ü~û";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Charset {
    #[default]
    Ascii,
    Mapped(Pairs),
}

impl Charset {
    /// The set a designation's final byte names, `None` for one xterm does not know.
    pub(crate) const fn designated(byte: u8) -> Option<Self> {
        Some(Self::Mapped(match byte {
            b'B' => return Some(Self::Ascii),
            b'0' => GRAPHICS,
            b'A' => BRITISH,
            b'4' => DUTCH,
            b'C' | b'5' => FINNISH,
            b'R' => FRENCH,
            b'Q' => FRENCH_CANADIAN,
            b'K' => GERMAN,
            b'Y' => ITALIAN,
            b'E' | b'6' => NORWEGIAN,
            b'Z' => SPANISH,
            b'H' | b'7' => SWEDISH,
            b'=' => SWISS,
            _ => return None,
        }))
    }

    pub(crate) fn map(self, ch: char) -> char {
        let Self::Mapped(pairs) = self else { return ch };
        let mut chars = pairs.chars();
        while let (Some(from), Some(to)) = (chars.next(), chars.next()) {
            if from == ch {
                return to;
            }
        }
        ch
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_set_is_pairs_from_ascii() {
        let mut sets = 0;
        for byte in 0..=255 {
            let Some(Charset::Mapped(pairs)) = Charset::designated(byte) else {
                continue;
            };
            sets += 1;
            assert_eq!(pairs.chars().count() % 2, 0, "{byte}");
            assert!(pairs.chars().step_by(2).all(|c| c.is_ascii()), "{byte}");
        }
        assert_eq!(sets, 15);
        assert_eq!(Charset::designated(b'0').unwrap().map('q'), '─');
        assert_eq!(Charset::Ascii.map('q'), 'q');
    }
}
