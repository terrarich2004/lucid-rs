//! Hyprland pinned windows geometry watcher (`pinned-windows`).

use lucid_core::{die_with_parent, open_term_signalfd_owned};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

const INTERVAL_MS: i32 = 120;
const SOCK2_MAX_PENDING: usize = 64 * 1024;

#[derive(Serialize)]
struct PinnedWindow {
    address: String,
    x: i64,
    y: i64,
    w: i64,
    h: i64,
    monitor: i64,
    fullscreen: bool,
    settled: bool,
}

fn hypr_dir() -> String {
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| {
        // SAFETY: `getuid()` takes no args and cannot fail.
        let uid = unsafe { libc::getuid() };
        format!("/run/user/{uid}")
    });
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").unwrap_or_default();
    format!("{runtime}/hypr/{sig}")
}

fn socket_path() -> String {
    format!("{}/.socket.sock", hypr_dir())
}

fn socket2_path() -> String {
    format!("{}/.socket2.sock", hypr_dir())
}

fn is_wake_event(line: &str) -> bool {
    let event = line.split(">>").next().unwrap_or("").trim();
    matches!(
        event,
        "pin" | "openwindow" | "closewindow" | "workspace" | "workspacev2"
    )
}

fn query_clients(sock_path: &str) -> Option<Value> {
    let mut stream = UnixStream::connect(sock_path).ok()?;
    let timeout = Some(Duration::from_secs(1));
    let _ = stream.set_read_timeout(timeout);
    let _ = stream.set_write_timeout(timeout);
    stream.write_all(b"j/clients").ok()?;
    let mut buf = Vec::with_capacity(16 * 1024);
    stream.read_to_end(&mut buf).ok()?;
    serde_json::from_slice(&buf).ok()
}

fn pair_i64(val: Option<&Value>) -> [i64; 2] {
    let Some(arr) = val.and_then(Value::as_array) else {
        return [0, 0];
    };
    let x = arr.first().and_then(Value::as_i64).unwrap_or(0);
    let y = arr.get(1).and_then(Value::as_i64).unwrap_or(0);
    [x, y]
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().is_some_and(|i| i != 0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
    }
}

/// Pure transform matching `osd-helpers-rs` (`filter_and_settle_clients`, gated via `rust-anything`).
pub fn format_pinned_clients(
    clients: &[Value],
    last_geo: &mut HashMap<String, [i64; 4]>,
    held: &mut HashMap<String, i64>,
) -> Option<String> {
    let mut out: Vec<PinnedWindow> = Vec::new();
    let mut geo: HashMap<String, [i64; 4]> = HashMap::new();
    let mut still: HashMap<String, i64> = HashMap::new();

    for c in clients {
        let Some(obj) = c.as_object() else {
            continue;
        };
        let pinned = truthy(obj.get("pinned"));
        let mapped_false = matches!(obj.get("mapped"), Some(Value::Bool(false)));
        let hidden = truthy(obj.get("hidden"));
        if !pinned || mapped_false || hidden {
            continue;
        }
        let raw_addr = obj
            .get("address")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let addr = raw_addr.strip_prefix("0x").unwrap_or(raw_addr).to_owned();
        let at = pair_i64(obj.get("at"));
        let size = pair_i64(obj.get("size"));
        let g = [at[0], at[1], size[0], size[1]];
        let count = if last_geo.get(&addr) == Some(&g) {
            held.get(&addr).copied().unwrap_or(0) + 1
        } else if !last_geo.contains_key(&addr) {
            2
        } else {
            0
        };
        geo.insert(addr.clone(), g);
        still.insert(addr.clone(), count);
        let monitor = obj.get("monitor").and_then(Value::as_i64).unwrap_or(-1);
        let fullscreen = obj.get("fullscreen").and_then(Value::as_i64).unwrap_or(0) > 0;
        out.push(PinnedWindow {
            address: addr,
            x: g[0],
            y: g[1],
            w: g[2],
            h: g[3],
            monitor,
            fullscreen,
            settled: count >= 2,
        });
    }

    *last_geo = geo;
    *held = still;
    out.sort_by(|a, b| a.address.cmp(&b.address));
    serde_json::to_string(&out).ok()
}

fn wait_fd_or_timeout(fd: libc::c_int, sig_fd: Option<&OwnedFd>, interval: Duration) -> bool {
    if fd < 0 {
        return false;
    }
    let deadline = Instant::now() + interval;
    let sig_raw = sig_fd.map_or(-1, AsRawFd::as_raw_fd);
    let mut pfds = [
        libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: sig_raw,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let nfds = if sig_raw >= 0 { 2 } else { 1 };
    let mut buf = [0u8; 4096];

    loop {
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        let rem_ms = deadline
            .duration_since(now)
            .as_millis()
            .min(libc::c_int::MAX as u128) as libc::c_int;
        let timeout_ms = if rem_ms == 0 { 1 } else { rem_ms };

        pfds[0].revents = 0;
        pfds[1].revents = 0;
        // SAFETY: `pfds` points to `nfds` valid `pollfd` structs.
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, timeout_ms) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == ErrorKind::Interrupted {
                continue;
            }
            return false;
        }
        if sig_raw >= 0
            && (pfds[1].revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP | libc::POLLNVAL))
                != 0
        {
            return false;
        }
        if rc == 0 {
            return true;
        }
        if (pfds[0].revents & libc::POLLNVAL) != 0 {
            return false;
        }
        if (pfds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
            // SAFETY: `buf` is a valid mutable byte slice of length 4096.
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n == 0 {
                return false;
            }
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == ErrorKind::Interrupted || err.kind() == ErrorKind::WouldBlock {
                    continue;
                }
                return false;
            }
            // Drain data and keep waiting until the original deadline expires.
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum IdleWaitOutcome {
    Wake,
    Fallback,
    Exit,
}

fn process_sock2_pending(pending: &mut Vec<u8>) -> bool {
    let mut woke = false;
    while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
        let line_bytes: Vec<u8> = pending.drain(..=pos).collect();
        let line = String::from_utf8_lossy(&line_bytes);
        if is_wake_event(&line) {
            woke = true;
        }
    }
    if pending.len() > SOCK2_MAX_PENDING {
        pending.clear();
    }
    woke
}

fn wait_idle_on_socket2(
    stdin_fd: libc::c_int,
    sock2: &mut UnixStream,
    pending: &mut Vec<u8>,
    sig_fd: Option<&OwnedFd>,
) -> IdleWaitOutcome {
    if stdin_fd < 0 {
        return IdleWaitOutcome::Exit;
    }
    let sock2_fd = sock2.as_raw_fd();
    let sig_raw = sig_fd.map_or(-1, AsRawFd::as_raw_fd);
    let mut pfds = [
        libc::pollfd {
            fd: stdin_fd,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: sock2_fd,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: sig_raw,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let nfds = if sig_raw >= 0 { 3 } else { 2 };
    let mut buf = [0u8; 4096];

    loop {
        pfds[0].revents = 0;
        pfds[1].revents = 0;
        pfds[2].revents = 0;
        // SAFETY: `pfds` points to `nfds` valid `pollfd` structs.
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, -1) };
        if rc < 0 {
            if io::Error::last_os_error().kind() == ErrorKind::Interrupted {
                continue;
            }
            return IdleWaitOutcome::Exit;
        }
        if sig_raw >= 0
            && (pfds[2].revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP | libc::POLLNVAL))
                != 0
        {
            return IdleWaitOutcome::Exit;
        }
        if (pfds[0].revents & libc::POLLNVAL) != 0 {
            return IdleWaitOutcome::Exit;
        }
        if (pfds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
            // SAFETY: `buf` is a valid mutable byte slice of length 4096.
            let n = unsafe { libc::read(stdin_fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n == 0 {
                return IdleWaitOutcome::Exit;
            }
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() != ErrorKind::Interrupted && err.kind() != ErrorKind::WouldBlock {
                    return IdleWaitOutcome::Exit;
                }
            }
        }
        if (pfds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0
        {
            if (pfds[1].revents & libc::POLLNVAL) != 0 {
                return IdleWaitOutcome::Fallback;
            }
            loop {
                match sock2.read(&mut buf) {
                    Ok(0) => {
                        if process_sock2_pending(pending) {
                            return IdleWaitOutcome::Wake;
                        }
                        return IdleWaitOutcome::Fallback;
                    }
                    Ok(n) => {
                        pending.extend_from_slice(&buf[..n]);
                        if process_sock2_pending(pending) {
                            return IdleWaitOutcome::Wake;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => return IdleWaitOutcome::Fallback,
                }
            }
            if (pfds[1].revents & (libc::POLLHUP | libc::POLLERR)) != 0 {
                return IdleWaitOutcome::Fallback;
            }
        }
    }
}

fn connect_socket2(sock2_path: &str) -> Option<UnixStream> {
    let stream = UnixStream::connect(sock2_path).ok()?;
    if stream.set_nonblocking(true).is_err() {
        return None;
    }
    Some(stream)
}

fn run_pinned_loop_with(
    sock_path: &str,
    sock2_path: &str,
    stdin_fd: libc::c_int,
    sig_fd: Option<&OwnedFd>,
    mut out: impl Write,
    interval: Duration,
) -> i32 {
    let mut last_geo: HashMap<String, [i64; 4]> = HashMap::new();
    let mut held: HashMap<String, i64> = HashMap::new();
    let mut last_line: Option<String> = None;
    let mut sock2: Option<UnixStream> = None;
    let mut sock2_pending: Vec<u8> = Vec::new();

    loop {
        let mut idle_zero_pinned = false;
        if let Some(Value::Array(clients)) = query_clients(sock_path)
            && let Some(line) = format_pinned_clients(&clients, &mut last_geo, &mut held)
        {
            idle_zero_pinned = last_geo.is_empty();
            if last_line.as_deref() != Some(line.as_str()) {
                if let Err(err) = writeln!(out, "{line}").and_then(|()| out.flush())
                    && err.kind() == ErrorKind::BrokenPipe
                {
                    return 0;
                }
                last_line = Some(line);
            }
        }

        if idle_zero_pinned {
            if sock2.is_none()
                && let Some(stream) = connect_socket2(sock2_path)
            {
                sock2 = Some(stream);
                sock2_pending.clear();
                // Re-query once after connecting `.socket2.sock` so no event between
                // `query_clients` and `connect` is missed.
                continue;
            }
            if let Some(stream) = sock2.as_mut() {
                match wait_idle_on_socket2(stdin_fd, stream, &mut sock2_pending, sig_fd) {
                    IdleWaitOutcome::Wake => continue,
                    IdleWaitOutcome::Exit => return 0,
                    IdleWaitOutcome::Fallback => {
                        sock2 = None;
                        sock2_pending.clear();
                    }
                }
            }
        } else {
            sock2 = None;
            sock2_pending.clear();
        }

        if !wait_fd_or_timeout(stdin_fd, sig_fd, interval) {
            return 0;
        }
    }
}

/// Entrypoint for `lucid-rs pinned-windows`.
pub fn run_pinned_windows() -> i32 {
    die_with_parent();
    let sig_fd = open_term_signalfd_owned();
    let sock_path = socket_path();
    let sock2_path = socket2_path();
    let stdout = io::stdout();
    let handle = stdout.lock();
    let interval = Duration::from_millis(INTERVAL_MS as u64);
    run_pinned_loop_with(
        &sock_path,
        &sock2_path,
        libc::STDIN_FILENO,
        sig_fd.as_ref(),
        handle,
        interval,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn settled_tracks_movement_identically_to_python() {
        let mut last_geo = HashMap::new();
        let mut held = HashMap::new();
        let c1 = vec![json!({
            "address": "0xabc",
            "pinned": true,
            "mapped": true,
            "hidden": false,
            "at": [10, 20],
            "size": [300, 200],
            "monitor": 0,
            "fullscreen": 0
        })];
        let l1 = format_pinned_clients(&c1, &mut last_geo, &mut held).unwrap();
        assert_eq!(
            l1,
            r#"[{"address":"abc","x":10,"y":20,"w":300,"h":200,"monitor":0,"fullscreen":false,"settled":true}]"#
        );

        // Window moves -> unsettled (0)
        let c2 = vec![json!({
            "address": "0xabc",
            "pinned": true,
            "at": [15, 20],
            "size": [300, 200],
            "monitor": 0
        })];
        let l2 = format_pinned_clients(&c2, &mut last_geo, &mut held).unwrap();
        assert!(l2.contains(r#""settled":false"#));

        // Still for 1 tick -> 1 (still unsettled)
        let l3 = format_pinned_clients(&c2, &mut last_geo, &mut held).unwrap();
        assert!(l3.contains(r#""settled":false"#));

        // Still for 2 ticks -> 2 (settled)
        let l4 = format_pinned_clients(&c2, &mut last_geo, &mut held).unwrap();
        assert!(l4.contains(r#""settled":true"#));
    }

    #[test]
    fn wait_fd_handles_pollnval_eof_and_preserves_deadline() {
        // Invalid fd -> returns false immediately without spinning on POLLNVAL.
        assert!(!wait_fd_or_timeout(-1, None, Duration::from_millis(50)));

        // Pipe EOF -> returns false.
        let mut fds = [-1i32; 2];
        // SAFETY: `fds` is a valid 2-element stack array.
        assert_eq!(
            unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) },
            0
        );
        let (rfd, wfd) = (fds[0], fds[1]);
        // Write data repeatedly from a thread for 20ms, keeping pipe open, and ensure wait_fd_or_timeout
        // still returns after ~40ms instead of resetting deadline endlessly.
        let start = Instant::now();
        let writer = std::thread::spawn(move || {
            for _ in 0..3 {
                // SAFETY: `wfd` is valid and open.
                let _ = unsafe { libc::write(wfd, b"x".as_ptr().cast(), 1) };
                std::thread::sleep(Duration::from_millis(8));
            }
            std::thread::sleep(Duration::from_millis(45));
            // SAFETY: `wfd` is closed once here.
            unsafe { libc::close(wfd) };
        });

        assert!(wait_fd_or_timeout(rfd, None, Duration::from_millis(40)));
        assert!(start.elapsed() >= Duration::from_millis(35));
        assert!(start.elapsed() < Duration::from_millis(120));

        writer.join().unwrap();
        // Now pipe is closed -> returns false on EOF.
        assert!(!wait_fd_or_timeout(rfd, None, Duration::from_millis(40)));
        // SAFETY: `rfd` is closed once here.
        unsafe { libc::close(rfd) };
        // Closed fd triggers POLLNVAL -> returns false immediately without spinning.
        let pollnval_start = Instant::now();
        assert!(!wait_fd_or_timeout(rfd, None, Duration::from_millis(50)));
        assert!(pollnval_start.elapsed() < Duration::from_millis(30));
    }

    #[test]
    fn idle_socket2_sleeps_until_pin_or_window_event_then_polls_active_at_120ms() {
        use std::os::unix::net::UnixListener;
        use std::sync::{Arc, Mutex};

        let tmp = std::env::temp_dir().join(format!("lucid_pinned_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let sock1_path = tmp.join(".socket.sock");
        let sock2_path = tmp.join(".socket2.sock");

        let listener1 = UnixListener::bind(&sock1_path).unwrap();
        let listener2 = UnixListener::bind(&sock2_path).unwrap();

        let clients_json = Arc::new(Mutex::new("[]".to_owned()));
        let clients_srv = Arc::clone(&clients_json);

        let srv1 = std::thread::spawn(move || {
            for stream in listener1.incoming().flatten() {
                let mut stream = stream;
                let mut req = [0u8; 64];
                let _ = stream.read(&mut req);
                let payload = clients_srv.lock().unwrap().clone();
                if payload == "QUIT" {
                    break;
                }
                let _ = stream.write_all(payload.as_bytes());
            }
        });

        let (sock2_tx, sock2_rx) = std::sync::mpsc::channel::<UnixStream>();
        let srv2 = std::thread::spawn(move || {
            if let Ok((stream, _)) = listener2.accept() {
                let _ = sock2_tx.send(stream);
            }
        });

        let mut fds = [-1i32; 2];
        // SAFETY: `fds` is a valid 2-element stack array.
        assert_eq!(
            unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) },
            0
        );
        let (rfd, wfd) = (fds[0], fds[1]);

        let out_lines: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        struct SharedBuf(Arc<Mutex<Vec<u8>>>);
        impl Write for SharedBuf {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let s1 = sock1_path.to_string_lossy().into_owned();
        let s2 = sock2_path.to_string_lossy().into_owned();
        let out_clone = Arc::clone(&out_lines);
        let worker = std::thread::spawn(move || {
            run_pinned_loop_with(
                &s1,
                &s2,
                rfd,
                None,
                SharedBuf(out_clone),
                Duration::from_millis(40),
            )
        });

        // Wait for initial "[]" emission and connection to `.socket2.sock`.
        let mut evt_stream = sock2_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("0-pinned idle loop must connect to .socket2.sock");
        std::thread::sleep(Duration::from_millis(20));

        // Unrelated event must NOT wake or trigger polling while 0 pinned windows exist.
        evt_stream
            .write_all(b"focusedmon>>eDP-1,1\n")
            .expect("write unrelated event");
        std::thread::sleep(Duration::from_millis(30));

        // Now simulate a pinned window appearing and send `pin>>` wake event.
        *clients_json.lock().unwrap() =
            r#"[{"address":"0xabc","pinned":true,"at":[10,20],"size":[300,200],"monitor":0}]"#
                .to_owned();
        evt_stream
            .write_all(b"pin>>abc,1\n")
            .expect("write pin wake event");
        std::thread::sleep(Duration::from_millis(60));

        // Move the pinned window: active polling (not socket2) should observe settled: false -> false -> true across 2 ticks!
        *clients_json.lock().unwrap() =
            r#"[{"address":"0xabc","pinned":true,"at":[25,20],"size":[300,200],"monitor":0}]"#
                .to_owned();
        std::thread::sleep(Duration::from_millis(220));

        // Close stdin pipe to exit loop cleanly.
        // SAFETY: `wfd` is closed once here.
        unsafe { libc::close(wfd) };
        assert_eq!(worker.join().unwrap(), 0);
        // SAFETY: `rfd` is closed once after worker exits.
        unsafe { libc::close(rfd) };

        *clients_json.lock().unwrap() = "QUIT".to_owned();
        let _ = UnixStream::connect(&sock1_path);
        let _ = srv1.join();
        let _ = srv2.join();
        let _ = std::fs::remove_dir_all(&tmp);

        let text = String::from_utf8(out_lines.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines.contains(&"[]"), "expected initial []: {lines:?}");
        assert!(
            lines.iter().any(|l| l.contains(r#""settled":false"#)),
            "expected unsettled line during move: {lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains(r#""x":25"#) && l.contains(r#""settled":true"#)),
            "expected settled:true after 2 ticks: {lines:?}"
        );
    }

    #[test]
    fn idle_loop_falls_back_when_socket2_unavailable() {
        let mut fds = [-1i32; 2];
        // SAFETY: `fds` is a valid 2-element stack array.
        assert_eq!(
            unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) },
            0
        );
        let (rfd, wfd) = (fds[0], fds[1]);
        // Close write end after 30ms so fallback 120ms poll exits cleanly.
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            // SAFETY: `wfd` is closed once here.
            unsafe { libc::close(wfd) };
        });
        let rc = run_pinned_loop_with(
            "/nonexistent/sock1",
            "/nonexistent/sock2",
            rfd,
            None,
            Vec::<u8>::new(),
            Duration::from_millis(20),
        );
        assert_eq!(rc, 0);
        // SAFETY: `rfd` is closed once here.
        unsafe { libc::close(rfd) };
    }
}
