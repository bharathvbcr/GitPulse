//! Bounded writes to inherited process streams. A host may stop reading a
//! pipe without closing it; moving the write off the caller is necessary even
//! when every I/O error is handled. There is at most one worker per stream,
//! with no replacement worker or retry after an uncertain partial write.

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

const QUEUED_WRITES: usize = 64;

struct Request {
    bytes: Vec<u8>,
    reply: mpsc::SyncSender<io::Result<()>>,
}

pub struct BoundedOutput {
    sender: mpsc::SyncSender<Request>,
    disabled: Arc<AtomicBool>,
    max_bytes: usize,
    timeout: Duration,
}

impl BoundedOutput {
    pub fn new(
        mut writer: impl Write + Send + 'static,
        name: &str,
        max_bytes: usize,
        timeout: Duration,
    ) -> io::Result<Self> {
        if max_bytes == 0 || timeout.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "empty output budget",
            ));
        }
        let (sender, receiver) = mpsc::sync_channel::<Request>(QUEUED_WRITES);
        let disabled = Arc::new(AtomicBool::new(false));
        let stopped = disabled.clone();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        // One worker per stream: another stream's worker finishing cleanly
        // must not clear this one's stopped record.
        crate::supervisor::spawn_one_of_many(name, "output writer", move || {
            let _ = ready_tx.send(());
            while let Ok(request) = receiver.recv() {
                if stopped.load(Ordering::Acquire) {
                    break;
                }
                let result = writer
                    .write_all(&request.bytes)
                    .and_then(|()| writer.flush());
                let failed = result.is_err();
                if failed {
                    stopped.store(true, Ordering::Release);
                }
                let _ = request.reply.send(result);
                if failed {
                    break;
                }
            }
        })?;
        // The write deadline is I/O time, not thread-start time. Windows CI
        // panic probes were emptying stderr because the first 100 ms write
        // timed out before this worker was scheduled, then disabled the sink.
        ready_rx.recv_timeout(Duration::from_secs(5)).map_err(|_| {
            io::Error::new(io::ErrorKind::TimedOut, "output worker failed to start")
        })?;
        Ok(Self {
            sender,
            disabled,
            max_bytes,
            timeout,
        })
    }

    /// Success means the complete record was written and flushed. A timeout
    /// means delivery is uncertain, never that the record was not written.
    /// No logger lock is held by the worker, and dropping this handle never
    /// joins a worker blocked in host-owned I/O.
    pub fn write(&self, bytes: &[u8]) -> io::Result<()> {
        let started = Instant::now();
        if bytes.len() > self.max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "output record exceeded its byte bound",
            ));
        }
        if self.disabled.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "output is disabled",
            ));
        }
        let (reply, receipt) = mpsc::sync_channel(1);
        let result = match self.sender.try_send(Request {
            bytes: bytes.to_vec(),
            reply,
        }) {
            Ok(()) => match receipt.recv_timeout(self.timeout.saturating_sub(started.elapsed())) {
                Ok(result) => result,
                Err(mpsc::RecvTimeoutError::Timeout) => Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "output deadline exceeded; delivery is uncertain",
                )),
                Err(mpsc::RecvTimeoutError::Disconnected) => Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "output worker stopped",
                )),
            },
            Err(mpsc::TrySendError::Full(_)) => Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "output queue is full",
            )),
            Err(mpsc::TrySendError::Disconnected(_)) => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "output worker stopped",
            )),
        };
        if result.is_err() {
            self.disabled.store(true, Ordering::Release);
        }
        result
    }
}

/// RAII guard that enables `O_NONBLOCK` on a Unix file descriptor and restores
/// its original status flags on drop so inherited descriptors (such as a parent
/// terminal) are never left non-blocking.
#[cfg(unix)]
pub(crate) struct NonBlockingGuard {
    fd: std::os::fd::RawFd,
    restore_flags: Option<libc::c_int>,
}

#[cfg(unix)]
impl NonBlockingGuard {
    pub(crate) fn enter(fd: std::os::fd::RawFd) -> io::Result<Self> {
        // SAFETY: `F_GETFL` reads the descriptor's status flags without mutating state.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        if (flags & libc::O_NONBLOCK) != 0 {
            return Ok(Self {
                fd,
                restore_flags: None,
            });
        }
        // SAFETY: `F_SETFL` sets `O_NONBLOCK` on an open descriptor; `Drop` restores `flags`.
        if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            fd,
            restore_flags: Some(flags),
        })
    }
}

#[cfg(unix)]
impl Drop for NonBlockingGuard {
    fn drop(&mut self) {
        if let Some(flags) = self.restore_flags {
            // SAFETY: best-effort restoration of the descriptor's original status flags.
            let _ = unsafe { libc::fcntl(self.fd, libc::F_SETFL, flags) };
        }
    }
}

/// Converts a positive remaining duration into a `poll(2)` millisecond timeout,
/// rounding sub-millisecond remainders up to 1 ms so `poll` waits instead of
/// busy-spinning.
#[cfg(unix)]
pub(crate) fn poll_timeout_ms(remaining: Duration) -> libc::c_int {
    let millis = remaining.as_millis();
    if millis == 0 {
        return 1;
    }
    millis.min(libc::c_int::MAX as u128) as libc::c_int
}

/// Writes `bytes` to a Unix file descriptor using `O_NONBLOCK` and `poll(2)`,
/// bounded by `max_bytes` and `timeout`, without spawning a worker thread.
///
/// Restores the descriptor's original status flags before returning so a parent
/// terminal or shared pipe is never left non-blocking.
#[cfg(unix)]
pub fn write_fd_bounded(
    fd: std::os::fd::RawFd,
    bytes: &[u8],
    max_bytes: usize,
    timeout: Duration,
) -> io::Result<()> {
    if max_bytes == 0 || timeout.is_zero() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "empty output budget",
        ));
    }
    if bytes.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "output record exceeded its byte bound",
        ));
    }
    if bytes.is_empty() {
        return Ok(());
    }

    let _guard = NonBlockingGuard::enter(fd)?;
    let deadline = Instant::now() + timeout;
    let mut remaining = bytes;

    while !remaining.is_empty() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "output deadline exceeded; delivery is uncertain",
            ));
        }

        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: `pfd` is a valid stack-allocated `pollfd` for one descriptor.
        let rc = unsafe { libc::poll(&mut pfd, 1, poll_timeout_ms(left)) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if rc == 0 {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "output deadline exceeded; delivery is uncertain",
            ));
        }
        if (pfd.revents & libc::POLLNVAL) != 0 {
            return Err(io::Error::from_raw_os_error(libc::EBADF));
        }

        // SAFETY: `remaining` is a live byte slice and `fd` is open.
        let wrote = unsafe { libc::write(fd, remaining.as_ptr().cast(), remaining.len()) };
        if wrote > 0 {
            remaining = &remaining[wrote as usize..];
            continue;
        }
        if wrote == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "failed to write whole buffer",
            ));
        }
        let err = io::Error::last_os_error();
        if matches!(
            err.kind(),
            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
        ) {
            continue;
        }
        return Err(err);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::BoundedOutput;
    use std::io::{self, Write};
    use std::sync::{mpsc, Arc, Mutex};
    use std::time::{Duration, Instant};

    struct PartialWriter(Arc<Mutex<Vec<u8>>>);
    impl Write for PartialWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let count = bytes.len().min(3);
            self.0.lock().unwrap().extend_from_slice(&bytes[..count]);
            Ok(count)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn acknowledges_complete_records_and_refuses_oversized_records_before_writing() {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let output = BoundedOutput::new(
            PartialWriter(bytes.clone()),
            "output-test",
            16,
            Duration::from_secs(1),
        )
        .unwrap();
        output.write(b"first record\n").unwrap();
        assert_eq!(*bytes.lock().unwrap(), b"first record\n");
        assert_eq!(
            output.write(&[0; 17]).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        output.write(b"next\n").unwrap();
        assert_eq!(*bytes.lock().unwrap(), b"first record\nnext\n");
    }

    #[test]
    fn new_does_not_return_until_the_worker_is_receiving() {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let started = Instant::now();
        let output = BoundedOutput::new(
            PartialWriter(bytes.clone()),
            "output-ready-test",
            16,
            Duration::from_millis(50),
        )
        .unwrap();
        output.write(b"ready\n").unwrap();
        assert_eq!(*bytes.lock().unwrap(), b"ready\n");
        assert!(started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(2)));
    }

    #[cfg(unix)]
    #[test]
    fn a_closed_pipe_disables_the_sink_without_retrying() {
        use std::fs::File;
        use std::os::fd::FromRawFd;
        // The read end must be gone everywhere, not only here: a child another
        // test spawns between `pipe` and the drop would inherit it (it is not
        // close-on-exec) and keep the pipe writable. The lock keeps every
        // spawn out of that window.
        let writer = crate::procguard::with_inheritance_lock(|| {
            let mut descriptors = [-1; 2];
            // SAFETY: pipe initializes two owned descriptors on success.
            assert_eq!(unsafe { libc::pipe(descriptors.as_mut_ptr()) }, 0);
            let reader = unsafe { File::from_raw_fd(descriptors[0]) };
            drop(reader);
            unsafe { File::from_raw_fd(descriptors[1]) }
        });
        let output =
            BoundedOutput::new(writer, "closed-pipe-test", 16, Duration::from_secs(1)).unwrap();
        assert_eq!(
            output.write(b"gone\n").unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        assert_eq!(
            output.write(b"never retry").unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
    }

    struct StalledWriter(mpsc::Receiver<()>, Arc<Mutex<Vec<u8>>>);
    impl Write for StalledWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.recv().unwrap();
            self.1.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_stalled_write_times_out_once_and_never_retries_or_spawns_a_replacement() {
        let (release, blocked) = mpsc::channel();
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let output = BoundedOutput::new(
            StalledWriter(blocked, bytes.clone()),
            "stalled-output-test",
            16,
            Duration::from_millis(50),
        )
        .unwrap();
        let started = Instant::now();
        assert_eq!(
            output.write(b"uncertain").unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        for _ in 0..1000 {
            assert_eq!(
                output.write(b"never retry").unwrap_err().kind(),
                io::ErrorKind::BrokenPipe
            );
        }
        assert!(started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(1)));
        release.send(()).unwrap();
        drop(output);
        // A detached worker is deliberately not joined by Drop. The release
        // above lets this test's worker finish without leaking a live thread.
    }

    struct PanickingWriter;
    impl Write for PanickingWriter {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            panic!("injected output writer panic");
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A panic in the writer thread used to vanish with the thread; it is now
    /// a stopped subsystem in Diagnostics, and the caller still gets an error.
    /// The flake: every stream has its own writer thread but they share one
    /// subsystem name, so another stream's writer finishing cleanly cleared the
    /// `stopped` record a panicked writer had just made, and Diagnostics stopped
    /// listing a dead writer.
    #[test]
    fn another_writer_finishing_cleanly_does_not_clear_a_stopped_writer() {
        struct SignalsDrop(mpsc::Sender<()>);
        impl Write for SignalsDrop {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        impl Drop for SignalsDrop {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let stopped = || {
            crate::supervisor::degraded()
                .iter()
                .any(|d| d.subsystem == "output writer" && d.stopped)
        };
        let panicked = BoundedOutput::new(
            PanickingWriter,
            "supervisor-test-output-panics",
            1024,
            Duration::from_millis(500),
        )
        .unwrap();
        assert!(panicked.write(b"x").is_err());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !stopped() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(stopped(), "the panicked writer was never recorded");

        let (gone, worker_gone) = mpsc::channel();
        let clean = BoundedOutput::new(
            SignalsDrop(gone),
            "supervisor-test-output-clean",
            1024,
            Duration::from_millis(500),
        )
        .unwrap();
        clean.write(b"fine\n").unwrap();
        drop(clean);
        worker_gone
            .recv_timeout(Duration::from_secs(5))
            .expect("the clean writer's worker did not finish");
        // The worker records its exit just after it drops the writer.
        std::thread::sleep(Duration::from_millis(150));
        assert!(
            stopped(),
            "a clean writer's exit cleared another writer's stopped record"
        );
    }

    #[test]
    fn a_panicking_writer_is_recorded_as_a_stopped_subsystem() {
        let output = BoundedOutput::new(
            PanickingWriter,
            "supervisor-test-output",
            1024,
            Duration::from_millis(500),
        )
        .unwrap();
        assert!(output.write(b"x").is_err());
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline
            && !crate::supervisor::degraded()
                .iter()
                .any(|d| d.subsystem == "output writer" && d.stopped)
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(crate::supervisor::degraded()
            .iter()
            .any(|d| d.subsystem == "output writer"
                && d.stopped
                && d.reason.contains("injected output writer panic")));
    }

    #[cfg(unix)]
    #[test]
    fn write_fd_bounded_delivers_payload_and_restores_blocking_flag() {
        use super::write_fd_bounded;
        use std::fs::File;
        use std::io::Read;
        use std::os::fd::{AsRawFd, FromRawFd};

        let (mut reader, writer) = crate::procguard::with_inheritance_lock(|| {
            let mut fds = [-1; 2];
            // SAFETY: pipe initializes two owned descriptors on success.
            assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
            unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) }
        });

        let flags_before = unsafe { libc::fcntl(writer.as_raw_fd(), libc::F_GETFL) };
        assert_eq!(flags_before & libc::O_NONBLOCK, 0);

        write_fd_bounded(
            writer.as_raw_fd(),
            b"hello hook\n",
            64,
            Duration::from_secs(1),
        )
        .unwrap();

        let flags_after = unsafe { libc::fcntl(writer.as_raw_fd(), libc::F_GETFL) };
        assert_eq!(
            flags_after & libc::O_NONBLOCK,
            0,
            "write_fd_bounded must restore original blocking flag"
        );

        assert_eq!(
            write_fd_bounded(writer.as_raw_fd(), &[0u8; 65], 64, Duration::from_secs(1))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );

        drop(writer);
        let mut buf = Vec::new();
        reader.read_to_end(&mut buf).unwrap();
        assert_eq!(buf, b"hello hook\n");
    }

    #[cfg(unix)]
    #[test]
    fn write_fd_bounded_times_out_on_undrained_pipe_and_restores_flags() {
        use super::write_fd_bounded;
        use std::fs::File;
        use std::os::fd::{AsRawFd, FromRawFd};

        let (_reader, writer) = crate::procguard::with_inheritance_lock(|| {
            let mut fds = [-1; 2];
            // SAFETY: pipe initializes two owned descriptors on success.
            assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
            unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) }
        });

        // Payload larger than any OS pipe buffer (typically 64 KiB on Linux, 16-64 KiB on macOS).
        let big = vec![b'x'; 512 * 1024];
        let started = Instant::now();
        let err = write_fd_bounded(
            writer.as_raw_fd(),
            &big,
            1024 * 1024,
            Duration::from_millis(60),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(1)));

        let flags_after = unsafe { libc::fcntl(writer.as_raw_fd(), libc::F_GETFL) };
        assert_eq!(
            flags_after & libc::O_NONBLOCK,
            0,
            "write_fd_bounded must restore original blocking flag after timeout"
        );
    }

    #[cfg(unix)]
    #[test]
    fn write_fd_bounded_reports_broken_pipe_on_closed_reader() {
        use super::write_fd_bounded;
        use std::fs::File;
        use std::os::fd::{AsRawFd, FromRawFd};

        let writer = crate::procguard::with_inheritance_lock(|| {
            let mut fds = [-1; 2];
            // SAFETY: pipe initializes two owned descriptors on success.
            assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
            let reader = unsafe { File::from_raw_fd(fds[0]) };
            drop(reader);
            unsafe { File::from_raw_fd(fds[1]) }
        });

        let err = write_fd_bounded(writer.as_raw_fd(), b"gone\n", 64, Duration::from_secs(1))
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    }
}
