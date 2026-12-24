// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Single wall-clock deadline wrapper for Unix socket I/O.
//!
//! `set_read_timeout` bounds a single `read(2)`. A peer that drips one byte at
//! a time resets a per-read timeout indefinitely. [`DeadlineStream`] gives each
//! read and write only the time remaining until one shared deadline.

#[cfg(unix)]
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::time::{Duration, Instant};

/// A Unix stream whose reads and writes share one wall-clock deadline.
#[cfg(unix)]
pub struct DeadlineStream {
    stream: UnixStream,
    deadline: Instant,
}

#[cfg(unix)]
impl DeadlineStream {
    pub fn new(stream: UnixStream, deadline: Instant) -> Self {
        Self { stream, deadline }
    }

    fn remaining(&self) -> io::Result<Duration> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(expired());
        }
        Ok(left)
    }
}

#[cfg(unix)]
fn expired() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "the exchange ran past its deadline",
    )
}

/// macOS reports an expired socket timeout as `EAGAIN` (`WouldBlock`), Linux
/// as `TimedOut`; both mean the deadline passed.
#[cfg(unix)]
fn timed_out(error: io::Error) -> io::Error {
    if error.kind() == io::ErrorKind::WouldBlock {
        expired()
    } else {
        error
    }
}

/// macOS refuses `SO_RCVTIMEO`/`SO_SNDTIMEO` with `EINVAL` (`InvalidInput`) on
/// a socket the peer has already shut down (e.g. after writing a reply and
/// closing). On such a socket a read returns buffered bytes or EOF immediately.
#[cfg(unix)]
fn apply(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::InvalidInput => Ok(()),
        other => other,
    }
}

#[cfg(unix)]
impl Read for DeadlineStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.remaining()?;
        apply(self.stream.set_read_timeout(Some(left)))?;
        self.stream.read(buf).map_err(timed_out)
    }
}

#[cfg(unix)]
impl Write for DeadlineStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let left = self.remaining()?;
        apply(self.stream.set_write_timeout(Some(left)))?;
        self.stream.write(buf).map_err(timed_out)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}
