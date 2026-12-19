//! Native netlink udev USB device monitor (`usb-watch`).
//!
//! Replaces `stdbuf -oL udevadm monitor --udev --subsystem-match=usb/usb_device`.
//! Arms `PR_SET_PDEATHSIG(SIGTERM)` at startup and emits lines matching
//! `/UDEV\s+\[[\d.]+\]\s+(\w+)\s+(\S+)/` for `ToastEvents.qml`.

use std::io::{self, ErrorKind, Write};
use std::mem;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tokio::runtime::Builder;
use tokio::signal::unix::{SignalKind, signal};

const UDEV_MONITOR_UDEV_GROUP: u32 = 2;
const LIBUDEV_MAGIC_BE: [u8; 4] = [0xfe, 0xed, 0xca, 0xfe];

fn parse_udev_packet(buf: &[u8]) -> Option<(&str, &str)> {
    if buf.len() < 40 {
        return None;
    }
    if &buf[0..8] != b"libudev\0" || buf[8..12] != LIBUDEV_MAGIC_BE {
        return None;
    }
    let prop_off = u32::from_ne_bytes(buf[16..20].try_into().ok()?) as usize;
    let prop_len = u32::from_ne_bytes(buf[20..24].try_into().ok()?) as usize;
    if prop_off < 24 || prop_off > buf.len() || prop_len > buf.len() - prop_off {
        return None;
    }

    let props_bytes = &buf[prop_off..prop_off + prop_len];
    let mut action = "";
    let mut devpath = "";
    let mut subsystem = "";
    let mut devtype = "";
    for raw_field in props_bytes.split(|&b| b == 0) {
        if raw_field.is_empty() {
            continue;
        }
        let Ok(field) = std::str::from_utf8(raw_field) else {
            continue;
        };
        let Some((k, v)) = field.split_once('=') else {
            continue;
        };
        match k {
            "ACTION" => action = v,
            "DEVPATH" => devpath = v,
            "SUBSYSTEM" => subsystem = v,
            "DEVTYPE" => devtype = v,
            _ => {}
        }
    }
    if subsystem == "usb" && devtype == "usb_device" && !action.is_empty() && !devpath.is_empty() {
        Some((action, devpath))
    } else {
        None
    }
}

fn open_udev_netlink() -> io::Result<OwnedFd> {
    // SAFETY: Standard Linux `socket(AF_NETLINK, SOCK_DGRAM | SOCK_CLOEXEC | SOCK_NONBLOCK, NETLINK_KOBJECT_UEVENT)`.
    let raw_fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_DGRAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            libc::NETLINK_KOBJECT_UEVENT,
        )
    };
    if raw_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw_fd` is a newly created valid socket descriptor owned exclusively here.
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

    let rcvbuf: libc::c_int = 1024 * 1024;
    // SAFETY: `fd` is a valid socket and `rcvbuf` is a stack `c_int`.
    let rc_force = unsafe {
        libc::setsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVBUFFORCE,
            (&raw const rcvbuf).cast::<libc::c_void>(),
            mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if rc_force < 0 {
        // SAFETY: `fd` is a valid socket and `rcvbuf` is a stack `c_int`.
        let rc_buf = unsafe {
            libc::setsockopt(
                fd.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVBUF,
                (&raw const rcvbuf).cast::<libc::c_void>(),
                mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if rc_buf < 0 {
            eprintln!(
                "usb-watch: setsockopt(SO_RCVBUF) failed: {}",
                io::Error::last_os_error()
            );
        }
    }

    // SAFETY: Zero-initialized `sockaddr_nl` with `nl_family = AF_NETLINK` and `nl_groups = 2`.
    let mut addr: libc::sockaddr_nl = unsafe { mem::zeroed() };
    addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    addr.nl_pid = 0;
    addr.nl_groups = UDEV_MONITOR_UDEV_GROUP;

    // SAFETY: `fd` is a valid netlink socket and `addr` has exact `sizeof(sockaddr_nl)`.
    let rc = unsafe {
        libc::bind(
            fd.as_raw_fd(),
            (&raw const addr).cast::<libc::sockaddr>(),
            mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

fn emit_udev_usb(action: &str, devpath: &str, secs: f64) -> io::Result<()> {
    let stdout = io::stdout();
    let mut lock = stdout.lock();
    writeln!(lock, "UDEV  [{secs:.6}] {action:<8} {devpath} (usb)")?;
    lock.flush()
}

/// Entrypoint for `lucid-rs usb-watch`.
pub fn run_usb_watch() -> i32 {
    lucid_core::die_with_parent();

    let Ok(rt) = Builder::new_current_thread().enable_all().build() else {
        return 1;
    };

    rt.block_on(async {
        let Ok(fd) = open_udev_netlink() else {
            return 1;
        };
        // SAFETY: `fd` is an exclusively owned valid netlink socket and outlives the `AsyncFd` wrapper.
        let Ok(async_fd) = (unsafe { AsyncFd::register_with_interest(fd, Interest::READABLE) })
        else {
            return 1;
        };
        let Ok(mut sigterm) = signal(SignalKind::terminate()) else {
            return 1;
        };
        let Ok(mut sigint) = signal(SignalKind::interrupt()) else {
            return 1;
        };
        let mut sigterm_open = true;
        let mut sigint_open = true;

        let start = std::time::Instant::now();
        let mut buf = vec![0u8; 16 * 1024];

        loop {
            tokio::select! {
                res = sigterm.recv(), if sigterm_open => {
                    match res {
                        Some(()) => return 0,
                        None => sigterm_open = false,
                    }
                }
                res = sigint.recv(), if sigint_open => {
                    match res {
                        Some(()) => return 0,
                        None => sigint_open = false,
                    }
                }
                guard_res = async_fd.readable() => {
                    let Ok(mut guard) = guard_res else { return 1; };
                    let mut enobufs_streak = 0u8;
                    loop {
                        // SAFETY: `async_fd` owns a valid socket fd and `buf` is valid for `buf.len()` writable bytes.
                        let n = unsafe {
                            libc::recv(
                                async_fd.get_ref().as_raw_fd(),
                                buf.as_mut_ptr().cast::<libc::c_void>(),
                                buf.len(),
                                0,
                            )
                        };
                        if n < 0 {
                            let err = io::Error::last_os_error();
                            if err.kind() == ErrorKind::WouldBlock {
                                guard.clear_ready();
                                break;
                            }
                            if err.kind() == ErrorKind::Interrupted {
                                continue;
                            }
                            if err.raw_os_error() == Some(libc::ENOBUFS) {
                                enobufs_streak = enobufs_streak.saturating_add(1);
                                if enobufs_streak == 1 {
                                    eprintln!("usb-watch: netlink buffer overrun (ENOBUFS), continuing");
                                }
                                if enobufs_streak >= 8 {
                                    guard.clear_ready();
                                    break;
                                }
                                continue;
                            }
                            return 1;
                        }
                        enobufs_streak = 0;
                        if n == 0 {
                            guard.clear_ready();
                            break;
                        }
                        let pkt = &buf[..(n as usize)];
                        if let Some((action, devpath)) = parse_udev_packet(pkt)
                            && let Err(e) = emit_udev_usb(action, devpath, start.elapsed().as_secs_f64())
                        {
                            return if e.kind() == ErrorKind::BrokenPipe { 0 } else { 1 };
                        }
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_fake_udev_pkt(props: &[&str]) -> Vec<u8> {
        let mut body = Vec::new();
        for p in props {
            body.extend_from_slice(p.as_bytes());
            body.push(0);
        }
        let mut pkt = vec![0u8; 40 + body.len()];
        pkt[0..8].copy_from_slice(b"libudev\0");
        pkt[8..12].copy_from_slice(&LIBUDEV_MAGIC_BE);
        pkt[12..16].copy_from_slice(&40u32.to_ne_bytes());
        pkt[16..20].copy_from_slice(&40u32.to_ne_bytes());
        pkt[20..24].copy_from_slice(&(body.len() as u32).to_ne_bytes());
        pkt[40..].copy_from_slice(&body);
        pkt
    }

    #[test]
    fn parses_usb_device_only() {
        let usb_pkt = build_fake_udev_pkt(&[
            "ACTION=add",
            "DEVPATH=/devices/pci0000:00/3-1",
            "SUBSYSTEM=usb",
            "DEVTYPE=usb_device",
        ]);
        assert_eq!(
            parse_udev_packet(&usb_pkt),
            Some(("add", "/devices/pci0000:00/3-1"))
        );

        let iface_pkt = build_fake_udev_pkt(&[
            "ACTION=add",
            "DEVPATH=/devices/pci0000:00/3-1:1.0",
            "SUBSYSTEM=usb",
            "DEVTYPE=usb_interface",
        ]);
        assert_eq!(parse_udev_packet(&iface_pkt), None);
    }
}
