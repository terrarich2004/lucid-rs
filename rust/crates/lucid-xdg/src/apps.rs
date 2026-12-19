//! Fast XDG desktop application scanner (`app-scan`) and `inotify` watcher (`app-watch`)
//! replacing the 20s `find`/`awk` polling loop in `Dock.qml`.

use inotify::{EventMask, Inotify, WatchDescriptor, WatchMask};
use lucid_core::{die_with_parent, open_term_signalfd_owned};
use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, BufWriter, ErrorKind, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn strip_exec_placeholders(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b' ' && i + 2 < b.len() && b[i + 1] == b'%' && b[i + 2].is_ascii_alphabetic() {
            i += 3;
        } else if b[i] == b'%' && i + 1 < b.len() && b[i + 1].is_ascii_alphabetic() {
            i += 2;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    while let Some(&last) = out.last() {
        if last == b' ' || last == b'\t' {
            out.pop();
        } else {
            break;
        }
    }
    String::from_utf8(out).unwrap_or_default()
}

fn clean_field(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for ch in v.chars() {
        match ch {
            '|' => out.push(' '),
            '\r' => {}
            _ => out.push(ch),
        }
    }
    out
}

fn in_de(lst: &str, desktop_env: &str) -> bool {
    for item in lst.split(';') {
        if item.is_empty() {
            continue;
        }
        if desktop_env.split(':').any(|de| de == item) {
            return true;
        }
    }
    false
}

/// Verified via `rust-anything` (`wave12-helpers-rs`, `parse_desktop_entry`, 1051/1051 cases +
/// 58/58 byte-for-byte parity with `Dock.qml` awk): parse one `.desktop` file into the
/// pipe-delimited record consumed by `Dock.qml`'s launcher list.
#[must_use]
pub fn parse_desktop_entry(content: &str, base_name: &str, desktop_env: &str) -> String {
    let mut name = String::new();
    let mut icon = String::new();
    let mut ex = String::new();
    let mut kw = String::new();
    let mut generic_name = String::new();
    let mut com = String::new();
    let mut cats = String::new();
    let mut wm = String::new();
    let mut typ = String::new();
    let mut term = String::new();
    let mut only = String::new();
    let mut notin = String::new();
    let mut nodisp = false;
    let mut hidden = false;
    let mut insec = false;
    let mut actlist = String::new();
    let mut act = String::new();
    let mut act_names: HashMap<String, String> = HashMap::new();
    let mut act_execs: HashMap<String, String> = HashMap::new();

    for raw_line in content.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let stripped_left = line.trim_start_matches([' ', '\t']);
        if stripped_left.starts_with('[') {
            insec = line.starts_with("[Desktop Entry]");
            if let Some(rest) = line.strip_prefix("[Desktop Action ") {
                act = match rest.find(']') {
                    Some(idx) => rest[..idx].to_owned(),
                    None => rest.to_owned(),
                };
            } else {
                act.clear();
            }
            continue;
        }

        if !act.is_empty() {
            if let Some(val) = line.strip_prefix("Name=") {
                act_names
                    .entry(act.clone())
                    .or_insert_with(|| val.to_owned());
                continue;
            }
            if let Some(val) = line.strip_prefix("Exec=") {
                act_execs
                    .entry(act.clone())
                    .or_insert_with(|| val.to_owned());
                continue;
            }
        }

        if !insec {
            continue;
        }

        if actlist.is_empty()
            && let Some(val) = line.strip_prefix("Actions=")
        {
            actlist = val.to_owned();
        }
        if name.is_empty()
            && let Some(val) = line.strip_prefix("Name=")
        {
            name = val.to_owned();
        }
        if icon.is_empty()
            && let Some(val) = line.strip_prefix("Icon=")
        {
            icon = val.to_owned();
        }
        if ex.is_empty()
            && let Some(val) = line.strip_prefix("Exec=")
        {
            ex = val.to_owned();
        }
        if kw.is_empty()
            && let Some(val) = line.strip_prefix("Keywords=")
        {
            kw = val.replace(';', " ");
        }
        if generic_name.is_empty()
            && let Some(val) = line.strip_prefix("GenericName=")
        {
            generic_name = val.to_owned();
        }
        if com.is_empty()
            && let Some(val) = line.strip_prefix("Comment=")
        {
            com = val.to_owned();
        }
        if cats.is_empty()
            && let Some(val) = line.strip_prefix("Categories=")
        {
            cats = val.replace(';', " ");
        }
        if wm.is_empty()
            && let Some(val) = line.strip_prefix("StartupWMClass=")
        {
            wm = val.to_owned();
        }
        if typ.is_empty()
            && let Some(val) = line.strip_prefix("Type=")
        {
            typ = val.to_owned();
        }
        if term.is_empty()
            && let Some(val) = line.strip_prefix("Terminal=")
        {
            term = val.to_owned();
        }
        if only.is_empty()
            && let Some(val) = line.strip_prefix("OnlyShowIn=")
        {
            only = val.to_owned();
        }
        if notin.is_empty()
            && let Some(val) = line.strip_prefix("NotShowIn=")
        {
            notin = val.to_owned();
        }
        if line.starts_with("NoDisplay=true") {
            nodisp = true;
        }
        if line.starts_with("Hidden=true") {
            hidden = true;
        }
    }

    let n = clean_field(&name);
    let mut e = clean_field(&ex);
    if nodisp || hidden {
        return String::new();
    }
    if !typ.is_empty() && typ != "Application" {
        return String::new();
    }
    if !only.is_empty() && !in_de(&only, desktop_env) {
        return String::new();
    }
    if !notin.is_empty() && in_de(&notin, desktop_env) {
        return String::new();
    }
    if n.is_empty() || e.is_empty() {
        return String::new();
    }

    e = strip_exec_placeholders(&e);
    if term == "true" {
        e = format!("kitty -e {e}");
    }

    let mut actions_out: Vec<String> = Vec::new();
    for act_id in actlist.split(';') {
        if act_id.is_empty() {
            continue;
        }
        let (Some(an), Some(ae_raw)) = (act_names.get(act_id), act_execs.get(act_id)) else {
            continue;
        };
        let mut ae = strip_exec_placeholders(&clean_field(ae_raw));
        if ae.is_empty() {
            continue;
        }
        if term == "true" {
            ae = format!("kitty -e {ae}");
        }
        actions_out.push(format!("{}\x1f{}", clean_field(an), ae));
    }

    let al = actions_out.join("\x1e");
    let desc = if !com.is_empty() { &com } else { &generic_name };
    let search_extra = clean_field(&format!("{kw} {generic_name} {com} {cats}"));
    format!(
        "{n}|{}|{search_extra}|{e}|{}|{base_name}|{al}|{}|{}",
        clean_field(&icon),
        clean_field(&wm),
        clean_field(desc),
        clean_field(&cats)
    )
}

fn xdg_application_dirs() -> Vec<PathBuf> {
    let home = crate::home_dir();
    vec![
        home.join(".local/share/applications"),
        home.join(".local/share/flatpak/exports/share/applications"),
        PathBuf::from("/var/lib/flatpak/exports/share/applications"),
        PathBuf::from("/usr/local/share/applications"),
        PathBuf::from("/usr/share/applications"),
        PathBuf::from("/var/lib/snapd/desktop/applications"),
    ]
}

/// Entrypoint for `lucid-rs app-scan`.
pub fn run_app_scan() -> i32 {
    let desktop_env = env::var("XDG_CURRENT_DESKTOP")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Hyprland".to_owned());

    let mut seen_names: HashSet<OsString> = HashSet::new();
    let stdout = io::stdout();
    let mut out = BufWriter::new(stdout.lock());

    for dir in xdg_application_dirs() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let fname = entry.file_name();
            let fname_str = fname.to_string_lossy();
            let Some(stem) = fname_str.strip_suffix(".desktop") else {
                continue;
            };
            if !seen_names.insert(fname.clone()) {
                continue;
            }
            let Ok(bytes) = fs::read(entry.path()) else {
                continue;
            };
            let content = String::from_utf8_lossy(&bytes);
            let row = parse_desktop_entry(&content, stem, &desktop_env);
            if !row.is_empty()
                && let Err(err) = writeln!(out, "{row}")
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

fn find_nearest_existing_ancestor(path: &Path) -> Option<PathBuf> {
    let mut cur = path.parent();
    while let Some(p) = cur {
        if p.is_dir() {
            return Some(p.to_path_buf());
        }
        cur = p.parent();
    }
    None
}

#[derive(Default)]
struct AppWatchState {
    targets: HashMap<PathBuf, WatchDescriptor>,
    ancestors: HashMap<PathBuf, WatchDescriptor>,
    wd_to_role: HashMap<WatchDescriptor, bool>,
}

impl AppWatchState {
    fn clear(&mut self, inotify: &Inotify) {
        for wd in self.wd_to_role.keys() {
            let _ = inotify.watches().remove(wd.clone());
        }
        self.targets.clear();
        self.ancestors.clear();
        self.wd_to_role.clear();
    }

    fn remove_by_wd(
        &mut self,
        inotify: &Inotify,
        wd: &WatchDescriptor,
        already_ignored: bool,
    ) -> Option<bool> {
        let is_target = self.wd_to_role.remove(wd)?;
        self.targets.retain(|_, w| w != wd);
        self.ancestors.retain(|_, w| w != wd);
        if !already_ignored {
            let _ = inotify.watches().remove(wd.clone());
        }
        Some(is_target)
    }
}

fn sync_app_watches(inotify: &Inotify, dirs: &[PathBuf], state: &mut AppWatchState) -> bool {
    let target_mask = WatchMask::CREATE
        | WatchMask::DELETE
        | WatchMask::MOVED_FROM
        | WatchMask::MOVED_TO
        | WatchMask::CLOSE_WRITE
        | WatchMask::DELETE_SELF
        | WatchMask::MOVE_SELF;
    let ancestor_mask =
        WatchMask::CREATE | WatchMask::MOVED_TO | WatchMask::DELETE_SELF | WatchMask::MOVE_SELF;

    let mut desired_targets: HashSet<PathBuf> = HashSet::new();
    let mut missing_dirs: Vec<&PathBuf> = Vec::new();
    for d in dirs {
        if d.is_dir() {
            desired_targets.insert(d.clone());
        } else {
            missing_dirs.push(d);
        }
    }

    let mut desired_ancestors: HashSet<PathBuf> = HashSet::new();
    for d in missing_dirs {
        if let Some(anc) = find_nearest_existing_ancestor(d)
            && !desired_targets.contains(&anc)
        {
            desired_ancestors.insert(anc);
        }
    }

    let stale_targets: Vec<PathBuf> = state
        .targets
        .keys()
        .filter(|p| !desired_targets.contains(*p))
        .cloned()
        .collect();
    for p in stale_targets {
        if let Some(wd) = state.targets.remove(&p)
            && !state.targets.values().any(|w| w == &wd)
            && !state.ancestors.values().any(|w| w == &wd)
        {
            state.wd_to_role.remove(&wd);
            let _ = inotify.watches().remove(wd);
        }
    }

    let stale_ancestors: Vec<PathBuf> = state
        .ancestors
        .keys()
        .filter(|p| !desired_ancestors.contains(*p))
        .cloned()
        .collect();
    for p in stale_ancestors {
        if let Some(wd) = state.ancestors.remove(&p)
            && !state.targets.values().any(|w| w == &wd)
            && !state.ancestors.values().any(|w| w == &wd)
        {
            state.wd_to_role.remove(&wd);
            let _ = inotify.watches().remove(wd);
        }
    }

    let mut added_target = false;
    for dir in desired_targets {
        if !state.targets.contains_key(&dir)
            && let Ok(wd) = inotify.watches().add(&dir, target_mask)
        {
            state.wd_to_role.insert(wd.clone(), true);
            state.targets.insert(dir, wd);
            added_target = true;
        }
    }

    for anc in desired_ancestors {
        if !state.ancestors.contains_key(&anc)
            && let Ok(wd) = inotify.watches().add(&anc, ancestor_mask)
        {
            state.wd_to_role.entry(wd.clone()).or_insert(false);
            state.ancestors.insert(anc, wd);
        }
    }

    added_target
}

/// Entrypoint for `lucid-rs app-watch`.
pub fn run_app_watch() -> i32 {
    die_with_parent();

    let Ok(mut inotify) = Inotify::init() else {
        return 1;
    };
    let dirs = xdg_application_dirs();
    let mut state = AppWatchState::default();
    let _ = sync_app_watches(&inotify, &dirs, &mut state);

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
    let debounce = Duration::from_millis(500);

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
        if (pfds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0
            && (pfds[0].revents & libc::POLLIN) == 0
        {
            return 1;
        }

        if rc == 0 {
            deadline = None;
            let _ = sync_app_watches(&inotify, &dirs, &mut state);
            let stdout = io::stdout();
            let mut lock = stdout.lock();
            if let Err(err) = writeln!(lock, "changed").and_then(|()| lock.flush()) {
                return if err.kind() == ErrorKind::BrokenPipe {
                    0
                } else {
                    1
                };
            }
            continue;
        }

        if (pfds[0].revents & libc::POLLIN) != 0 {
            match inotify.read_events(&mut buf) {
                Ok(events) => {
                    let mut relevant = false;
                    let mut need_resync = false;
                    for ev in events {
                        if ev.mask.contains(EventMask::Q_OVERFLOW) {
                            state.clear(&inotify);
                            need_resync = true;
                            relevant = true;
                            continue;
                        }
                        if ev.mask.intersects(
                            EventMask::IGNORED
                                | EventMask::DELETE_SELF
                                | EventMask::MOVE_SELF
                                | EventMask::UNMOUNT,
                        ) {
                            let ignored = ev.mask.contains(EventMask::IGNORED);
                            if state.remove_by_wd(&inotify, &ev.wd, ignored) == Some(true) {
                                relevant = true;
                            }
                            need_resync = true;
                            continue;
                        }
                        match state.wd_to_role.get(&ev.wd).copied() {
                            Some(true)
                                if ev
                                    .name
                                    .and_then(|n| n.to_str())
                                    .is_some_and(|s| s.ends_with(".desktop")) =>
                            {
                                relevant = true;
                            }
                            Some(false)
                                if ev.mask.intersects(EventMask::CREATE | EventMask::MOVED_TO) =>
                            {
                                need_resync = true;
                            }
                            _ => {}
                        }
                    }
                    if need_resync && sync_app_watches(&inotify, &dirs, &mut state) {
                        relevant = true;
                    }
                    if relevant {
                        deadline = Some(Instant::now() + debounce);
                    }
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => {}
                Err(_) => return 1,
            }
            if (pfds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                return 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_desktop_entry_and_actions_accurately() {
        let content = "[Desktop Entry]\nName=htop\nExec=htop %f  \t\nTerminal=true\nType=Application\nActions=sys;\n\n[Desktop Action sys]\nName=System\nExec=htop -u root %F\n";
        assert_eq!(
            parse_desktop_entry(content, "htop", "Hyprland"),
            "htop||   |kitty -e htop||htop|System\x1fkitty -e htop -u root||"
        );
    }

    #[test]
    fn respects_only_show_in_and_nodisplay() {
        let kde_only = "[Desktop Entry]\nName=KWrite\nExec=kwrite\nOnlyShowIn=KDE;\n";
        assert_eq!(parse_desktop_entry(kde_only, "kwrite", "Hyprland"), "");
        let hidden = "[Desktop Entry]\nName=Hidden\nExec=foo\nNoDisplay=true\n";
        assert_eq!(parse_desktop_entry(hidden, "foo", "Hyprland"), "");
    }

    #[test]
    fn watches_recover_when_app_dir_deleted_and_recreated() {
        let tmp = tempfile::tempdir().unwrap();
        let app_dir = tmp.path().join("share/applications");
        let dirs = vec![app_dir.clone()];

        let mut inotify = Inotify::init().unwrap();
        let mut state = AppWatchState::default();
        assert!(!sync_app_watches(&inotify, &dirs, &mut state));
        assert!(state.targets.is_empty());
        assert!(state.ancestors.contains_key(tmp.path()));

        fs::create_dir_all(&app_dir).unwrap();
        assert!(sync_app_watches(&inotify, &dirs, &mut state));
        assert!(state.targets.contains_key(&app_dir));
        assert!(state.ancestors.is_empty());

        fs::remove_dir_all(tmp.path().join("share")).unwrap();
        let mut buf = [0u8; 4096];
        let _ = inotify.read_events(&mut buf);
        assert!(!sync_app_watches(&inotify, &dirs, &mut state));
        assert!(state.targets.is_empty());
        assert!(state.ancestors.contains_key(tmp.path()));
    }

    #[test]
    fn parses_crlf_identically_to_lf() {
        let lf = "\
[Desktop Entry]
Name=MyApp
Icon=myapp
Exec=myapp %U
Keywords=one;two;
GenericName=Editor
Comment=Edit files
Categories=Utility;TextEditor;
StartupWMClass=MyApp
Type=Application
Terminal=true
OnlyShowIn=Hyprland;
Actions=new;

[Desktop Action new]
Name=New Window
Exec=myapp --new %F
";
        let crlf = lf.replace('\n', "\r\n");
        assert_eq!(
            parse_desktop_entry(&crlf, "myapp", "Hyprland"),
            parse_desktop_entry(lf, "myapp", "Hyprland")
        );
        assert!(!parse_desktop_entry(&crlf, "myapp", "Hyprland").is_empty());

        let hidden_crlf = "[Desktop Entry]\r\nName=H\r\nExec=h\r\nNoDisplay=true\r\n";
        assert_eq!(parse_desktop_entry(hidden_crlf, "h", "Hyprland"), "");
    }
}
