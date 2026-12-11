//! Detach escape sequence detector for interactive terminal attachment.
//!
//! Default escape prefix is `Ctrl-]` (`0x1d`):
//! - `Ctrl-]` followed by `d`, `D`, or `.` triggers a clean detach.
//! - `Ctrl-]` followed by `Ctrl-]` forwards a single literal `0x1d`.
//! - `Ctrl-]` followed by any other byte forwards both `0x1d` and that byte.

/// Default detach prefix byte (`Ctrl-]`, ASCII GS `0x1d`).
pub const DEFAULT_DETACH_PREFIX: u8 = 0x1d;

/// Result of feeding a chunk of stdin bytes into [`DetachDetector`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetachFeedResult {
    /// Bytes that should be forwarded to the remote PTY.
    pub forward: Vec<u8>,
    /// True if the detach sequence was completed during this chunk.
    pub detached: bool,
}

/// Stateful byte-stream detector for the interactive detach escape sequence.
#[derive(Debug, Clone)]
pub struct DetachDetector {
    prefix: u8,
    pending_prefix: bool,
}

impl Default for DetachDetector {
    fn default() -> Self {
        Self::new(DEFAULT_DETACH_PREFIX)
    }
}

impl DetachDetector {
    /// Creates a new detector using `prefix` as the escape prefix byte.
    pub const fn new(prefix: u8) -> Self {
        Self {
            prefix,
            pending_prefix: false,
        }
    }

    /// Feeds raw input bytes and returns the bytes to forward plus whether
    /// the user triggered detach.
    pub fn feed(&mut self, input: &[u8]) -> DetachFeedResult {
        let mut forward = Vec::with_capacity(input.len());
        for &byte in input {
            if self.pending_prefix {
                self.pending_prefix = false;
                if matches!(byte, b'd' | b'D' | b'.') {
                    return DetachFeedResult {
                        forward,
                        detached: true,
                    };
                } else if byte == self.prefix {
                    forward.push(self.prefix);
                } else {
                    forward.push(self.prefix);
                    forward.push(byte);
                }
            } else if byte == self.prefix {
                self.pending_prefix = true;
            } else {
                forward.push(byte);
            }
        }
        DetachFeedResult {
            forward,
            detached: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_ctrl_bracket_d_and_dot_across_chunk_boundaries() {
        let mut det = DetachDetector::default();
        let r1 = det.feed(b"ls -la\n");
        assert!(!r1.detached);
        assert_eq!(r1.forward, b"ls -la\n");

        // Split prefix and 'd' across two reads.
        let r2 = det.feed(&[DEFAULT_DETACH_PREFIX]);
        assert!(!r2.detached);
        assert!(r2.forward.is_empty());

        let r3 = det.feed(b"d");
        assert!(r3.detached);
        assert!(r3.forward.is_empty());

        // Double prefix forwards one literal prefix byte.
        let mut det2 = DetachDetector::default();
        let r4 = det2.feed(&[DEFAULT_DETACH_PREFIX, DEFAULT_DETACH_PREFIX, b'x']);
        assert!(!r4.detached);
        assert_eq!(r4.forward, vec![DEFAULT_DETACH_PREFIX, b'x']);

        // Prefix + unrelated byte forwards both.
        let r5 = det2.feed(&[DEFAULT_DETACH_PREFIX, b'z']);
        assert!(!r5.detached);
        assert_eq!(r5.forward, vec![DEFAULT_DETACH_PREFIX, b'z']);

        // Prefix + '.' detaches too.
        let r6 = det2.feed(&[b'a', DEFAULT_DETACH_PREFIX, b'.']);
        assert!(r6.detached);
        assert_eq!(r6.forward, b"a");
    }
}
