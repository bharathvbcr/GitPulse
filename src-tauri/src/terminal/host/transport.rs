//! Cross-platform transport and safe filesystem helpers for `waylode-ptyd`.
//!
//! On Unix, every operation delegates directly to private `0600` Unix domain
//! sockets (`crate::local_socket`) and `O_NOFOLLOW` / `getuid()` file checks,
//! preserving existing macOS and Linux behavior verbatim.
//!
//! On Windows, the host listens on and connects to hardened per-user Named
//! Pipes (`super::windows_pipe::native`) and enforces symlink/reparse-point
//! rejection and `FILE_TYPE_DISK` verification on receipts, transcripts, and
//! host log files.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::Duration;

#[cfg(unix)]
use std::os::unix::io::AsRawFd;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};

#[cfg(windows)]
use super::windows_pipe::native::{
    connect_named_pipe_overlapped, endpoint_for_dir, WinPipeListener, WinPipeStream, WinWake,
};

/// Socket send buffer asked for on Unix: a few output messages, so a burst
/// does not make the reader wait on the app's read loop for each one.
#[cfg(unix)]
const SEND_BUFFER_BYTES: libc::c_int = 1024 * 1024;

/// What [`HostListener::wait_or_woken`] found ready.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Ready {
    pub listener: bool,
    pub woken: bool,
}

/// Cross-platform wake primitive for the accept loop.
pub(crate) struct HostWake {
    #[cfg(unix)]
    inner: crate::local_socket::Wake,
    #[cfg(windows)]
    inner: WinWake,
}

impl HostWake {
    pub(crate) fn new() -> Result<Self, String> {
        #[cfg(unix)]
        {
            Ok(Self {
                inner: crate::local_socket::Wake::new().map_err(|e| e.to_string())?,
            })
        }
        #[cfg(windows)]
        {
            Ok(Self {
                inner: WinWake::new().map_err(|e| e.to_string())?,
            })
        }
    }

    pub(crate) fn notify(&self) {
        self.inner.notify();
    }

    pub(crate) fn drain(&self) {
        self.inner.drain();
    }
}

/// Cross-platform bidirectional byte stream between `waylode` and `waylode-ptyd`.
pub(crate) struct HostStream {
    #[cfg(unix)]
    inner: UnixStream,
    #[cfg(windows)]
    inner: WinPipeStream,
}

impl HostStream {
    #[cfg(unix)]
    pub(crate) fn from_unix(inner: UnixStream) -> Self {
        Self { inner }
    }

    pub(crate) fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            inner: self.inner.try_clone()?,
        })
    }

    pub(crate) fn set_read_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
        self.inner.set_read_timeout(dur)
    }

    pub(crate) fn set_write_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
        self.inner.set_write_timeout(dur)
    }

    pub(crate) fn shutdown(&self) {
        #[cfg(unix)]
        {
            let _ = self.inner.shutdown(std::net::Shutdown::Both);
        }
        #[cfg(windows)]
        {
            self.inner.shutdown();
        }
    }

    pub(crate) fn peer_hung_up_silently(&self) -> bool {
        #[cfg(unix)]
        {
            crate::local_socket::peer_hung_up_silently(&self.inner)
        }
        #[cfg(windows)]
        {
            self.inner.peer_hung_up_silently()
        }
    }

    /// Configures a freshly accepted connection for the host server.
    pub(crate) fn prepare_for_host(&self, write_deadline: Duration) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.inner.set_nonblocking(false)?;
            self.inner.set_write_timeout(Some(write_deadline))?;
            // SAFETY: a valid descriptor, a correctly sized int option.
            let rc = unsafe {
                libc::setsockopt(
                    self.inner.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_SNDBUF,
                    (&SEND_BUFFER_BYTES as *const libc::c_int).cast(),
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                )
            };
            if rc != 0 {
                log::debug!(
                    target: "terminal_host",
                    "the send buffer was left at its default: {}",
                    io::Error::last_os_error()
                );
            }
            Ok(())
        }
        #[cfg(windows)]
        {
            self.inner.set_write_timeout(Some(write_deadline))
        }
    }

    /// Verifies that the connected peer belongs to the same user.
    ///
    /// On Unix this checks `getpeereid` / `SO_PEERCRED` against `getuid()`.
    /// On Windows the Named Pipe DACL (`D:(A;;GA;;;SID|OW)(A;;GA;;;SY)S:(ML;;NW;;;ME)`)
    /// enforces same-user + Medium-integrity access in the kernel at `CreateFileW` time.
    pub(crate) fn verify_same_user(&self) -> bool {
        #[cfg(unix)]
        {
            // SAFETY: `getuid` reads this process's real user id and cannot fail.
            let own = unsafe { libc::getuid() };
            crate::local_socket::peer_uid(&self.inner) == Some(own)
        }
        #[cfg(windows)]
        {
            true
        }
    }
}

impl Read for HostStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Read for &HostStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (&self.inner).read(buf)
    }
}

impl Write for HostStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl Write for &HostStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (&self.inner).write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        (&self.inner).flush()
    }
}

/// Cross-platform listener for `waylode-ptyd`.
pub(crate) struct HostListener {
    #[cfg(unix)]
    inner: UnixListener,
    #[cfg(windows)]
    inner: WinPipeListener,
}

impl HostListener {
    /// Binds the private endpoint for `protocol` in `dir`.
    pub(crate) fn bind(dir: &Path, protocol: u32) -> Result<Self, String> {
        #[cfg(unix)]
        {
            let socket = dir.join(super::socket_name(protocol));
            let inner = crate::local_socket::bind_private(&socket, "terminal host socket")?;
            Ok(Self { inner })
        }
        #[cfg(windows)]
        {
            let endpoint = endpoint_for_dir(dir, protocol)?;
            let inner = WinPipeListener::bind(&endpoint)?;
            log::info!(
                target: "terminal_host",
                "bound Windows Named Pipe {}",
                endpoint.address_display()
            );
            Ok(Self { inner })
        }
    }

    pub(crate) fn wait_or_woken(&mut self, wake: &HostWake, timeout: Option<Duration>) -> Ready {
        #[cfg(unix)]
        {
            let r = crate::local_socket::wait_readable_or_woken_within(
                self.inner.as_raw_fd(),
                wake.inner.reader_fd(),
                timeout,
            );
            Ready {
                listener: r.listener,
                woken: r.woken,
            }
        }
        #[cfg(windows)]
        {
            let (listener, woken) = self.inner.wait_or_woken(&wake.inner, timeout);
            Ready { listener, woken }
        }
    }

    pub(crate) fn accept(&mut self) -> io::Result<HostStream> {
        #[cfg(unix)]
        {
            let (stream, _) = crate::procguard::with_inheritance_lock(|| self.inner.accept())?;
            Ok(HostStream { inner: stream })
        }
        #[cfg(windows)]
        {
            let stream = self.inner.accept()?;
            Ok(HostStream { inner: stream })
        }
    }

    /// Removes the socket file on Unix after the listener is dropped; no-op on
    /// Windows where the kernel reclaims the Named Pipe when all handles close.
    pub(crate) fn cleanup(dir: &Path, protocol: u32) {
        #[cfg(unix)]
        {
            let socket = dir.join(super::socket_name(protocol));
            let _ = std::fs::remove_file(&socket);
        }
        #[cfg(windows)]
        {
            let _ = (dir, protocol);
        }
    }

    #[cfg(test)]
    pub(crate) fn is_bound(dir: &Path, protocol: u32) -> bool {
        #[cfg(unix)]
        {
            dir.join(super::socket_name(protocol)).exists()
        }
        #[cfg(windows)]
        {
            endpoint_for_dir(dir, protocol)
                .map(|ep| super::windows_pipe::native::pipe_exists(&ep))
                .unwrap_or(false)
        }
    }
}

/// Connects to the `waylode-ptyd` host serving `protocol` in `dir`.
pub(crate) fn connect(dir: &Path, protocol: u32) -> io::Result<HostStream> {
    #[cfg(unix)]
    {
        let socket = dir.join(super::socket_name(protocol));
        let stream = UnixStream::connect(&socket)?;
        Ok(HostStream { inner: stream })
    }
    #[cfg(windows)]
    {
        let endpoint = endpoint_for_dir(dir, protocol)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let stream = connect_named_pipe_overlapped(&endpoint)?;
        Ok(HostStream { inner: stream })
    }
}

/// Creates `dir` (and missing ancestors) and verifies no component is a
/// symlink or (on Windows) a reparse point. On Unix, also sets mode `0700`.
pub(crate) fn private_dir(dir: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        crate::local_socket::private_dir(dir)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

        for ancestor in dir.ancestors() {
            if ancestor.try_exists().map_err(|e| e.to_string())? {
                crate::storage::hygiene::tree::no_symlinks(ancestor)?;
                break;
            }
        }
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        crate::storage::hygiene::tree::no_symlinks(dir)?;
        let meta = std::fs::symlink_metadata(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        if !meta.file_type().is_dir()
            || meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        {
            return Err(format!(
                "{} is not a private directory (reparse point or non-directory refused)",
                dir.display()
            ));
        }
        Ok(())
    }
}

/// Checks before opening on Windows that an existing path is neither a symlink
/// nor a reparse point nor a non-regular file.
#[cfg(windows)]
fn reject_windows_reparse_before_open(path: &Path) -> Result<(), String> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink()
                || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            {
                return Err(format!(
                    "{}: it is a symbolic link or reparse point, which the host never follows",
                    path.display()
                ));
            }
            if !meta.file_type().is_file() {
                return Err(format!("{} is not a regular file", path.display()));
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Verifies that an already-opened [`File`] is a regular file owned by this
/// user (on Unix) and a real disk file without reparse points (on Windows).
pub(crate) fn verify_regular_file(
    file: &File,
    path: &Path,
    enforce_mode_600: bool,
) -> Result<std::fs::Metadata, String> {
    let meta = file
        .metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        // SAFETY: `getuid` reads this process's real user id and cannot fail.
        if !meta.is_file() || meta.uid() != unsafe { libc::getuid() } {
            return Err(format!("{} is not a file this host owns", path.display()));
        }
        if enforce_mode_600 && (meta.permissions().mode() & 0o777 != 0o600) {
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
    }
    #[cfg(windows)]
    {
        let _ = enforce_mode_600;
        use std::os::windows::fs::MetadataExt;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileType, FILE_ATTRIBUTE_REPARSE_POINT, FILE_TYPE_DISK,
        };

        if !meta.is_file() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(format!(
                "{} is not a regular file this host owns",
                path.display()
            ));
        }
        // SAFETY: `file.as_raw_handle()` is a live handle owned by `file`.
        let file_type = unsafe { GetFileType(file.as_raw_handle() as _) };
        if file_type != FILE_TYPE_DISK {
            return Err(format!(
                "{} is not a regular disk file this host owns",
                path.display()
            ));
        }
    }
    Ok(meta)
}

/// Opens a private file for append+create (receipts, transcript segments).
pub(crate) fn open_private_append(path: &Path, enforce_mode_600: bool) -> Result<File, String> {
    #[cfg(windows)]
    reject_windows_reparse_before_open(path)?;

    let mut options = OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    verify_regular_file(&file, path, enforce_mode_600)?;
    Ok(file)
}

/// Opens a private file for write+create+truncate (small metadata/notes/logs).
pub(crate) fn open_private_truncate(path: &Path) -> Result<File, String> {
    #[cfg(windows)]
    reject_windows_reparse_before_open(path)?;

    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    verify_regular_file(&file, path, false)?;
    Ok(file)
}

/// Opens an existing private file for reading, returning `Ok(None)` when absent.
pub(crate) fn open_private_read(path: &Path) -> Result<Option<(File, std::fs::Metadata)>, String> {
    #[cfg(windows)]
    {
        if !path.exists() && std::fs::symlink_metadata(path).is_err() {
            return Ok(None);
        }
        reject_windows_reparse_before_open(path)?;
    }

    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            #[cfg(unix)]
            let why = if error.raw_os_error() == Some(libc::ELOOP) {
                "it is a symbolic link, which the host never follows".to_owned()
            } else {
                error.to_string()
            };
            #[cfg(not(unix))]
            let why = error.to_string();
            return Err(format!("{}: {why}", path.display()));
        }
    };
    let meta = verify_regular_file(&file, path, false)?;
    Ok(Some((file, meta)))
}

/// Returns a stable `(volume/device, file_id/inode)` identity pair for an
/// already-open regular file handle.
pub(crate) fn file_identity(file: &File) -> io::Result<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata()?;
        Ok((meta.dev(), meta.ino()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::HANDLE;
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        };
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &mut info) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let index = ((info.nFileIndexHigh as u64) << 32) | (info.nFileIndexLow as u64);
        Ok((info.dwVolumeSerialNumber as u64, index))
    }
}

/// Returns the `(volume/device, file_id/inode)` identity of `path` if it
/// exists, or `Ok(None)` when `path` does not exist.
pub(crate) fn path_identity(path: &Path) -> io::Result<Option<(u64, u64)>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match std::fs::symlink_metadata(path) {
            Ok(meta) => Ok(Some((meta.dev(), meta.ino()))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
    #[cfg(windows)]
    {
        match open_private_read(path) {
            Ok(Some((file, _))) => file_identity(&file).map(Some),
            Ok(None) => Ok(None),
            Err(reason) => Err(io::Error::other(reason)),
        }
    }
}

/// Positional exact read, matching `std::os::unix::fs::FileExt::read_exact_at`
/// across both Unix and Windows.
pub(crate) fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.read_exact_at(buf, offset)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut remaining = buf;
        let mut pos = offset;
        while !remaining.is_empty() {
            let n = file.seek_read(remaining, pos)?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "failed to fill whole buffer",
                ));
            }
            remaining = &mut remaining[n..];
            pos += n as u64;
        }
        Ok(())
    }
}
