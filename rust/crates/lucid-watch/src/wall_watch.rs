//! Wallpaper directory & current-wallpaper `inotify` watcher (`wall-watch`)
//! replacing the 30s `find`/`sort` shell timer in `Dock.qml`.

use inotify::{EventMask, Inotify, WatchDescriptor, WatchMask};
use lucid_core::{die_with_parent, open_term_signalfd_owned};
use serde_json::json;
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const WALLPAPER_EXTS: [&str; 4] = [".jpg", ".jpeg", ".png", ".webp"];

/// Verified via `rust-anything` (`wave12-helpers-rs`, `pick_first_wallpaper`, 1051/1051 cases):
/// select the lexicographically smallest image filename matching supported extensions.
#[must_use]
pub fn pick_first_wallpaper(filenames: Vec<String>) -> String {
    let mut matches: Vec<String> = filenames
        .into_iter()
        .filter(|name| {
            let lower = name.to_lowercase();
            WALLPAPER_EXTS.iter().any(|ext| lower.ends_with(ext))
        })
        .collect();
    if matches.is_empty() {
        return String::new();
    }
    matches.sort();
    matches.into_iter().next().unwrap_or_default()
}

fn scan_state(dir: &Path, current: &str) -> (bool, String) {
    let missing = !current.is_empty() && !Path::new(current).is_file();
    let mut names = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.path().is_file() {
                names.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
    }
    let best = pick_first_wallpaper(names);
    let first = if best.is_empty() {
        String::new()
    } else {
        dir.join(best).to_string_lossy().into_owned()
    };
    (missing, first)
}

fn emit_wall_state(missing: bool, first: &str) -> io::Result<()> {
    let line = json!({ "missing": missing, "first": first }).to_string();
    let stdout = io::stdout();
    let mut lock = stdout.lock();
    writeln!(lock, "{line}")?;
    lock.flush()
}

fn find_nearest_existing_ancestor(path: &Path) -> Option<PathBuf> {
    let mut cur = Some(path);
    while let Some(p) = cur {
        if p.is_dir() {
            return Some(p.to_path_buf());
        }
        cur = p.parent();
    }
    None
}

fn sync_watches(
    inotify: &Inotify,
    dir: &Path,
    current: &str,
    dir_wd: &mut Option<(PathBuf, WatchDescriptor)>,
    cur_wd: &mut Option<(PathBuf, WatchDescriptor)>,
) {
    let mask = WatchMask::CREATE
        | WatchMask::DELETE
        | WatchMask::MOVED_FROM
        | WatchMask::MOVED_TO
        | WatchMask::CLOSE_WRITE
        | WatchMask::DELETE_SELF
        | WatchMask::MOVE_SELF;

    let desired_dir = find_nearest_existing_ancestor(dir);
    if dir_wd.as_ref().map(|(p, _)| p) != desired_dir.as_ref() {
        if let Some((_, wd)) = dir_wd.take() {
            let _ = inotify.watches().remove(wd);
        }
        if let Some(target) = desired_dir
            && let Ok(wd) = inotify.watches().add(&target, mask)
        {
            *dir_wd = Some((target, wd));
        }
    }

    let cur_parent = if current.is_empty() {
        None
    } else {
        Path::new(current)
            .parent()
            .and_then(find_nearest_existing_ancestor)
            .filter(|p| Some(p.as_path()) != dir_wd.as_ref().map(|(dp, _)| dp.as_path()))
    };

    if cur_wd.as_ref().map(|(p, _)| p) != cur_parent.as_ref() {
        if let Some((_, wd)) = cur_wd.take() {
            let _ = inotify.watches().remove(wd);
        }
        if let Some(target) = cur_parent
            && let Ok(wd) = inotify.watches().add(&target, mask)
        {
            *cur_wd = Some((target, wd));
        }
    }
}

/// Entrypoint for `lucid-rs wall-watch <wallpaper_dir> [applied_wallpaper]`.
pub fn run_wall_watch(args: &[String]) -> i32 {
    die_with_parent();

    let Some(dir_str) = args.first() else {
        return 1;
    };
    let dir = Path::new(dir_str);
    let current = args.get(1).map(String::as_str).unwrap_or("");

    let mut last_state = scan_state(dir, current);
    if let Err(err) = emit_wall_state(last_state.0, &last_state.1) {
        return if err.kind() == ErrorKind::BrokenPipe {
            0
        } else {
            1
        };
    }

    let Ok(mut inotify) = Inotify::init() else {
        return 1;
    };
    let mut dir_wd = None;
    let mut cur_wd = None;
    sync_watches(&inotify, dir, current, &mut dir_wd, &mut cur_wd);

    let Some(sig_fd) = open_term_signalfd_owned() else {
        return 1;
    };

    let mut pfds = [
        libc::pollfd {
            fd: inotify.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: sig_fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
    ];

    let mut buf = [0u8; 4096];
    let mut deadline: Option<Instant> = None;
    let debounce = Duration::from_millis(300);

    loop {
        let timeout_ms: libc::c_int = match deadline {
            Some(dl) => {
                let rem = dl.saturating_duration_since(Instant::now());
                rem.as_millis().min(libc::c_int::MAX as u128) as libc::c_int
            }
            None => -1,
        };

        pfds[0].revents = 0;
        pfds[1].revents = 0;
        // SAFETY: `pfds` points to 2 valid `pollfd` structs.
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, timeout_ms) };
        if rc < 0 {
            if io::Error::last_os_error().kind() == ErrorKind::Interrupted {
                continue;
            }
            return 1;
        }

        if (pfds[1].revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0
        {
            return 0;
        }
        if (pfds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
            return 1;
        }

        if rc == 0 {
            deadline = None;
            sync_watches(&inotify, dir, current, &mut dir_wd, &mut cur_wd);
            let next_state = scan_state(dir, current);
            if next_state != last_state {
                last_state = next_state;
                if let Err(err) = emit_wall_state(last_state.0, &last_state.1) {
                    return if err.kind() == ErrorKind::BrokenPipe {
                        0
                    } else {
                        1
                    };
                }
            }
            continue;
        }

        if (pfds[0].revents & libc::POLLIN) != 0 {
            match inotify.read_events(&mut buf) {
                Ok(events) => {
                    let mut saw_event = false;
                    let mut need_resync = false;
                    for ev in events {
                        saw_event = true;
                        if ev.mask.contains(EventMask::Q_OVERFLOW) {
                            if let Some((_, wd)) = dir_wd.take() {
                                let _ = inotify.watches().remove(wd);
                            }
                            if let Some((_, wd)) = cur_wd.take() {
                                let _ = inotify.watches().remove(wd);
                            }
                            need_resync = true;
                            continue;
                        }
                        if ev.mask.intersects(
                            EventMask::IGNORED | EventMask::DELETE_SELF | EventMask::MOVE_SELF,
                        ) {
                            if dir_wd.as_ref().is_some_and(|(_, wd)| *wd == ev.wd)
                                && let Some((_, wd)) = dir_wd.take()
                            {
                                if !ev.mask.contains(EventMask::IGNORED) {
                                    let _ = inotify.watches().remove(wd);
                                }
                                need_resync = true;
                            }
                            if cur_wd.as_ref().is_some_and(|(_, wd)| *wd == ev.wd)
                                && let Some((_, wd)) = cur_wd.take()
                            {
                                if !ev.mask.contains(EventMask::IGNORED) {
                                    let _ = inotify.watches().remove(wd);
                                }
                                need_resync = true;
                            }
                        }
                    }
                    if need_resync {
                        sync_watches(&inotify, dir, current, &mut dir_wd, &mut cur_wd);
                    }
                    if saw_event {
                        deadline = Some(Instant::now() + debounce);
                    }
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => {}
                Err(_) => return 1,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_lexicographically_first_image_case_insensitively() {
        assert_eq!(
            pick_first_wallpaper(vec![
                "notes.txt".to_owned(),
                "Zebra.PNG".to_owned(),
                "alpha.jpg".to_owned(),
                "01.JPEG".to_owned(),
            ]),
            "01.JPEG"
        );
        assert_eq!(pick_first_wallpaper(vec!["readme.md".to_owned()]), "");
    }

    #[test]
    fn sync_watches_recovers_after_directory_delete_and_recreate() {
        let tmp =
            std::env::temp_dir().join(format!("lucid-wall-watch-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let walls = tmp.join("walls");
        fs::create_dir_all(&walls).unwrap();

        let inotify = Inotify::init().unwrap();
        let mut dir_wd = None;
        let mut cur_wd = None;
        let cur_file = walls.join("a.jpg");
        let cur_str = cur_file.to_string_lossy().into_owned();

        // Both dir and cur_parent exist and match -> only dir_wd should be registered.
        sync_watches(&inotify, &walls, &cur_str, &mut dir_wd, &mut cur_wd);
        assert_eq!(
            dir_wd.as_ref().map(|(p, _)| p.as_path()),
            Some(walls.as_path())
        );
        assert!(cur_wd.is_none());

        // Delete walls dir -> sync_watches falls back to nearest existing ancestor (`tmp`).
        fs::remove_dir_all(&walls).unwrap();
        sync_watches(&inotify, &walls, &cur_str, &mut dir_wd, &mut cur_wd);
        assert_eq!(
            dir_wd.as_ref().map(|(p, _)| p.as_path()),
            Some(tmp.as_path())
        );
        assert!(cur_wd.is_none());

        // Recreate walls dir -> sync_watches re-arms on `walls`.
        fs::create_dir_all(&walls).unwrap();
        sync_watches(&inotify, &walls, &cur_str, &mut dir_wd, &mut cur_wd);
        assert_eq!(
            dir_wd.as_ref().map(|(p, _)| p.as_path()),
            Some(walls.as_path())
        );

        let _ = fs::remove_dir_all(&tmp);
    }
}
