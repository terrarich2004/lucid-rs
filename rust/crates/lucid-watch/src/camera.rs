//! `/dev/video*` open/close and `/dev` hotplug watcher (`watch-camera`).

use inotify::{EventMask, Inotify, WatchDescriptor, WatchMask};
use lucid_core::{die_with_parent, open_term_signalfd_owned};
use std::collections::{HashMap, HashSet};
use std::io::{self, ErrorKind, Write};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::time::{Duration, Instant};

const DEBOUNCE: Duration = Duration::from_millis(80);
const RETRY_DEV_WATCH: Duration = Duration::from_millis(500);

fn is_video_dev_name(name: &str) -> bool {
    name.starts_with("video") && name.len() > 5 && name[5..].bytes().all(|b| b.is_ascii_digit())
}

fn set_nonblocking(fd: libc::c_int) {
    // SAFETY: Standard `fcntl(F_GETFL)` / `fcntl(F_SETFL)` on a valid inotify fd.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
}

fn emit_event(tag: &str) -> bool {
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    if let Err(err) = writeln!(handle, "{tag}").and_then(|()| handle.flush())
        && err.kind() == ErrorKind::BrokenPipe
    {
        return false;
    }
    true
}

fn queue_tag(pending_emit: &mut Vec<&'static str>, tag: &'static str) {
    if !pending_emit.contains(&tag) {
        pending_emit.push(tag);
    }
}

fn remove_video_watch_by_name(
    inotify: &Inotify,
    watches: &mut HashMap<WatchDescriptor, String>,
    dev_name: &str,
) {
    let stale: Vec<WatchDescriptor> = watches
        .iter()
        .filter(|(_, n)| n.as_str() == dev_name)
        .map(|(wd, _)| wd.clone())
        .collect();
    for wd in stale {
        watches.remove(&wd);
        let _ = inotify.watches().remove(wd);
    }
}

fn add_video_watch(
    inotify: &Inotify,
    watches: &mut HashMap<WatchDescriptor, String>,
    dev_dir: &Path,
    dev_name: &str,
) {
    if watches.values().any(|n| n == dev_name) {
        return;
    }
    let full = dev_dir.join(dev_name);
    if let Ok(wd) = inotify.watches().add(
        &full,
        WatchMask::OPEN
            | WatchMask::CLOSE_WRITE
            | WatchMask::CLOSE_NOWRITE
            | WatchMask::DELETE_SELF,
    ) {
        watches.insert(wd, dev_name.to_owned());
    }
}

fn sync_camera_watches(
    inotify: &Inotify,
    dev_dir: &Path,
    dev_wd: &mut Option<WatchDescriptor>,
    video_wds: &mut HashMap<WatchDescriptor, String>,
) {
    if dev_wd.is_none()
        && let Ok(wd) = inotify.watches().add(
            dev_dir,
            WatchMask::CREATE
                | WatchMask::DELETE
                | WatchMask::MOVED_FROM
                | WatchMask::MOVED_TO
                | WatchMask::DELETE_SELF
                | WatchMask::MOVE_SELF,
        )
    {
        *dev_wd = Some(wd);
    }

    let mut live_names = HashSet::new();
    if let Ok(entries) = std::fs::read_dir(dev_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if is_video_dev_name(&s) {
                live_names.insert(s.into_owned());
            }
        }
    }

    let stale_wds: Vec<WatchDescriptor> = video_wds
        .iter()
        .filter(|(_, n)| !live_names.contains(*n))
        .map(|(wd, _)| wd.clone())
        .collect();
    for wd in stale_wds {
        video_wds.remove(&wd);
        let _ = inotify.watches().remove(wd);
    }

    for name in &live_names {
        add_video_watch(inotify, video_wds, dev_dir, name);
    }
}

/// Entrypoint for `lucid-rs watch-camera`.
pub fn run_watch_camera() -> i32 {
    die_with_parent();
    let Ok(mut inotify) = Inotify::init() else {
        return 1;
    };
    set_nonblocking(inotify.as_raw_fd());

    let dev_dir = Path::new("/dev");
    let mut dev_wd: Option<WatchDescriptor> = None;
    let mut video_wds: HashMap<WatchDescriptor, String> = HashMap::new();
    sync_camera_watches(&inotify, dev_dir, &mut dev_wd, &mut video_wds);
    if dev_wd.is_none() {
        return 1;
    }

    let sig_fd = open_term_signalfd_owned();
    let sig_raw = sig_fd.as_ref().map_or(-1, AsRawFd::as_raw_fd);
    let nfds = if sig_raw >= 0 { 2 } else { 1 };

    let mut buf = [0u8; 4096];
    let mut pending_emit: Vec<&'static str> = Vec::new();
    let mut deadline: Option<Instant> = None;

    loop {
        let mut pfds = [
            libc::pollfd {
                fd: inotify.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: sig_raw,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let timeout_ms: libc::c_int = match deadline {
            Some(dl) => dl
                .saturating_duration_since(Instant::now())
                .as_millis()
                .min(libc::c_int::MAX as u128) as libc::c_int,
            None => -1,
        };

        // SAFETY: `pfds` points to `nfds` valid `pollfd` structs.
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, timeout_ms) };
        if rc < 0 {
            if io::Error::last_os_error().kind() == ErrorKind::Interrupted {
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
        if (pfds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0
            && (pfds[0].revents & libc::POLLIN) == 0
        {
            let Ok(new_ino) = Inotify::init() else {
                return 1;
            };
            set_nonblocking(new_ino.as_raw_fd());
            inotify = new_ino;
            dev_wd = None;
            video_wds.clear();
            sync_camera_watches(&inotify, dev_dir, &mut dev_wd, &mut video_wds);
            queue_tag(&mut pending_emit, "CHANGE");
            deadline = Some(Instant::now() + DEBOUNCE);
            continue;
        }

        if rc == 0 {
            deadline = None;
            if dev_wd.is_none() {
                sync_camera_watches(&inotify, dev_dir, &mut dev_wd, &mut video_wds);
                if dev_wd.is_none() {
                    deadline = Some(Instant::now() + RETRY_DEV_WATCH);
                }
            }
            for tag in pending_emit.drain(..) {
                if !emit_event(tag) {
                    return 0;
                }
            }
            continue;
        }

        if (pfds[0].revents & libc::POLLIN) != 0 {
            match inotify.read_events(&mut buf) {
                Ok(events) => {
                    let mut pending_add: Vec<String> = Vec::new();
                    let mut pending_del: Vec<String> = Vec::new();
                    let mut remove_wds: Vec<WatchDescriptor> = Vec::new();
                    let mut need_resync = false;
                    let mut saw_event = false;

                    for ev in events {
                        saw_event = true;
                        if ev.mask.contains(EventMask::Q_OVERFLOW) {
                            if let Some(wd) = dev_wd.take() {
                                let _ = inotify.watches().remove(wd);
                            }
                            for wd in video_wds.keys().cloned().collect::<Vec<_>>() {
                                let _ = inotify.watches().remove(wd);
                            }
                            video_wds.clear();
                            need_resync = true;
                            queue_tag(&mut pending_emit, "CHANGE");
                            continue;
                        }
                        if dev_wd.as_ref() == Some(&ev.wd) {
                            if ev.mask.intersects(
                                EventMask::DELETE_SELF | EventMask::MOVE_SELF | EventMask::IGNORED,
                            ) {
                                if !ev.mask.contains(EventMask::IGNORED)
                                    && let Some(wd) = dev_wd.take()
                                {
                                    let _ = inotify.watches().remove(wd);
                                } else {
                                    dev_wd = None;
                                }
                                need_resync = true;
                                continue;
                            }
                            if let Some(name) = ev.name.and_then(|n| n.to_str())
                                && is_video_dev_name(name)
                            {
                                if ev.mask.intersects(EventMask::CREATE | EventMask::MOVED_TO) {
                                    pending_add.push(name.to_owned());
                                    queue_tag(&mut pending_emit, "CREATE");
                                } else if ev
                                    .mask
                                    .intersects(EventMask::DELETE | EventMask::MOVED_FROM)
                                {
                                    pending_del.push(name.to_owned());
                                    queue_tag(&mut pending_emit, "DELETE");
                                }
                            }
                        } else if video_wds.contains_key(&ev.wd) {
                            if ev
                                .mask
                                .intersects(EventMask::IGNORED | EventMask::DELETE_SELF)
                            {
                                remove_wds.push(ev.wd.clone());
                            } else if ev.mask.contains(EventMask::OPEN) {
                                queue_tag(&mut pending_emit, "OPEN");
                            } else if ev
                                .mask
                                .intersects(EventMask::CLOSE_WRITE | EventMask::CLOSE_NOWRITE)
                            {
                                queue_tag(&mut pending_emit, "CLOSE");
                            }
                        }
                    }

                    for wd in remove_wds {
                        video_wds.remove(&wd);
                    }
                    for name in pending_del {
                        remove_video_watch_by_name(&inotify, &mut video_wds, &name);
                    }
                    for name in pending_add {
                        remove_video_watch_by_name(&inotify, &mut video_wds, &name);
                        add_video_watch(&inotify, &mut video_wds, dev_dir, &name);
                    }
                    if need_resync {
                        sync_camera_watches(&inotify, dev_dir, &mut dev_wd, &mut video_wds);
                    }
                    if saw_event {
                        let delay = if dev_wd.is_none() && pending_emit.is_empty() {
                            RETRY_DEV_WATCH
                        } else {
                            DEBOUNCE
                        };
                        deadline = Some(Instant::now() + delay);
                    }
                }
                Err(err)
                    if err.kind() == ErrorKind::WouldBlock
                        || err.kind() == ErrorKind::Interrupted => {}
                Err(_) => return 1,
            }
        }
    }
}

/// Entrypoint for `lucid-rs camera-holders`.
pub fn run_camera_holders() -> i32 {
    let Ok(procs) = std::fs::read_dir(Path::new("/proc")) else {
        return 1;
    };
    let stdout = io::stdout();
    let mut out = stdout.lock();
    for entry in procs.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.is_empty() || !name_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let pid_dir = entry.path();
        let Ok(fds) = std::fs::read_dir(pid_dir.join("fd")) else {
            continue;
        };
        let mut holds_video = false;
        for fd_entry in fds.flatten() {
            if let Ok(target) = std::fs::read_link(fd_entry.path())
                && target.to_string_lossy().starts_with("/dev/video")
            {
                holds_video = true;
                break;
            }
        }
        if holds_video && let Ok(comm) = std::fs::read_to_string(pid_dir.join("comm")) {
            let trimmed = comm.trim();
            if !trimmed.is_empty()
                && let Err(err) = writeln!(out, "{trimmed}")
            {
                return if err.kind() == ErrorKind::BrokenPipe {
                    0
                } else {
                    1
                };
            }
        }
    }
    if let Err(err) = out.flush() {
        return if err.kind() == ErrorKind::BrokenPipe {
            0
        } else {
            1
        };
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_only_numbered_video_devices() {
        assert!(is_video_dev_name("video0"));
        assert!(is_video_dev_name("video12"));
        assert!(!is_video_dev_name("video"));
        assert!(!is_video_dev_name("video0a"));
        assert!(!is_video_dev_name("audio0"));
    }

    #[test]
    fn sync_camera_watches_tracks_creation_removal_and_resync() {
        let tmp = std::env::temp_dir().join(format!("lucid-cam-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("video0"), b"").unwrap();
        std::fs::write(tmp.join("audio0"), b"").unwrap();

        let inotify = Inotify::init().unwrap();
        let mut dev_wd = None;
        let mut video_wds = HashMap::new();
        sync_camera_watches(&inotify, &tmp, &mut dev_wd, &mut video_wds);
        assert!(dev_wd.is_some());
        assert_eq!(video_wds.len(), 1);
        assert!(video_wds.values().any(|n| n == "video0"));

        // Add video1 and remove video0, then resync (as on Q_OVERFLOW).
        std::fs::write(tmp.join("video1"), b"").unwrap();
        std::fs::remove_file(tmp.join("video0")).unwrap();
        sync_camera_watches(&inotify, &tmp, &mut dev_wd, &mut video_wds);
        assert_eq!(video_wds.len(), 1);
        assert!(video_wds.values().any(|n| n == "video1"));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
