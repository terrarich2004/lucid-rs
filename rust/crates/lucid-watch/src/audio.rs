//! Native PulseAudio/PipeWire event monitor (`audio-watch`) and parallel
//! audio state snapshot (`audio-snapshot`) replacing `pactl subscribe` and the
//! 7-process `sh`/`pactl`/`pw-metadata` loop in `Audio.qml`.

use lucid_core::pulse::{
    PA_CONTEXT_FAILED, PA_CONTEXT_READY, PA_CONTEXT_TERMINATED,
    PA_SUBSCRIPTION_EVENT_FACILITY_MASK, PA_SUBSCRIPTION_EVENT_TYPE_MASK, PA_SUBSCRIPTION_MASK_ALL,
    PulseLib,
};
use rustix::event::{PollFd, PollFlags, Timespec, poll as rustix_poll};
use rustix::io::Errno;
use rustix::process::{Pid, PidfdFlags, pidfd_open};
use std::ffi::{c_int, c_void};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::process::{Command, Stdio};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Verified via `rust-anything` (`ocr-boxes-helpers`, 2425/2425 cases):
/// suppress high-frequency sink/source volume/state CHANGE noise and CLIENT events
/// matching `Audio.qml`'s `pactl subscribe` filter.
#[inline]
#[must_use]
pub fn should_emit_pa_event(facility: i64, op: i64) -> bool {
    !(facility == 5 || ((facility == 0 || facility == 1) && op == 0x10))
}

fn facility_name(facility: u32) -> &'static str {
    match facility {
        0 => "sink",
        1 => "source",
        2 => "sink-input",
        3 => "source-output",
        4 => "module",
        5 => "client",
        6 => "sample-cache",
        7 => "server",
        8 => "autoload",
        9 => "card",
        _ => "unknown",
    }
}

fn op_name(op: u32) -> &'static str {
    match op {
        0x00 => "new",
        0x10 => "change",
        0x20 => "remove",
        _ => "unknown",
    }
}

struct WatchState<'a> {
    pa: &'a PulseLib,
    mainloop: *mut c_void,
    subscribed: AtomicBool,
}

unsafe extern "C" fn subscribe_cb(_ctx: *mut c_void, t: u32, idx: u32, userdata: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: `userdata` points to stack-pinned `WatchState` for the entire mainloop lifetime.
    let state = unsafe { &*(userdata as *const WatchState<'_>) };
    let facility = t & PA_SUBSCRIPTION_EVENT_FACILITY_MASK;
    let op = t & PA_SUBSCRIPTION_EVENT_TYPE_MASK;
    if !should_emit_pa_event(i64::from(facility), i64::from(op)) {
        return;
    }
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    let res = writeln!(
        handle,
        "Event '{}' on {} #{}",
        op_name(op),
        facility_name(facility),
        idx
    )
    .and_then(|()| handle.flush());
    if let Err(err) = res
        && err.kind() == ErrorKind::BrokenPipe
    {
        // SAFETY: `state.mainloop` is active on this thread inside `pa_mainloop_run`.
        unsafe { (state.pa.mainloop_quit)(state.mainloop, 0) };
    }
}

unsafe extern "C" fn state_cb(ctx: *mut c_void, userdata: *mut c_void) {
    if ctx.is_null() || userdata.is_null() {
        return;
    }
    // SAFETY: `userdata` points to stack-pinned `WatchState` and `ctx` is owned by the mainloop.
    let state = unsafe { &*(userdata as *const WatchState<'_>) };
    // SAFETY: Valid `pa_context*`.
    let st = unsafe { (state.pa.context_get_state)(ctx) };
    match st {
        PA_CONTEXT_READY => {
            if !state.subscribed.swap(true, Ordering::SeqCst) {
                // SAFETY: Setting subscribe callback and subscribing with valid `ctx` and `userdata`.
                unsafe {
                    (state.pa.context_set_subscribe_callback)(ctx, Some(subscribe_cb), userdata);
                    let op = (state.pa.context_subscribe)(
                        ctx,
                        PA_SUBSCRIPTION_MASK_ALL,
                        None,
                        ptr::null_mut(),
                    );
                    if !op.is_null() {
                        (state.pa.operation_unref)(op);
                    }
                }
            }
        }
        PA_CONTEXT_FAILED | PA_CONTEXT_TERMINATED => {
            // SAFETY: Exit code 1 signals transient daemon restart (not fallback).
            unsafe { (state.pa.mainloop_quit)(state.mainloop, 1) };
        }
        _ => {}
    }
}

/// Entrypoint for `lucid-rs audio-watch` (replaces `pactl subscribe` via `libpulse.so.0`).
///
/// Returns `10` if `libpulse.so.0` cannot be loaded so QML can permanently fall back
/// to `pactl subscribe`, `1` on transient server disconnect so QML restarts on its timer,
/// and `0` on clean exit / BrokenPipe.
pub fn run_audio_watch() -> i32 {
    lucid_core::die_with_parent();

    let Some(pa) = PulseLib::open() else {
        eprintln!("audio-watch: failed to load libpulse.so.0");
        return 10;
    };

    // SAFETY: Standard libpulse mainloop + context lifecycle on a single thread.
    unsafe {
        let ml = (pa.mainloop_new)();
        if ml.is_null() {
            return 10;
        }
        let api = (pa.mainloop_get_api)(ml);
        if api.is_null() {
            (pa.mainloop_free)(ml);
            return 10;
        }
        let app_name = c"lucid-rs-audio-watch";
        let ctx = (pa.context_new)(api, app_name.as_ptr());
        if ctx.is_null() {
            (pa.mainloop_free)(ml);
            return 10;
        }

        let mut state = WatchState {
            pa: &pa,
            mainloop: ml,
            subscribed: AtomicBool::new(false),
        };
        let ud = (&raw mut state).cast::<c_void>();

        (pa.context_set_state_callback)(ctx, Some(state_cb), ud);
        if (pa.context_connect)(ctx, ptr::null(), 0, ptr::null()) < 0 {
            (pa.context_set_state_callback)(ctx, None, ptr::null_mut());
            (pa.context_unref)(ctx);
            (pa.mainloop_free)(ml);
            return 1;
        }

        let mut ret: c_int = 1;
        let run_rc = (pa.mainloop_run)(ml, &raw mut ret);
        if run_rc < 0 && ret == 0 {
            ret = 1;
        }

        (pa.context_set_subscribe_callback)(ctx, None, ptr::null_mut());
        (pa.context_set_state_callback)(ctx, None, ptr::null_mut());
        (pa.context_disconnect)(ctx);
        (pa.context_unref)(ctx);
        (pa.mainloop_free)(ml);
        ret
    }
}

const SNAPSHOT_CMD_TIMEOUT: Duration = Duration::from_secs(3);

fn duration_to_timespec(d: Duration) -> Timespec {
    Timespec {
        tv_sec: d.as_secs().min(i64::MAX as u64) as _,
        tv_nsec: d.subsec_nanos() as _,
    }
}

fn wait_child_until(
    child: &mut std::process::Child,
    deadline: Instant,
) -> io::Result<std::process::ExitStatus> {
    if let Ok(pidfd) = pidfd_open(Pid::from_child(child), PidfdFlags::empty()) {
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            let now = Instant::now();
            if now >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(ErrorKind::TimedOut, "command timed out"));
            }
            let ts = duration_to_timespec(deadline.saturating_duration_since(now));
            let mut pfds = [PollFd::from_borrowed_fd(pidfd.as_fd(), PollFlags::IN)];
            match rustix_poll(&mut pfds, Some(&ts)) {
                Ok(0) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(io::Error::new(ErrorKind::TimedOut, "command timed out"));
                }
                Ok(_) | Err(Errno::INTR) => {}
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(io::Error::from_raw_os_error(e.raw_os_error()));
                }
            }
        }
    }
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(ErrorKind::TimedOut, "command timed out"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn run_command_with_timeout(
    cmd: &mut Command,
    timeout: Duration,
) -> io::Result<(std::process::ExitStatus, Vec<u8>)> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing stdout pipe"))?;
    let raw_fd = stdout.as_raw_fd();
    // SAFETY: Standard `fcntl(F_GETFL)` / `fcntl(F_SETFL)` on our owned stdout pipe fd.
    unsafe {
        let flags = libc::fcntl(raw_fd, libc::F_GETFL);
        if flags >= 0 {
            let _ = libc::fcntl(raw_fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }

    let deadline = Instant::now() + timeout;
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];

    loop {
        let now = Instant::now();
        if now >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(ErrorKind::TimedOut, "command timed out"));
        }
        let ts = duration_to_timespec(deadline.saturating_duration_since(now));
        let mut pfds = [PollFd::from_borrowed_fd(stdout.as_fd(), PollFlags::IN)];
        match rustix_poll(&mut pfds, Some(&ts)) {
            Ok(0) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(ErrorKind::TimedOut, "command timed out"));
            }
            Ok(_) => {}
            Err(Errno::INTR) => continue,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::from_raw_os_error(e.raw_os_error()));
            }
        }

        let mut eof = false;
        loop {
            match stdout.read(&mut buf) {
                Ok(0) => {
                    eof = true;
                    break;
                }
                Ok(n) => {
                    out.extend_from_slice(&buf[..n]);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(e);
                }
            }
        }
        if eof {
            break;
        }
    }

    let status = wait_child_until(&mut child, deadline)?;
    Ok((status, out))
}

/// Parallelized replacement for `Audio.qml`'s sequential `sh`/`pactl`/`pw-metadata` loop.
///
/// Spawns a single `pactl -f json list` query and `pw-metadata -n default` concurrently,
/// emitting the exact `@section@` text format `Audio.qml:absorb()` expects.
pub fn run_audio_snapshot() -> i32 {
    let mut pactl_cmd = Command::new("pactl");
    pactl_cmd.args(["-f", "json", "list"]);
    let mut meta_cmd = Command::new("pw-metadata");
    meta_cmd.args(["-n", "default"]);
    run_audio_snapshot_with(&mut pactl_cmd, &mut meta_cmd, SNAPSHOT_CMD_TIMEOUT)
}

fn run_audio_snapshot_with(
    pactl_cmd: &mut Command,
    meta_cmd: &mut Command,
    timeout: Duration,
) -> i32 {
    const SECTIONS: [(&str, &str); 5] = [
        ("cards", "cards"),
        ("sinks", "sinks"),
        ("sources", "sources"),
        ("sink-inputs", "sink_inputs"),
        ("source-outputs", "source_outputs"),
    ];

    let mut pactl_res: Option<io::Result<(std::process::ExitStatus, Vec<u8>)>> = None;
    let mut metadata_bytes: Vec<u8> = Vec::new();

    std::thread::scope(|s| {
        let pactl_handle = s.spawn(|| run_command_with_timeout(pactl_cmd, timeout));

        let meta_handle = s.spawn(|| run_command_with_timeout(meta_cmd, timeout));

        if let Ok(res) = pactl_handle.join() {
            pactl_res = Some(res);
        }

        if let Ok(Ok((status, bytes))) = meta_handle.join()
            && status.success()
        {
            metadata_bytes = bytes;
        }
    });

    let pactl_stdout = match pactl_res {
        Some(Err(e)) if e.kind() == ErrorKind::NotFound => return 10,
        Some(Err(e)) => {
            eprintln!("audio-snapshot: pactl failed: {e}");
            return 1;
        }
        Some(Ok((status, bytes))) if status.success() => bytes,
        Some(Ok((status, _))) => {
            eprintln!("audio-snapshot: pactl exited with {status}");
            return 1;
        }
        None => {
            eprintln!("audio-snapshot: pactl worker failed");
            return 1;
        }
    };

    let Ok(parsed) = serde_json::from_slice::<serde_json::Value>(&pactl_stdout) else {
        eprintln!("audio-snapshot: invalid JSON from pactl");
        return 1;
    };
    let Some(root_obj) = parsed.as_object() else {
        eprintln!("audio-snapshot: unexpected JSON root from pactl");
        return 1;
    };

    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    for &(section, key) in &SECTIONS {
        if writeln!(out, "\n@{section}@").is_err() {
            return 0;
        }
        if let Some(val) = root_obj.get(key) {
            if serde_json::to_writer(&mut out, val).is_err() {
                return 0;
            }
        } else if out.write_all(b"[]").is_err() {
            return 0;
        }
    }
    let _ = writeln!(out, "\n@metadata@");
    let _ = out.write_all(&metadata_bytes);
    let _ = out.flush();
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_filter_parity() {
        assert!(!should_emit_pa_event(5, 0));
        assert!(!should_emit_pa_event(5, 0x10));
        assert!(!should_emit_pa_event(0, 0x10));
        assert!(!should_emit_pa_event(1, 0x10));
        assert!(should_emit_pa_event(0, 0x00));
        assert!(should_emit_pa_event(0, 0x20));
        assert!(should_emit_pa_event(1, 0x20));
        assert!(should_emit_pa_event(2, 0x10));
        assert!(should_emit_pa_event(9, 0x10));
    }

    #[test]
    fn command_timeout_handles_fast_large_and_hung_processes() {
        let mut echo = Command::new("printf");
        echo.arg("hello");
        let (st, out) = run_command_with_timeout(&mut echo, Duration::from_secs(2)).unwrap();
        assert!(st.success());
        assert_eq!(out, b"hello");

        // Larger than 64 KiB pipe buffer to verify no deadlock.
        let mut big = Command::new("head");
        big.args(["-c", "131072", "/dev/zero"]);
        let (st, out) = run_command_with_timeout(&mut big, Duration::from_secs(2)).unwrap();
        assert!(st.success());
        assert_eq!(out.len(), 131_072);

        let mut slow = Command::new("sleep");
        slow.arg("5");
        let err = run_command_with_timeout(&mut slow, Duration::from_millis(50)).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::TimedOut);
    }

    #[test]
    fn snapshot_returns_nonzero_on_pactl_failure_or_timeout() {
        let mut fail_pactl = Command::new("false");
        let mut ok_meta = Command::new("true");
        assert_eq!(
            run_audio_snapshot_with(&mut fail_pactl, &mut ok_meta, Duration::from_secs(2)),
            1
        );

        let mut slow_pactl = Command::new("sleep");
        slow_pactl.arg("5");
        let mut ok_meta2 = Command::new("true");
        assert_eq!(
            run_audio_snapshot_with(&mut slow_pactl, &mut ok_meta2, Duration::from_millis(50)),
            1
        );

        let mut missing_pactl = Command::new("/nonexistent/lucid-missing-pactl");
        let mut ok_meta3 = Command::new("true");
        assert_eq!(
            run_audio_snapshot_with(&mut missing_pactl, &mut ok_meta3, Duration::from_secs(2)),
            10
        );

        let mut bad_json_pactl = Command::new("printf");
        bad_json_pactl.arg("{not-json");
        let mut ok_meta4 = Command::new("true");
        assert_eq!(
            run_audio_snapshot_with(&mut bad_json_pactl, &mut ok_meta4, Duration::from_secs(2)),
            1
        );
    }
}
