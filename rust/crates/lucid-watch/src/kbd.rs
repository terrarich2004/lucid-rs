//! Sysfs keyboard backlight hardware event watcher (`kbd-backlight-watch`).

use lucid_core::{die_with_parent, open_term_signalfd_owned};
use std::ffi::CString;
use std::io::{self, ErrorKind, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;

fn read_level(path: &Path) -> Option<i64> {
    let text = std::fs::read_to_string(path).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        Some(0)
    } else {
        trimmed.parse::<i64>().ok()
    }
}

fn arm(fd: libc::c_int) -> Result<Option<i64>, io::Error> {
    // SAFETY: `lseek` on a valid open sysfs fd with offset 0.
    let seek_rc = unsafe { libc::lseek(fd, 0, libc::SEEK_SET) };
    if seek_rc < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buf = [0u8; 64];
    // SAFETY: `buf` is a valid mutable buffer of 64 bytes.
    let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
    if n < 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ENODATA) {
            return Ok(None);
        }
        return Err(err);
    }
    if n == 0 {
        return Err(io::Error::new(ErrorKind::UnexpectedEof, "sysfs EOF"));
    }
    let text = String::from_utf8_lossy(&buf[..n as usize]);
    Ok(text.trim().parse::<i64>().ok())
}

fn should_exit_poll_revents(revents: libc::c_short) -> bool {
    (revents & (libc::POLLNVAL | libc::POLLHUP)) != 0
        || ((revents & libc::POLLERR) != 0 && (revents & libc::POLLPRI) == 0)
}

/// Entrypoint for `lucid-rs kbd-backlight-watch <device_dir>`.
pub fn run_kbd_backlight_watch(device_dir: &str) -> i32 {
    die_with_parent();
    let base = Path::new(device_dir);
    let brightness = base.join("brightness");
    let hw_changed = base.join("brightness_hw_changed");

    let Some(mut level) = read_level(&brightness) else {
        return 1;
    };

    let stdout = io::stdout();
    {
        let mut handle = stdout.lock();
        if let Err(err) = writeln!(handle, "{level}").and_then(|()| handle.flush())
            && err.kind() == ErrorKind::BrokenPipe
        {
            return 0;
        }
    }

    let Ok(c_path) = CString::new(hw_changed.to_string_lossy().as_bytes()) else {
        return 0;
    };
    // SAFETY: `c_path` is a valid NUL-terminated C string.
    let raw_fd = unsafe { libc::open(c_path.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
    if raw_fd < 0 {
        return 0;
    }
    // SAFETY: `raw_fd` is a newly opened valid fd owned exclusively here.
    let fd_owner = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    let fd = fd_owner.as_raw_fd();

    if arm(fd).is_err() {
        return 1;
    }
    let sig_fd = open_term_signalfd_owned();
    let sig_raw = sig_fd.as_ref().map_or(-1, AsRawFd::as_raw_fd);
    let mut pfds = [
        libc::pollfd {
            fd,
            events: libc::POLLPRI | libc::POLLERR,
            revents: 0,
        },
        libc::pollfd {
            fd: sig_raw,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let nfds = if sig_raw >= 0 { 2 } else { 1 };

    loop {
        pfds[0].revents = 0;
        pfds[1].revents = 0;
        // SAFETY: `pfds` points to `nfds` valid `pollfd` structs.
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, -1) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == ErrorKind::Interrupted {
                continue;
            }
            return 1;
        }
        if sig_raw >= 0
            && (pfds[1].revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP | libc::POLLNVAL))
                != 0
        {
            return 0;
        }
        if rc == 0 {
            continue;
        }
        if should_exit_poll_revents(pfds[0].revents) {
            return 1;
        }
        let Ok(armed) = arm(fd) else {
            return 1;
        };
        let current = armed.or_else(|| read_level(&brightness));
        if let Some(cur) = current
            && cur != level
        {
            level = cur;
            let mut handle = stdout.lock();
            if let Err(err) = writeln!(handle, "{level}").and_then(|()| handle.flush())
                && err.kind() == ErrorKind::BrokenPipe
            {
                return 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn arm_returns_err_on_eof_and_parses_level() {
        let tmp = std::env::temp_dir().join(format!("lucid-kbd-test-{}", std::process::id()));
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)
            .unwrap();
        // Empty file -> lseek(0) + read() returns 0 (EOF) -> Err(UnexpectedEof).
        assert!(arm(f.as_raw_fd()).is_err());

        f.write_all(b"2\n").unwrap();
        assert_eq!(arm(f.as_raw_fd()).unwrap(), Some(2));
        drop(f);
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn poll_revents_distinguishes_sysfs_notify_from_removal() {
        assert!(!should_exit_poll_revents(libc::POLLPRI | libc::POLLERR));
        assert!(should_exit_poll_revents(libc::POLLNVAL));
        assert!(should_exit_poll_revents(libc::POLLHUP));
        assert!(should_exit_poll_revents(libc::POLLERR));
    }
}
