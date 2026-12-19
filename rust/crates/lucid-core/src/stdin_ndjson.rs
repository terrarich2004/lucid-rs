//! Bounded NDJSON stdin reader backed by `poll(2)` and an `eventfd(2)` shutdown signal.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;

/// Default per-line byte cap (1 MiB) before oversized lines are discarded.
pub const DEFAULT_MAX_LINE_BYTES: usize = 1024 * 1024;

/// Events produced by [`spawn_stdin_reader`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StdinEvent {
    /// A trimmed, non-empty line within `max_line_bytes`.
    Line(String),
    /// End-of-file or fatal read error on the watched file descriptor.
    Eof,
}

/// RAII guard that signals the reader thread to exit via `eventfd` and joins it on drop.
pub struct StdinReaderGuard {
    shutdown_efd: Arc<OwnedFd>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for StdinReaderGuard {
    fn drop(&mut self) {
        let val: u64 = 1;
        // SAFETY: `shutdown_efd` is a valid owned eventfd and `val` is an 8-byte integer.
        let _ = unsafe {
            libc::write(
                self.shutdown_efd.as_raw_fd(),
                (&raw const val).cast::<libc::c_void>(),
                std::mem::size_of::<u64>(),
            )
        };
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn open_shutdown_eventfd() -> io::Result<Arc<OwnedFd>> {
    // SAFETY: `eventfd(0, EFD_CLOEXEC | EFD_NONBLOCK)` returns a new fd or -1.
    let raw = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a newly created valid fd owned exclusively here.
    Ok(Arc::new(unsafe { OwnedFd::from_raw_fd(raw) }))
}

fn emit_trimmed_line(bytes: &[u8], on_event: &mut impl FnMut(StdinEvent)) {
    let line = String::from_utf8_lossy(bytes);
    let trimmed = line.trim();
    if !trimmed.is_empty() {
        on_event(StdinEvent::Line(trimmed.to_owned()));
    }
}

fn process_chunk(
    chunk: &[u8],
    pending: &mut Vec<u8>,
    skip_until_newline: &mut bool,
    max_line_bytes: usize,
    on_event: &mut impl FnMut(StdinEvent),
) {
    let mut slice = chunk;
    if *skip_until_newline {
        if let Some(pos) = slice.iter().position(|&b| b == b'\n') {
            *skip_until_newline = false;
            slice = &slice[pos + 1..];
        } else {
            return;
        }
    }

    let mut start = 0usize;
    while let Some(rel_pos) = slice[start..].iter().position(|&b| b == b'\n') {
        let seg = &slice[start..start + rel_pos];
        let total_len = pending.len().saturating_add(seg.len());
        if total_len > max_line_bytes {
            pending.clear();
        } else if pending.is_empty() {
            emit_trimmed_line(seg, on_event);
        } else {
            pending.extend_from_slice(seg);
            emit_trimmed_line(pending, on_event);
            pending.clear();
        }
        start += rel_pos + 1;
    }

    let tail = &slice[start..];
    if !tail.is_empty() {
        if pending.len().saturating_add(tail.len()) > max_line_bytes {
            pending.clear();
            *skip_until_newline = true;
        } else {
            pending.extend_from_slice(tail);
        }
    }
}

fn poll_stdin_fd(
    fd: libc::c_int,
    shutdown_efd: &OwnedFd,
    max_line_bytes: usize,
    mut on_event: impl FnMut(StdinEvent),
) {
    let mut pfds = [
        libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: shutdown_efd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let mut buf = [0u8; 4096];
    let mut pending = Vec::<u8>::new();
    let mut skip_until_newline = false;

    loop {
        pfds[0].revents = 0;
        pfds[1].revents = 0;
        // SAFETY: `pfds` points to 2 valid `pollfd` structs.
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
        if rc < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if (pfds[1].revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0
        {
            break;
        }
        if (pfds[0].revents & libc::POLLNVAL) != 0 {
            on_event(StdinEvent::Eof);
            break;
        }
        if (pfds[0].revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP)) != 0 {
            // SAFETY: `buf` is valid for `buf.len()` writable bytes.
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n == 0 {
                if !skip_until_newline && !pending.is_empty() && pending.len() <= max_line_bytes {
                    emit_trimmed_line(&pending, &mut on_event);
                }
                on_event(StdinEvent::Eof);
                break;
            }
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted
                    || err.kind() == io::ErrorKind::WouldBlock
                {
                    continue;
                }
                on_event(StdinEvent::Eof);
                break;
            }
            process_chunk(
                &buf[..n as usize],
                &mut pending,
                &mut skip_until_newline,
                max_line_bytes,
                &mut on_event,
            );
        }
    }
}

/// Spawn a named background thread reading newline-delimited lines from `fd`.
///
/// Any line exceeding `max_line_bytes` before `\n` is discarded (skipping until the next `\n`)
/// without unbounded buffering, after which subsequent valid lines are delivered normally.
/// Dropping the returned [`StdinReaderGuard`] signals the thread via `eventfd` and joins it.
#[must_use]
pub fn spawn_stdin_reader(
    name: &str,
    fd: libc::c_int,
    max_line_bytes: usize,
    on_event: impl FnMut(StdinEvent) + Send + 'static,
) -> Option<StdinReaderGuard> {
    let shutdown_efd = open_shutdown_eventfd().ok()?;
    let efd_clone = Arc::clone(&shutdown_efd);
    let handle = std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            poll_stdin_fd(fd, &efd_clone, max_line_bytes, on_event);
        })
        .ok()?;
    Some(StdinReaderGuard {
        shutdown_efd,
        handle: Some(handle),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn make_pipe() -> (libc::c_int, libc::c_int) {
        let mut fds = [-1i32; 2];
        // SAFETY: `fds` is a valid 2-element stack buffer.
        assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
        (fds[0], fds[1])
    }

    fn write_all_fd(fd: libc::c_int, mut data: &[u8]) {
        while !data.is_empty() {
            // SAFETY: `fd` is an open pipe write end and `data` is a valid slice.
            let n = unsafe { libc::write(fd, data.as_ptr().cast(), data.len()) };
            assert!(n > 0, "pipe write failed: {}", io::Error::last_os_error());
            data = &data[n as usize..];
        }
    }

    #[test]
    fn drops_oversized_line_and_resumes_valid_ndjson() {
        let (rfd, wfd) = make_pipe();
        let (tx, rx) = mpsc::channel();
        let cap = 1024;
        let _guard = spawn_stdin_reader("test-ndjson", rfd, cap, move |ev| {
            let _ = tx.send(ev);
        })
        .expect("spawn reader");

        write_all_fd(wfd, b"{\"seq\":1}\n");
        let oversized = vec![b'x'; cap + 5000];
        write_all_fd(wfd, &oversized);
        write_all_fd(wfd, b"\n{\"seq\":2}\n   \n{\"seq\":3}");
        // SAFETY: `wfd` is closed once to trigger EOF.
        unsafe { libc::close(wfd) };

        let mut events = Vec::new();
        while let Ok(ev) = rx.recv_timeout(Duration::from_secs(2)) {
            let done = ev == StdinEvent::Eof;
            events.push(ev);
            if done {
                break;
            }
        }
        // SAFETY: `rfd` is closed after reader thread reports EOF.
        drop(_guard);
        unsafe { libc::close(rfd) };

        assert_eq!(
            events,
            vec![
                StdinEvent::Line("{\"seq\":1}".to_owned()),
                StdinEvent::Line("{\"seq\":2}".to_owned()),
                StdinEvent::Line("{\"seq\":3}".to_owned()),
                StdinEvent::Eof,
            ]
        );
    }

    #[test]
    fn guard_drop_terminates_cleanly_without_eof() {
        let (rfd, wfd) = make_pipe();
        let (tx, rx) = mpsc::channel();
        let guard = spawn_stdin_reader("test-drop", rfd, DEFAULT_MAX_LINE_BYTES, move |ev| {
            let _ = tx.send(ev);
        })
        .expect("spawn reader");

        write_all_fd(wfd, b"{\"ping\":true}\n");
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            StdinEvent::Line("{\"ping\":true}".to_owned())
        );

        // Drop guard while write end is still open (no EOF sent).
        drop(guard);
        // SAFETY: Close both fds after reader thread has joined.
        unsafe {
            libc::close(wfd);
            libc::close(rfd);
        }
    }

    #[test]
    fn eof_after_oversized_unterminated_line_drops_partial_and_emits_eof() {
        let (rfd, wfd) = make_pipe();
        let (tx, rx) = mpsc::channel();
        let _guard = spawn_stdin_reader("test-oversized-eof", rfd, 64, move |ev| {
            let _ = tx.send(ev);
        })
        .expect("spawn reader");

        write_all_fd(wfd, &[b'a'; 128]);
        // SAFETY: `wfd` is closed once to trigger EOF.
        unsafe { libc::close(wfd) };

        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            StdinEvent::Eof
        );
        drop(_guard);
        // SAFETY: `rfd` is closed after reader thread exits.
        unsafe { libc::close(rfd) };
    }
}
