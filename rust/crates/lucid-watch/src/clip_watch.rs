//! Native Wayland clipboard watcher (`clip-watch`) replacing dual `wl-paste --watch sh -c 'cliphist store && echo 1'` processes.

use lucid_core::{die_with_parent, open_term_signalfd_owned};
use rustix::event::{PollFd, PollFlags, Timespec, poll as rustix_poll};
use rustix::io::Errno;
use rustix::process::{Pid, PidfdFlags, pidfd_open};
use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use wayland_client::backend::{ObjectId, WaylandError};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, event_created_child};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1, zwlr_data_control_manager_v1, zwlr_data_control_offer_v1,
};

const PASSWORD_HINT_MIME: &str = "x-kde-passwordManagerHint";

const IMAGE_PRIORITY: [&str; 6] = [
    "image/png",
    "image/jpeg",
    "image/webp",
    "image/bmp",
    "image/gif",
    "image/tiff",
];

const PLAIN_TEXT_PRIORITY: [&str; 6] = [
    "text/plain;charset=utf-8",
    "text/plain;charset=UTF-8",
    "text/plain",
    "UTF8_STRING",
    "STRING",
    "TEXT",
];

/// Choose which offered MIME types to forward to `cliphist store`.
#[must_use]
pub(crate) fn select_mimes(mimes: &[String]) -> Vec<String> {
    if mimes.is_empty() {
        return Vec::new();
    }

    let best_image = IMAGE_PRIORITY
        .iter()
        .find_map(|&pref| mimes.iter().find(|m| m.as_str() == pref))
        .or_else(|| {
            mimes
                .iter()
                .find(|m| m.starts_with("image/") && m.as_str() != "image/x-inkscape-svg")
        })
        .or_else(|| mimes.iter().find(|m| m.starts_with("image/")))
        .cloned();

    let best_plain = PLAIN_TEXT_PRIORITY
        .iter()
        .find_map(|&pref| mimes.iter().find(|m| m.as_str() == pref))
        .cloned();

    match (best_image, best_plain) {
        // Avoid storing Chrome `<meta><img src=...>` text/html alongside an image copy.
        (Some(img), None) => vec![img],
        (None, Some(txt)) => vec![txt],
        (Some(img), Some(txt)) => vec![img, txt],
        (None, None) => mimes
            .iter()
            .find(|m| m.starts_with("text/"))
            .cloned()
            .into_iter()
            .collect(),
    }
}

const MAX_PENDING_OFFERS: usize = 32;

struct OfferCache<K, V> {
    map: HashMap<K, V>,
    order: VecDeque<K>,
}

impl<K: Eq + Hash + Clone, V> OfferCache<K, V> {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn insert(&mut self, key: K, val: V, mut on_evict: impl FnMut(V)) {
        if let Some(old) = self.map.insert(key.clone(), val) {
            on_evict(old);
            self.order.retain(|k| k != &key);
        }
        self.order.push_back(key);
        while self.map.len() > MAX_PENDING_OFFERS || self.order.len() > MAX_PENDING_OFFERS {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(stale) = self.map.remove(&oldest) {
                on_evict(stale);
            }
        }
    }

    fn get_or_insert_with(
        &mut self,
        key: K,
        make: impl FnOnce() -> V,
        on_evict: impl FnMut(V),
    ) -> &mut V {
        if !self.map.contains_key(&key) {
            let val = make();
            self.insert(key.clone(), val, on_evict);
        }
        self.map.get_mut(&key).expect("offer inserted")
    }

    fn remove(&mut self, key: &K) -> Option<V> {
        self.order.retain(|k| k != key);
        self.map.remove(key)
    }

    fn drain_all(&mut self, mut on_evict: impl FnMut(V)) {
        for (_, val) in self.map.drain() {
            on_evict(val);
        }
        self.order.clear();
    }
}

struct ClipState {
    seat: Option<wl_seat::WlSeat>,
    manager: Option<zwlr_data_control_manager_v1::ZwlrDataControlManagerV1>,
    offers: OfferCache<
        ObjectId,
        (
            zwlr_data_control_offer_v1::ZwlrDataControlOfferV1,
            Vec<String>,
        ),
    >,
    pending_selection: Option<(
        zwlr_data_control_offer_v1::ZwlrDataControlOfferV1,
        Vec<String>,
    )>,
    finished: bool,
}

impl ClipState {
    fn new() -> Self {
        Self {
            seat: None,
            manager: None,
            offers: OfferCache::new(),
            pending_selection: None,
            finished: false,
        }
    }

    fn destroy_all_offers(&mut self) {
        if let Some((offer, _)) = self.pending_selection.take() {
            offer.destroy();
        }
        self.offers.drain_all(|(offer, _)| offer.destroy());
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for ClipState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind::<wl_seat::WlSeat, _, _>(name, 1, qh, ()));
                }
                "zwlr_data_control_manager_v1" if state.manager.is_none() => {
                    let ver = version.min(2);
                    state.manager = Some(
                        registry
                            .bind::<zwlr_data_control_manager_v1::ZwlrDataControlManagerV1, _, _>(
                                name,
                                ver,
                                qh,
                                (),
                            ),
                    );
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for ClipState {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zwlr_data_control_manager_v1::ZwlrDataControlManagerV1, ()> for ClipState {
    fn event(
        _: &mut Self,
        _: &zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
        _: zwlr_data_control_manager_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zwlr_data_control_offer_v1::ZwlrDataControlOfferV1, ()> for ClipState {
    fn event(
        state: &mut Self,
        offer: &zwlr_data_control_offer_v1::ZwlrDataControlOfferV1,
        event: zwlr_data_control_offer_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_data_control_offer_v1::Event::Offer { mime_type } = event
            && !mime_type.is_empty()
        {
            let (_, mimes) = state.offers.get_or_insert_with(
                offer.id(),
                || (offer.clone(), Vec::new()),
                |(stale, _)| stale.destroy(),
            );
            if !mimes.iter().any(|m| m == &mime_type) {
                mimes.push(mime_type);
            }
        }
    }
}

impl Dispatch<zwlr_data_control_device_v1::ZwlrDataControlDeviceV1, ()> for ClipState {
    fn event(
        state: &mut Self,
        _: &zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
        event: zwlr_data_control_device_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_device_v1::Event::DataOffer { id } => {
                let oid = id.id();
                state
                    .offers
                    .insert(oid, (id, Vec::new()), |(old_offer, _)| old_offer.destroy());
            }
            zwlr_data_control_device_v1::Event::Selection { id } => {
                if let Some((prev, _)) = state.pending_selection.take() {
                    prev.destroy();
                }
                if let Some(offer) = id {
                    let mimes = state
                        .offers
                        .remove(&offer.id())
                        .map(|(_, m)| m)
                        .unwrap_or_default();
                    state.pending_selection = Some((offer, mimes));
                }
            }
            zwlr_data_control_device_v1::Event::PrimarySelection { id: Some(offer) } => {
                state.offers.remove(&offer.id());
                offer.destroy();
            }
            zwlr_data_control_device_v1::Event::Finished => {
                state.finished = true;
                state.destroy_all_offers();
            }
            _ => {}
        }
    }

    event_created_child!(
        ClipState,
        zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
        [
            zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (
                zwlr_data_control_offer_v1::ZwlrDataControlOfferV1,
                ()
            ),
        ]
    );
}

fn pipe_cloexec() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1_i32; 2];
    // SAFETY: `fds` points to a 2-element stack array of `c_int`.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `pipe2` succeeded, returning two unique open file descriptors.
    unsafe { Ok((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))) }
}

fn should_skip_password_hint(
    conn: &Connection,
    offer: &zwlr_data_control_offer_v1::ZwlrDataControlOfferV1,
) -> bool {
    let Ok((read_fd, write_fd)) = pipe_cloexec() else {
        return true;
    };
    offer.receive(PASSWORD_HINT_MIME.to_string(), write_fd.as_fd());
    let flush_res = conn.flush();
    drop(write_fd);
    if flush_res.is_err() {
        return true;
    }

    let mut file = std::fs::File::from(read_fd);
    let mut buf = [0_u8; 64];
    let mut len = 0_usize;
    let deadline = Instant::now() + Duration::from_millis(200);

    loop {
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        let rem_ms = deadline.duration_since(now).as_millis().min(200) as i32;
        let mut pfd = libc::pollfd {
            fd: file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` is a valid single-element `pollfd` on stack.
        let rc = unsafe { libc::poll(&raw mut pfd, 1, rem_ms) };
        if rc == 0 {
            return true;
        }
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == ErrorKind::Interrupted {
                continue;
            }
            return true;
        }
        if len >= buf.len() {
            break;
        }
        match file.read(&mut buf[len..]) {
            Ok(0) => break,
            Ok(n) => len += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return true,
        }
    }

    buf[..len].trim_ascii() == b"secret"
}

#[derive(Debug, PartialEq, Eq)]
enum WaitOutcome {
    Exited(bool),
    TimedOut,
    Signaled,
}

fn duration_to_timespec(d: Duration) -> Timespec {
    Timespec {
        tv_sec: d.as_secs().min(i64::MAX as u64) as _,
        tv_nsec: d.subsec_nanos() as _,
    }
}

fn wait_child_with_timeout(
    child: &mut std::process::Child,
    timeout: Duration,
    sig_fd: Option<BorrowedFd<'_>>,
) -> WaitOutcome {
    let deadline = Instant::now() + timeout;
    if let Ok(pidfd) = pidfd_open(Pid::from_child(child), PidfdFlags::empty()) {
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return WaitOutcome::Exited(status.success()),
                Ok(None) => {}
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return WaitOutcome::TimedOut;
                }
            }
            let now = Instant::now();
            if now >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return WaitOutcome::TimedOut;
            }
            let ts = duration_to_timespec(deadline.saturating_duration_since(now));
            let rc = if let Some(sfd) = sig_fd {
                let mut pfds = [
                    PollFd::from_borrowed_fd(pidfd.as_fd(), PollFlags::IN),
                    PollFd::from_borrowed_fd(sfd, PollFlags::IN),
                ];
                let res = rustix_poll(&mut pfds, Some(&ts));
                if res.is_ok()
                    && pfds[1].revents().intersects(
                        PollFlags::IN | PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL,
                    )
                {
                    let _ = child.kill();
                    let _ = child.wait();
                    return WaitOutcome::Signaled;
                }
                res
            } else {
                let mut pfds = [PollFd::from_borrowed_fd(pidfd.as_fd(), PollFlags::IN)];
                rustix_poll(&mut pfds, Some(&ts))
            };
            match rc {
                Ok(0) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return WaitOutcome::TimedOut;
                }
                Ok(_) => {}
                Err(Errno::INTR) => continue,
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return WaitOutcome::TimedOut;
                }
            }
        }
    }

    // Fallback if pidfd_open is unavailable on the host kernel.
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return WaitOutcome::Exited(status.success()),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return WaitOutcome::TimedOut;
                }
                if let Some(sfd) = sig_fd {
                    let step = deadline
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(20));
                    let ts = duration_to_timespec(step);
                    let mut pfds = [PollFd::from_borrowed_fd(sfd, PollFlags::IN)];
                    if let Ok(n) = rustix_poll(&mut pfds, Some(&ts))
                        && n > 0
                        && pfds[0].revents().intersects(
                            PollFlags::IN | PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL,
                        )
                    {
                        let _ = child.kill();
                        let _ = child.wait();
                        return WaitOutcome::Signaled;
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return WaitOutcome::TimedOut;
            }
        }
    }
}

fn handle_selection(
    conn: &Connection,
    offer: zwlr_data_control_offer_v1::ZwlrDataControlOfferV1,
    mimes: &[String],
    sig_fd: Option<BorrowedFd<'_>>,
) -> (bool, bool) {
    let mut signaled = false;
    let result = if mimes.iter().any(|m| m == PASSWORD_HINT_MIME)
        && should_skip_password_hint(conn, &offer)
    {
        false
    } else {
        let targets = select_mimes(mimes);
        let mut stored_any = false;
        for mime in targets {
            let Ok((read_fd, write_fd)) = pipe_cloexec() else {
                continue;
            };
            offer.receive(mime, write_fd.as_fd());
            let flush_res = conn.flush();
            drop(write_fd);
            if flush_res.is_err() {
                continue;
            }
            let mut cmd = Command::new("cliphist");
            cmd.arg("store")
                .stdin(Stdio::from(read_fd))
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            // SAFETY: `sigemptyset`, `sigaddset`, and `pthread_sigmask` are async-signal-safe in pre_exec.
            unsafe {
                cmd.pre_exec(|| {
                    let mut mask: libc::sigset_t = std::mem::zeroed();
                    if libc::sigemptyset(&raw mut mask) == 0
                        && libc::sigaddset(&raw mut mask, libc::SIGTERM) == 0
                        && libc::sigaddset(&raw mut mask, libc::SIGINT) == 0
                        && libc::pthread_sigmask(
                            libc::SIG_UNBLOCK,
                            &raw const mask,
                            std::ptr::null_mut(),
                        ) != 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let Ok(mut child) = cmd.spawn() else {
                continue;
            };
            match wait_child_with_timeout(&mut child, Duration::from_secs(10), sig_fd) {
                WaitOutcome::Exited(true) => stored_any = true,
                WaitOutcome::Exited(false) | WaitOutcome::TimedOut => {}
                WaitOutcome::Signaled => {
                    signaled = true;
                    break;
                }
            }
        }
        stored_any
    };

    offer.destroy();
    let _ = conn.flush();
    (result, signaled)
}

/// Watch Wayland clipboard changes via `zwlr_data_control_manager_v1` and store into `cliphist`.
#[must_use]
pub fn run_clip_watch() -> i32 {
    die_with_parent();
    let sig_fd_owner: Option<OwnedFd> = open_term_signalfd_owned();
    let sig_fd = sig_fd_owner.as_ref().map(AsFd::as_fd);

    let Ok(conn) = Connection::connect_to_env() else {
        return 1;
    };
    let mut queue = conn.new_event_queue::<ClipState>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());

    let mut state = ClipState::new();
    if queue.roundtrip(&mut state).is_err() {
        state.destroy_all_offers();
        return 1;
    }

    let (Some(seat), Some(manager)) = (state.seat.clone(), state.manager.clone()) else {
        state.destroy_all_offers();
        return 1;
    };

    let device = manager.get_data_device(&seat, &qh, ());
    if queue.roundtrip(&mut state).is_err() {
        state.destroy_all_offers();
        device.destroy();
        manager.destroy();
        let _ = conn.flush();
        return 1;
    }

    let stdout = io::stdout();
    let mut exit_code = 0;

    loop {
        if queue.dispatch_pending(&mut state).is_err() || state.finished {
            exit_code = 1;
            break;
        }

        if let Some((offer, mimes)) = state.pending_selection.take() {
            let (stored, signaled) = handle_selection(&conn, offer, &mimes, sig_fd);
            if stored {
                let mut lock = stdout.lock();
                if writeln!(lock, "1").and_then(|()| lock.flush()).is_err() {
                    break;
                }
            }
            if signaled {
                break;
            }
        }

        if conn.flush().is_err() {
            exit_code = 1;
            break;
        }

        if let Some(guard) = queue.prepare_read() {
            let poll_res = if let Some(sfd) = sig_fd {
                let mut pfds = [
                    PollFd::from_borrowed_fd(guard.connection_fd(), PollFlags::IN),
                    PollFd::from_borrowed_fd(sfd, PollFlags::IN),
                ];
                let res = rustix_poll(&mut pfds, None);
                (res, pfds[0].revents(), Some(pfds[1].revents()))
            } else {
                let mut pfds = [PollFd::from_borrowed_fd(
                    guard.connection_fd(),
                    PollFlags::IN,
                )];
                let res = rustix_poll(&mut pfds, None);
                (res, pfds[0].revents(), None)
            };

            match poll_res {
                (Err(Errno::INTR), _, _) => {
                    drop(guard);
                    continue;
                }
                (Err(_), _, _) => {
                    drop(guard);
                    exit_code = 1;
                    break;
                }
                (Ok(_), _, Some(sig_revents))
                    if sig_revents.intersects(
                        PollFlags::IN | PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL,
                    ) =>
                {
                    drop(guard);
                    break;
                }
                (Ok(_), wl_revents, _)
                    if wl_revents.intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL) =>
                {
                    drop(guard);
                    exit_code = 1;
                    break;
                }
                (Ok(_), wl_revents, _) if wl_revents.contains(PollFlags::IN) => {
                    match guard.read() {
                        Ok(_) => {}
                        Err(WaylandError::Io(e)) if e.kind() == ErrorKind::WouldBlock => {}
                        Err(_) => {
                            exit_code = 1;
                            break;
                        }
                    }
                }
                (Ok(_), _, _) => {
                    drop(guard);
                }
            }
        }
    }

    state.destroy_all_offers();
    device.destroy();
    manager.destroy();
    let _ = conn.flush();
    exit_code
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_PENDING_OFFERS, OfferCache, WaitOutcome, pipe_cloexec, select_mimes,
        wait_child_with_timeout,
    };
    use std::os::fd::AsFd;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    fn vec_s(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn select_mimes_empty_and_plain_text() {
        assert!(select_mimes(&[]).is_empty());
        assert_eq!(
            select_mimes(&vec_s(&[
                "TEXT",
                "text/plain",
                "text/plain;charset=utf-8",
                "text/html",
            ])),
            vec_s(&["text/plain;charset=utf-8"])
        );
        assert_eq!(
            select_mimes(&vec_s(&["STRING", "UTF8_STRING"])),
            vec_s(&["UTF8_STRING"])
        );
    }

    #[test]
    fn select_mimes_image_skips_chrome_html_wrapper() {
        assert_eq!(
            select_mimes(&vec_s(&["text/html", "image/png"])),
            vec_s(&["image/png"])
        );
        assert_eq!(
            select_mimes(&vec_s(&["image/x-inkscape-svg", "image/webp", "image/png"])),
            vec_s(&["image/png"])
        );
        assert_eq!(
            select_mimes(&vec_s(&["image/x-inkscape-svg"])),
            vec_s(&["image/x-inkscape-svg"])
        );
    }

    #[test]
    fn select_mimes_keeps_both_image_and_plain_text() {
        assert_eq!(
            select_mimes(&vec_s(&[
                "text/html",
                "text/plain;charset=utf-8",
                "image/png",
            ])),
            vec_s(&["image/png", "text/plain;charset=utf-8"])
        );
    }

    #[test]
    fn select_mimes_falls_back_to_other_text_mime() {
        assert_eq!(
            select_mimes(&vec_s(&["x-special/gnome-copied-files", "text/uri-list"])),
            vec_s(&["text/uri-list"])
        );
    }

    #[test]
    fn wait_child_with_timeout_exits_times_out_and_cancels_on_sigfd() {
        let mut fast = Command::new("true")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        assert_eq!(
            wait_child_with_timeout(&mut fast, Duration::from_secs(2), None),
            WaitOutcome::Exited(true)
        );

        let mut slow = Command::new("sleep")
            .arg("5")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        assert_eq!(
            wait_child_with_timeout(&mut slow, Duration::from_millis(50), None),
            WaitOutcome::TimedOut
        );

        let (rfd, wfd) = pipe_cloexec().unwrap();
        let mut sleeper = Command::new("sleep")
            .arg("5")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            drop(wfd);
        });
        assert_eq!(
            wait_child_with_timeout(&mut sleeper, Duration::from_secs(5), Some(rfd.as_fd())),
            WaitOutcome::Signaled
        );
        t.join().unwrap();
    }

    #[test]
    fn offer_cache_stays_bounded_across_cycles_and_evictions() {
        let mut cache = OfferCache::<u64, u64>::new();
        let mut evicted = Vec::new();

        // Repeated DataOffer + Selection/PrimarySelection cycles must leave order empty.
        for id in 0..1000 {
            cache.insert(id, id, |v| evicted.push(v));
            assert_eq!(cache.remove(&id), Some(id));
        }
        assert!(cache.map.is_empty());
        assert!(cache.order.is_empty());
        assert!(evicted.is_empty());

        // Duplicate ID replaces old offer without duplicating order entries.
        cache.insert(42, 1, |v| evicted.push(v));
        cache.insert(42, 2, |v| evicted.push(v));
        assert_eq!(cache.map.len(), 1);
        assert_eq!(cache.order.len(), 1);
        assert_eq!(evicted, vec![1]);
        evicted.clear();
        assert_eq!(cache.remove(&42), Some(2));

        // Unselected offers are capped at MAX_PENDING_OFFERS.
        for id in 0..100 {
            cache.insert(id, id, |v| evicted.push(v));
        }
        assert_eq!(cache.map.len(), MAX_PENDING_OFFERS);
        assert_eq!(cache.order.len(), MAX_PENDING_OFFERS);
        assert_eq!(evicted.len(), 100 - MAX_PENDING_OFFERS);
    }
}
