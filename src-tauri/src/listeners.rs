// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Who owns the TCP listener behind a loopback connection.
//!
//! The neutral owner of the socket-table scan: `ai::http` asks it before it
//! sends a prompt to a local model server, and `terminal::port_probe` reuses
//! its macOS descriptor reader for the dev-server port list. It lives at the
//! top level, not under `terminal`, because the AI client must never reach the
//! terminal module (`scripts/terminal-isolation-contract.test.ts`).

/// Maximum open file/socket descriptors inspected per process.
/// Dev servers (Vite, Next.js, Cargo) routinely hold hundreds of watch FDs or
/// IPC sockets alongside their HTTP listener, so 256 truncated before reaching
/// high-numbered listening sockets.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) const MAX_FDS_PER_PID: usize = 4_096;

/// Who owns the TCP listener behind a loopback connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListenerOwner {
    /// A listening socket of this uid's own processes (pid when known).
    Ours(Option<u32>),
    /// The listener belongs to another account; the uid is known on Linux,
    /// where `/proc/net/tcp` records it.
    NotOurs { uid: Option<u32> },
    /// The socket tables could not be read, or showed no listener on the port.
    Unknown,
    /// This platform cannot inspect socket owners (Windows): nothing was checked.
    Unchecked,
}

/// True when a listener bound to `bound` receives a connection to `target`:
/// the same address, a wildcard of its family, or a dual-stack `::` taking an
/// IPv4 target (also through its IPv4-mapped spelling).
#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn covers(bound: std::net::IpAddr, target: std::net::IpAddr) -> bool {
    use std::net::IpAddr::{V4, V6};
    match (bound, target) {
        (V4(b), V4(t)) => b == t || b.is_unspecified(),
        (V6(b), V6(t)) => b == t || b.is_unspecified(),
        (V6(b), V4(t)) => b.is_unspecified() || b.to_ipv4_mapped() == Some(t),
        (V4(_), V6(_)) => false,
    }
}

/// Who owns the TCP listener that a connection to `ip:port` reaches. Callers
/// ask after connecting, so the port is known to be accepting.
pub fn listener_owner(ip: std::net::IpAddr, port: u16) -> ListenerOwner {
    #[cfg(target_os = "macos")]
    {
        macos::listener_owner(ip, port)
    }
    #[cfg(target_os = "linux")]
    {
        linux::listener_owner(ip, port)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (ip, port);
        ListenerOwner::Unchecked
    }
}

/// `/proc/net/tcp` prints each 32-bit word of the address in host byte order.
#[cfg(any(target_os = "linux", test))]
fn parse_ip(hex: &str) -> Option<std::net::IpAddr> {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    if !hex.is_ascii() {
        return None;
    }
    let word = |i: usize| -> Option<[u8; 4]> {
        Some(
            u32::from_str_radix(hex.get(i * 8..i * 8 + 8)?, 16)
                .ok()?
                .to_ne_bytes(),
        )
    };
    match hex.len() {
        8 => Some(IpAddr::V4(Ipv4Addr::from(word(0)?))),
        32 => {
            let mut octets = [0u8; 16];
            for i in 0..4 {
                octets[i * 4..i * 4 + 4].copy_from_slice(&word(i)?);
            }
            Some(IpAddr::V6(Ipv6Addr::from(octets)))
        }
        _ => None,
    }
}

/// Whether the client end of a loopback connection to `server` belongs to this
/// account, or to root, which can read anything here anyway (and carries a
/// Windows browser's connections into WSL). `None` where that cannot be told.
pub(crate) fn client_is_ours(client: std::net::SocketAddr, server: u16) -> Option<bool> {
    #[cfg(target_os = "linux")]
    {
        let tcp = std::fs::read_to_string("/proc/self/net/tcp").ok()?;
        // Not there when IPv6 is off, and then no socket is an IPv6 one.
        let tcp6 = std::fs::read_to_string("/proc/self/net/tcp6").unwrap_or_default();
        // SAFETY: `geteuid` takes no arguments and touches no memory.
        let euid = unsafe { libc::geteuid() };
        let uid = client_uid(&tcp, &tcp6, client, server);
        Some(uid.is_some_and(|uid| uid == euid || uid == 0))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (client, server);
        None
    }
}

/// The uid that holds the socket bound to `client` and connected to port
/// `server`. An IPv6 socket can make an IPv4 connection, and is in the second
/// table under its IPv4-mapped address.
#[cfg(any(target_os = "linux", test))]
fn client_uid(tcp: &str, tcp6: &str, client: std::net::SocketAddr, server: u16) -> Option<u32> {
    let address = |text: &str| {
        let (ip, port) = text.split_once(':')?;
        Some((parse_ip(ip)?, u16::from_str_radix(port, 16).ok()?))
    };
    tcp.lines().chain(tcp6.lines()).find_map(|line| {
        let cols: Vec<&str> = line.split_whitespace().collect();
        let (ip, port) = address(cols.get(1)?)?;
        let (_, remote) = address(cols.get(2)?)?;
        let uid = cols.get(7)?.parse().ok()?;
        (ip.to_canonical() == client.ip() && port == client.port() && remote == server)
            .then_some(uid)
    })
}

/// Decides ownership from the text of `/proc/net/tcp` and `/proc/net/tcp6`,
/// whose rows carry the owning uid. A connection reaches the most specific
/// listener, so exact-address rows decide when there are any and wildcard rows
/// otherwise; every deciding row must belong to `euid`.
#[cfg(any(target_os = "linux", test))]
fn owner_from_proc_net(
    tcp: &str,
    tcp6: &str,
    target: std::net::IpAddr,
    port: u16,
    euid: u32,
) -> ListenerOwner {
    use std::net::IpAddr;

    let mut exact: Vec<u32> = Vec::new();
    let mut wildcard: Vec<u32> = Vec::new();
    for line in tcp.lines().chain(tcp6.lines()) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        // Header and short rows fall out here; state 0A is TCP_LISTEN.
        if cols.len() < 8 || !cols[3].eq_ignore_ascii_case("0a") {
            continue;
        }
        let Some((hex_ip, hex_port)) = cols[1].split_once(':') else {
            continue;
        };
        let (Some(bound), Ok(lport), Ok(uid)) = (
            parse_ip(hex_ip),
            u16::from_str_radix(hex_port, 16),
            cols[7].parse::<u32>(),
        ) else {
            continue;
        };
        if lport != port || !covers(bound, target) {
            continue;
        }
        let is_exact = bound == target
            || matches!((bound, target), (IpAddr::V6(b), IpAddr::V4(t)) if b.to_ipv4_mapped() == Some(t));
        let bucket = if is_exact { &mut exact } else { &mut wildcard };
        bucket.push(uid);
    }
    let deciding = if exact.is_empty() { wildcard } else { exact };
    match deciding.iter().find(|uid| **uid != euid) {
        Some(uid) => ListenerOwner::NotOurs { uid: Some(*uid) },
        None if deciding.is_empty() => ListenerOwner::Unknown,
        None => ListenerOwner::Ours(None),
    }
}

#[cfg(target_os = "macos")]
pub(crate) mod macos {
    use super::ListenerOwner;
    use super::MAX_FDS_PER_PID;
    use std::mem::{size_of, MaybeUninit};
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    const MAX_SCANNED_PROCESSES: usize = 16_384;
    const PROC_PIDLISTFDS: i32 = 1;
    const PROC_PIDT_SHORTBSDINFO: i32 = 13;
    const PROC_PIDFDSOCKETINFO: i32 = 3;
    const PROX_FDTYPE_SOCKET: u32 = 2;
    const SOCKINFO_TCP: i32 = 2;
    const TSI_S_LISTEN: i32 = 1;
    const INI_IPV4: u8 = 0x1;
    const INI_IPV6: u8 = 0x2;
    const SOCK_MAXADDRLEN: usize = 255;

    /// `struct proc_fdinfo` from `<sys/proc_info.h>`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct ProcFdInfo {
        proc_fd: i32,
        proc_fdtype: u32,
    }

    /// `struct proc_bsdshortinfo` from `<sys/proc_info.h>`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(crate) struct ProcBsdShortInfo {
        pub(crate) pbsi_pid: u32,
        pub(crate) pbsi_ppid: u32,
        pub(crate) pbsi_pgid: u32,
        pub(crate) pbsi_status: u32,
        pub(crate) pbsi_comm: [libc::c_char; 16],
        pub(crate) pbsi_flags: u32,
        pub(crate) pbsi_uid: libc::uid_t,
        pub(crate) pbsi_gid: libc::gid_t,
        pub(crate) pbsi_ruid: libc::uid_t,
        pub(crate) pbsi_rgid: libc::gid_t,
        pub(crate) pbsi_svuid: libc::uid_t,
        pub(crate) pbsi_svgid: libc::gid_t,
        pub(crate) pbsi_rfu: u32,
    }

    /// `struct proc_fileinfo` from `<sys/proc_info.h>`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct ProcFileInfo {
        fi_openflags: u32,
        fi_status: u32,
        fi_offset: i64,
        fi_type: i32,
        fi_guardflags: u32,
    }

    /// `struct sockbuf_info` from `<sys/proc_info.h>`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SockbufInfo {
        sbi_cc: u32,
        sbi_hiwat: u32,
        sbi_mbcnt: u32,
        sbi_mbmax: u32,
        sbi_lowat: u32,
        sbi_flags: i16,
        sbi_timeo: i16,
    }

    /// `struct in4in6_addr` from `<sys/proc_info.h>`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct In4In6Addr {
        i46a_pad32: [u32; 3],
        i46a_addr4: libc::in_addr,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    union InAddrUnion {
        ina_46: In4In6Addr,
        ina_6: libc::in6_addr,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct In4Tos {
        in4_tos: u8,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct In6SockOpts {
        in6_hlim: u8,
        in6_cksum: i32,
        in6_ifindex: u16,
        in6_hops: i16,
    }

    /// `struct in_sockinfo` from `<sys/proc_info.h>`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(crate) struct InSockInfo {
        insi_fport: i32,
        insi_lport: i32,
        insi_gencnt: u64,
        insi_flags: u32,
        insi_flow: u32,
        insi_vflag: u8,
        insi_ip_ttl: u8,
        rfu_1: u32,
        insi_faddr: InAddrUnion,
        insi_laddr: InAddrUnion,
        insi_v4: In4Tos,
        insi_v6: In6SockOpts,
    }

    /// `struct tcp_sockinfo` from `<sys/proc_info.h>`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct TcpSockInfo {
        tcpsi_ini: InSockInfo,
        tcpsi_state: i32,
        tcpsi_timer: [i32; 4],
        tcpsi_mss: i32,
        tcpsi_flags: u32,
        rfu_1: u32,
        tcpsi_tp: u64,
    }

    /// `struct un_sockinfo` from `<sys/proc_info.h>` (largest union arm of `soi_proto`).
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct UnSockInfo {
        unsi_conn_so: u64,
        unsi_conn_pcb: u64,
        unsi_addr: [u8; SOCK_MAXADDRLEN],
        unsi_caddr: [u8; SOCK_MAXADDRLEN],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    union SoiProtoUnion {
        pri_in: InSockInfo,
        pri_tcp: TcpSockInfo,
        pri_un: UnSockInfo,
    }

    /// `struct socket_info` from `<sys/proc_info.h>`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SocketInfo {
        soi_stat: libc::vinfo_stat,
        soi_so: u64,
        soi_pcb: u64,
        soi_type: i32,
        soi_protocol: i32,
        soi_family: i32,
        soi_options: i16,
        soi_linger: i16,
        soi_state: i16,
        soi_qlen: i16,
        soi_incqlen: i16,
        soi_qlimit: i16,
        soi_timeo: i16,
        soi_error: u16,
        soi_oobmark: u32,
        soi_rcv: SockbufInfo,
        soi_snd: SockbufInfo,
        soi_kind: i32,
        rfu_1: u32,
        soi_proto: SoiProtoUnion,
    }

    /// `struct socket_fdinfo` from `<sys/proc_info.h>`.
    /// Guarded at runtime by checking `written == size_of::<SocketFdInfo>()`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SocketFdInfo {
        pfi: ProcFileInfo,
        psi: SocketInfo,
    }

    pub(crate) fn list_all_pids() -> Option<Vec<i32>> {
        // SAFETY: passing null buffer queries current PID count.
        let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        let count = usize::try_from(count).ok()?;
        if count == 0 || count > MAX_SCANNED_PROCESSES {
            return None;
        }
        let mut pids = vec![0i32; count + 64];
        let bytes = i32::try_from(pids.len() * size_of::<i32>()).ok()?;
        // SAFETY: `bytes` is the exact byte length of `pids`.
        let written = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
        let written = usize::try_from(written).ok()?;
        if written >= pids.len() {
            return None;
        }
        pids.truncate(written);
        Some(pids)
    }

    pub(crate) fn short_bsdinfo(pid: i32) -> Option<ProcBsdShortInfo> {
        let size = size_of::<ProcBsdShortInfo>();
        let len = i32::try_from(size).ok()?;
        let mut info = MaybeUninit::<ProcBsdShortInfo>::zeroed();
        // SAFETY: buffer matches `ProcBsdShortInfo` and is read only when filled completely.
        let written = unsafe {
            libc::proc_pidinfo(
                pid,
                PROC_PIDT_SHORTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                len,
            )
        };
        if usize::try_from(written).ok() != Some(size) {
            return None;
        }
        // SAFETY: kernel reported filling every byte of `ProcBsdShortInfo`.
        Some(unsafe { info.assume_init() })
    }

    /// Every address a listening socket is bound to: a dual-stack wildcard
    /// carries both the IPv4 and IPv6 flags.
    pub(crate) fn bound_addrs(ini: &InSockInfo) -> Vec<IpAddr> {
        let mut addrs = Vec::new();
        if (ini.insi_vflag & INI_IPV4) != 0 {
            // SAFETY: `INI_IPV4` selects the IPv4 `ina_46` union arm.
            let raw = unsafe { ini.insi_laddr.ina_46 }.i46a_addr4.s_addr;
            addrs.push(IpAddr::V4(Ipv4Addr::from(u32::from_be(raw))));
        }
        if (ini.insi_vflag & INI_IPV6) != 0 {
            // SAFETY: `INI_IPV6` selects the IPv6 `ina_6` union arm.
            let octets = unsafe { ini.insi_laddr.ina_6 }.s6_addr;
            addrs.push(IpAddr::V6(Ipv6Addr::from(octets)));
        }
        addrs
    }

    /// Who owns the listener a connection to `ip:port` reached. An unprivileged
    /// process can read only the descriptors of processes of its own uid, so a
    /// port that accepted a connection and is not a listening socket of one of
    /// our own processes belongs to another account (or to root).
    pub(super) fn listener_owner(ip: IpAddr, port: u16) -> ListenerOwner {
        let Some(pids) = list_all_pids() else {
            return ListenerOwner::Unknown;
        };
        // SAFETY: `geteuid` takes no arguments and touches no memory.
        let euid = unsafe { libc::geteuid() };
        for pid in pids {
            if pid <= 0 || short_bsdinfo(pid).is_none_or(|info| info.pbsi_uid != euid) {
                continue;
            }
            let mut found = false;
            for_each_listener(pid, &mut |ini, lport| {
                found |= lport == port && bound_addrs(ini).iter().any(|b| super::covers(*b, ip));
            });
            if found {
                return ListenerOwner::Ours(u32::try_from(pid).ok());
            }
        }
        ListenerOwner::NotOurs { uid: None }
    }

    /// Calls `visit` with each TCP socket in `LISTEN` state that `pid` holds.
    pub(crate) fn for_each_listener(pid: i32, visit: &mut dyn FnMut(&InSockInfo, u16)) {
        // Query needed byte size for open file descriptors.
        // SAFETY: null buffer queries required byte count for `PROC_PIDLISTFDS`.
        let needed =
            unsafe { libc::proc_pidinfo(pid, PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
        let Ok(needed_usize) = usize::try_from(needed) else {
            return;
        };
        if needed_usize == 0 {
            return;
        }
        let fd_size = size_of::<ProcFdInfo>();
        let cap = (needed_usize / fd_size).saturating_add(32).min(8_192);
        let mut fds = vec![
            ProcFdInfo {
                proc_fd: 0,
                proc_fdtype: 0,
            };
            cap
        ];
        let Ok(buf_bytes) = i32::try_from(fds.len() * fd_size) else {
            return;
        };
        // SAFETY: `buf_bytes` equals `fds.len() * size_of::<ProcFdInfo>()`.
        let written = unsafe {
            libc::proc_pidinfo(pid, PROC_PIDLISTFDS, 0, fds.as_mut_ptr().cast(), buf_bytes)
        };
        let Ok(written_usize) = usize::try_from(written) else {
            return;
        };
        fds.truncate(written_usize / fd_size);

        let sock_size = size_of::<SocketFdInfo>();
        let Ok(sock_len) = i32::try_from(sock_size) else {
            return;
        };

        let mut inspected_sockets = 0usize;
        for entry in fds {
            if entry.proc_fdtype != PROX_FDTYPE_SOCKET {
                continue;
            }
            inspected_sockets += 1;
            if inspected_sockets > MAX_FDS_PER_PID {
                break;
            }
            let mut sock = MaybeUninit::<SocketFdInfo>::zeroed();
            // SAFETY: `sock` has size `sock_len` matching `SocketFdInfo`.
            let got = unsafe {
                libc::proc_pidfdinfo(
                    pid,
                    entry.proc_fd,
                    PROC_PIDFDSOCKETINFO,
                    sock.as_mut_ptr().cast(),
                    sock_len,
                )
            };
            if usize::try_from(got).ok() != Some(sock_size) {
                continue;
            }
            // SAFETY: zeroed and verified to have `sock_size` bytes written by the kernel.
            let sock = unsafe { sock.assume_init() };
            if sock.psi.soi_kind != SOCKINFO_TCP {
                continue;
            }
            // SAFETY: `soi_kind == SOCKINFO_TCP` selects `pri_tcp`.
            let tcp = unsafe { sock.psi.soi_proto.pri_tcp };
            if tcp.tcpsi_state != TSI_S_LISTEN {
                continue;
            }
            let port = u16::from_be((tcp.tcpsi_ini.insi_lport & 0xffff) as u16);
            if port == 0 {
                continue;
            }
            visit(&tcp.tcpsi_ini, port);
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::ListenerOwner;
    use std::fs;
    use std::net::IpAddr;

    pub(super) fn listener_owner(ip: IpAddr, port: u16) -> ListenerOwner {
        let (Ok(tcp), Ok(tcp6)) = (
            fs::read_to_string("/proc/self/net/tcp"),
            fs::read_to_string("/proc/self/net/tcp6"),
        ) else {
            return ListenerOwner::Unknown;
        };
        // SAFETY: `geteuid` takes no arguments and touches no memory.
        let euid = unsafe { libc::geteuid() };
        super::owner_from_proc_net(&tcp, &tcp6, ip, port, euid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    use std::net::TcpListener;

    #[test]
    fn a_listener_receives_connections_to_its_own_or_a_wildcard_address() {
        use covers;
        use std::net::IpAddr;
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert!(covers(ip("127.0.0.1"), ip("127.0.0.1")));
        assert!(covers(ip("0.0.0.0"), ip("127.0.0.1")));
        assert!(covers(ip("::"), ip("127.0.0.1")), "dual-stack wildcard");
        assert!(covers(ip("::ffff:127.0.0.1"), ip("127.0.0.1")));
        assert!(covers(ip("::1"), ip("::1")));
        assert!(covers(ip("::"), ip("::1")));
        assert!(!covers(ip("127.0.0.2"), ip("127.0.0.1")));
        assert!(!covers(ip("::1"), ip("127.0.0.1")));
        assert!(!covers(ip("127.0.0.1"), ip("::1")));
        assert!(!covers(ip("0.0.0.0"), ip("::1")));
    }

    /// Rows as the Linux kernel prints them (host-endian words, uid in column
    /// eight): 11434 is 2CAA, 8080 is 1F90, 9000 is 2328.
    #[cfg(target_endian = "little")]
    mod proc_net {
        use super::super::{owner_from_proc_net, ListenerOwner};
        use std::net::IpAddr;

        const HEAD: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n";
        fn tcp(rows: &[&str]) -> String {
            format!("{HEAD}{}", rows.join("\n"))
        }
        const OLLAMA_USER: &str = "   0: 0100007F:2CAA 00000000:0000 0A 00000000:00000000 00:00000000 00000000   110        0 5001 1 0";
        const WILD_8080_ROOT: &str = "   1: 00000000:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 5002 1 0";
        const NOT_LISTENING: &str = "   2: 0100007F:2328 0100007F:9999 01 00000000:00000000 00:00000000 00000000  1000        0 5003 1 0";
        const V6_LOOPBACK_9000: &str = "   0: 00000000000000000000000001000000:2328 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 5004 1 0";
        const V6_MAPPED_8080: &str = "   1: 0000000000000000FFFF00000100007F:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1001        0 5005 1 0";
        fn ip(s: &str) -> IpAddr {
            s.parse().unwrap()
        }

        #[test]
        fn another_users_listener_is_named_by_uid() {
            let t = tcp(&[OLLAMA_USER]);
            assert_eq!(
                owner_from_proc_net(&t, HEAD, ip("127.0.0.1"), 11434, 1000),
                ListenerOwner::NotOurs { uid: Some(110) }
            );
            assert_eq!(
                owner_from_proc_net(&t, HEAD, ip("127.0.0.1"), 11434, 110),
                ListenerOwner::Ours(None)
            );
        }

        #[test]
        fn the_most_specific_listener_decides_not_a_wildcard_beside_it() {
            // Our wildcard on 8080 must not vouch for root's exact bind.
            let ours_wild = "   3: 00000000:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 5006 1 0";
            let exact_root = "   4: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 5007 1 0";
            let t = tcp(&[ours_wild, exact_root]);
            assert_eq!(
                owner_from_proc_net(&t, HEAD, ip("127.0.0.1"), 8080, 1000),
                ListenerOwner::NotOurs { uid: Some(0) }
            );
            let t = tcp(&[WILD_8080_ROOT]);
            assert_eq!(
                owner_from_proc_net(&t, HEAD, ip("127.0.0.1"), 8080, 1000),
                ListenerOwner::NotOurs { uid: Some(0) }
            );
        }

        #[test]
        fn rows_that_are_not_listeners_on_that_port_do_not_decide() {
            let t = tcp(&[NOT_LISTENING, OLLAMA_USER]);
            assert_eq!(
                owner_from_proc_net(&t, HEAD, ip("127.0.0.1"), 9000, 1000),
                ListenerOwner::Unknown,
                "an established row is not a listener"
            );
            assert_eq!(
                owner_from_proc_net("", "", ip("127.0.0.1"), 9000, 1000),
                ListenerOwner::Unknown,
                "empty tables name nobody"
            );
            assert_eq!(
                owner_from_proc_net(&tcp(&["garbage row"]), HEAD, ip("127.0.0.1"), 9000, 1000),
                ListenerOwner::Unknown
            );
        }

        #[test]
        fn ipv6_listeners_are_read_including_the_ipv4_mapped_spelling() {
            let t6 = tcp(&[V6_LOOPBACK_9000, V6_MAPPED_8080]);
            assert_eq!(
                owner_from_proc_net(HEAD, &t6, ip("::1"), 9000, 1000),
                ListenerOwner::Ours(None)
            );
            assert_eq!(
                owner_from_proc_net(HEAD, &t6, ip("::1"), 9000, 7),
                ListenerOwner::NotOurs { uid: Some(1000) }
            );
            assert_eq!(
                owner_from_proc_net(HEAD, &t6, ip("127.0.0.1"), 8080, 1000),
                ListenerOwner::NotOurs { uid: Some(1001) }
            );
        }
    }

    #[test]
    #[cfg(target_endian = "little")]
    fn a_client_is_found_by_its_own_end_of_the_connection_in_either_family() {
        const HEAD: &str = "sl local_address rem_address st tx:rx tr:when retrnsmt uid timeout\n";
        let row = |local: &str, remote: &str, uid: u32| {
            format!("0: {local} {remote} 01 0:0 0:0 0 {uid} 0 1\n")
        };
        let client = "127.0.0.1:40000".parse().unwrap(); // 9C40, to port 8080: 1F90
        let mapped = "0000000000000000FFFF00000100007F";
        // The server's own end of the connection, and another connection.
        let others =
            row("0100007F:1F90", "0100007F:9C40", 7) + &row("0100007F:9C40", "0100007F:0050", 8);
        let v4 = format!(
            "{HEAD}{others}{}",
            row("0100007F:9C40", "0100007F:1F90", 1001)
        );
        assert_eq!(client_uid(&v4, "", client, 8080), Some(1001));
        let v6 = row(&format!("{mapped}:9C40"), &format!("{mapped}:1F90"), 1002);
        assert_eq!(client_uid(&others, &v6, client, 8080), Some(1002));
        assert_eq!(client_uid(&others, HEAD, client, 8080), None);
    }

    /// The real scan, on a listener this process bound.
    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn a_listener_this_process_bound_is_ours() {
        let v4 = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
        let p4 = v4.local_addr().unwrap().port();
        let owner = listener_owner("127.0.0.1".parse().unwrap(), p4);
        assert!(matches!(owner, ListenerOwner::Ours(_)), "{owner:?}");
        if let Ok(v6) = TcpListener::bind("[::1]:0") {
            let p6 = v6.local_addr().unwrap().port();
            let owner = listener_owner("::1".parse().unwrap(), p6);
            assert!(matches!(owner, ListenerOwner::Ours(_)), "{owner:?}");
        }
    }
}
