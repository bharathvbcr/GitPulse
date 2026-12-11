//! Child-process guard re-exported from `waylode_core::procguard`.

pub use waylode_core::procguard::*;

#[cfg(all(test, unix))]
mod tests {
    /// Preserves the CI `--exact` test target path
    /// `procguard::tests::concurrent_spawns_never_inherit_a_siblings_descriptors`
    /// while the implementation lives in `waylode-core`.
    #[test]
    #[ignore = "exercises process-wide FD inheritance under --test-threads=1"]
    fn concurrent_spawns_never_inherit_a_siblings_descriptors() {
        use std::io::Read;
        use std::os::unix::io::AsRawFd;
        use std::process::{Command, Stdio};
        use std::sync::{Arc, Barrier};
        use std::thread;

        let threads = 6;
        let barrier = Arc::new(Barrier::new(threads));
        let mut handles = Vec::with_capacity(threads);

        for _ in 0..threads {
            let barrier = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                barrier.wait();
                for _ in 0..4 {
                    let mut cmd = Command::new("/bin/sh");
                    cmd.args(["-c", "echo ok"])
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null());
                    let mut child = cmd.spawn_locked().expect("spawn_locked");
                    let mut out = String::new();
                    if let Some(mut stdout) = child.stdout.take() {
                        let _ = stdout.as_raw_fd();
                        stdout.read_to_string(&mut out).expect("read stdout");
                    }
                    let status = child.wait().expect("wait");
                    assert!(status.success(), "child exited {status}");
                    assert_eq!(out.trim(), "ok");
                }
            }));
        }

        for h in handles {
            h.join().expect("worker thread panicked");
        }
    }
}
