//! Read-only mountinfo, statvfs, lsblk, hwmon temperature, and volume summary (`storage volumes`).

use crate::{env_dirs, realpath_str};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::HashMap;
use std::ffi::CString;
use std::fs;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn unescape_mount(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..i + 4]
                .iter()
                .all(|b| (b'0'..=b'7').contains(b))
        {
            let oct = std::str::from_utf8(&bytes[i + 1..i + 4]).unwrap_or("0");
            if let Ok(code) = u8::from_str_radix(oct, 8) {
                out.push(char::from(code));
                i += 4;
                continue;
            }
        }
        let Some(ch) = s.get(i..).and_then(|rest| rest.chars().next()) else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[derive(Clone)]
pub(crate) struct MountRow {
    pub(crate) dev_id: String,
    pub(crate) root: String,
    pub(crate) mount: String,
    pub(crate) opts: Vec<String>,
    pub(crate) fstype: String,
    pub(crate) source: String,
}

pub(crate) fn parse_mountinfo(text: &str) -> Vec<MountRow> {
    let mut rows = Vec::new();
    for line in text.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let a: Vec<&str> = left.split_whitespace().collect();
        let b: Vec<&str> = right.split_whitespace().collect();
        if a.len() < 6 || b.len() < 2 {
            continue;
        }
        rows.push(MountRow {
            dev_id: a[2].to_owned(),
            root: unescape_mount(a[3]),
            mount: unescape_mount(a[4]),
            opts: a[5].split(',').map(str::to_owned).collect(),
            fstype: b[0].to_owned(),
            source: unescape_mount(b[1]),
        });
    }
    rows
}

pub(crate) fn mountinfo() -> Vec<MountRow> {
    let Ok(text) = fs::read_to_string("/proc/self/mountinfo") else {
        return Vec::new();
    };
    parse_mountinfo(&text)
}

pub(crate) fn mount_of<'a>(path: &str, rows: &'a [MountRow]) -> Option<&'a MountRow> {
    let mut best: Option<&MountRow> = None;
    for r in rows {
        let m = r.mount.as_str();
        let trimmed = m.trim_end_matches('/');
        let is_prefix = !trimmed.is_empty()
            && path.starts_with(trimmed)
            && path.as_bytes().get(trimmed.len()) == Some(&b'/');
        if (path == m || (m == "/" && path.starts_with('/')) || is_prefix)
            && best.is_none_or(|b| m.chars().count() > b.mount.chars().count())
        {
            best = Some(r);
        }
    }
    best
}

#[derive(Clone, Copy, Default)]
pub(crate) struct StatVfs {
    pub(crate) size: u64,
    pub(crate) used: u64,
    pub(crate) avail: u64,
}

pub(crate) fn statvfs(path: &str) -> Option<StatVfs> {
    let c_path = CString::new(path).ok()?;
    // SAFETY: `libc::statvfs` expects a valid NUL-terminated path and a valid mutable `statvfs` struct.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut st) };
    if rc != 0 {
        return None;
    }
    let fr = if st.f_frsize > 0 {
        st.f_frsize
    } else {
        st.f_bsize
    };
    let size = st.f_blocks.saturating_mul(fr);
    let used = st.f_blocks.saturating_sub(st.f_bfree).saturating_mul(fr);
    let avail = st.f_bavail.saturating_mul(fr);
    Some(StatVfs { size, used, avail })
}

#[derive(Deserialize, Default, Clone)]
struct LsblkDev {
    name: Option<String>,
    kname: Option<String>,
    path: Option<String>,
    size: Option<u64>,
    #[serde(rename = "type")]
    kind: Option<String>,
    fstype: Option<String>,
    label: Option<String>,
    partlabel: Option<String>,
    mountpoints: Option<Vec<Option<String>>>,
    model: Option<String>,
    vendor: Option<String>,
    tran: Option<String>,
    rm: Option<Value>,
    hotplug: Option<Value>,
    rota: Option<Value>,
    children: Option<Vec<LsblkDev>>,
}

#[derive(Deserialize)]
struct LsblkOut {
    blockdevices: Option<Vec<LsblkDev>>,
}

const LSBLK_TIMEOUT: Duration = Duration::from_secs(3);

fn set_nonblocking(fd: libc::c_int) {
    // SAFETY: `fd` is an open pipe fd owned by `ChildStdout`/`ChildStderr`.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
}

fn drain_nonblocking(file: &mut impl Read, buf: &mut Vec<u8>) -> bool {
    let mut chunk = [0u8; 8192];
    loop {
        match file.read(&mut chunk) {
            Ok(0) => return true,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return false,
            Err(_) => return true,
        }
    }
}

fn poll_remaining_ms(deadline: Instant) -> Option<libc::c_int> {
    let rem = deadline.checked_duration_since(Instant::now())?;
    let ms = rem.as_millis();
    if ms == 0 {
        return Some(1);
    }
    Some(ms.min(libc::c_int::MAX as u128) as libc::c_int)
}

fn wait_exit_with_deadline(
    child: &mut std::process::Child,
    deadline: Instant,
) -> Option<std::process::ExitStatus> {
    if let Ok(Some(st)) = child.try_wait() {
        return Some(st);
    }

    // SAFETY: Linux `pidfd_open` with valid pid and flags 0 returns an OwnedFd-like fd or -1.
    let pidfd =
        unsafe { libc::syscall(libc::SYS_pidfd_open, child.id() as libc::pid_t, 0) } as libc::c_int;
    if pidfd >= 0 {
        let status = loop {
            if let Ok(Some(st)) = child.try_wait() {
                break Some(st);
            }
            let Some(timeout_ms) = poll_remaining_ms(deadline) else {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            };
            let mut pfd = libc::pollfd {
                fd: pidfd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `pfd` is a valid `pollfd` for `pidfd`.
            let rc = unsafe { libc::poll(&raw mut pfd, 1, timeout_ms) };
            if rc < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            if rc <= 0 {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        };
        // SAFETY: `pidfd` was opened above and is closed exactly once.
        unsafe { libc::close(pidfd) };
        return status;
    }

    loop {
        match child.try_wait() {
            Ok(Some(st)) => return Some(st),
            Ok(None) => {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                };
                std::thread::sleep(Duration::from_millis(1).min(rem));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn run_command_with_timeout(mut cmd: Command, timeout: Duration) -> Option<std::process::Output> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().ok()?;
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    if let Some(ref p) = stdout_pipe {
        set_nonblocking(p.as_raw_fd());
    }
    if let Some(ref p) = stderr_pipe {
        set_nonblocking(p.as_raw_fd());
    }

    let deadline = Instant::now() + timeout;
    let mut out_buf = Vec::new();
    let mut err_buf = Vec::new();
    let mut out_done = stdout_pipe.is_none();
    let mut err_done = stderr_pipe.is_none();

    while !out_done || !err_done {
        let Some(timeout_ms) = poll_remaining_ms(deadline) else {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        };

        let mut pfds = [
            libc::pollfd {
                fd: -1,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: -1,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let mut nfds: libc::nfds_t = 0;
        let mut out_idx = usize::MAX;
        let mut err_idx = usize::MAX;
        if !out_done && let Some(ref p) = stdout_pipe {
            out_idx = nfds as usize;
            pfds[out_idx].fd = p.as_raw_fd();
            nfds += 1;
        }
        if !err_done && let Some(ref p) = stderr_pipe {
            err_idx = nfds as usize;
            pfds[err_idx].fd = p.as_raw_fd();
            nfds += 1;
        }

        // SAFETY: `pfds` contains `nfds` valid `pollfd` entries.
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, timeout_ms) };
        if rc < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        if rc == 0 {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }

        if out_idx != usize::MAX
            && pfds[out_idx].revents != 0
            && let Some(ref mut p) = stdout_pipe
        {
            out_done = drain_nonblocking(p, &mut out_buf);
        }
        if err_idx != usize::MAX
            && pfds[err_idx].revents != 0
            && let Some(ref mut p) = stderr_pipe
        {
            err_done = drain_nonblocking(p, &mut err_buf);
        }
    }

    let status = wait_exit_with_deadline(&mut child, deadline)?;
    Some(std::process::Output {
        status,
        stdout: out_buf,
        stderr: err_buf,
    })
}

fn lsblk() -> Vec<LsblkDev> {
    let mut cmd = Command::new("lsblk");
    cmd.env("LC_ALL", "C").args([
        "-J",
        "-b",
        "-o",
        "NAME,KNAME,PATH,SIZE,TYPE,FSTYPE,LABEL,PARTLABEL,MOUNTPOINTS,MODEL,VENDOR,TRAN,RM,HOTPLUG,ROTA",
    ]);
    let Some(out) = run_command_with_timeout(cmd, LSBLK_TIMEOUT) else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    serde_json::from_slice::<LsblkOut>(&out.stdout)
        .ok()
        .and_then(|o| o.blockdevices)
        .unwrap_or_default()
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(true)) => true,
        Some(Value::String(s)) => s == "1",
        Some(Value::Number(n)) => n.as_i64() == Some(1),
        _ => false,
    }
}

fn collect_block_devices(block_dir: &Path) -> (Vec<String>, HashMap<PathBuf, Vec<String>>) {
    let mut blocks = Vec::new();
    let mut dev_map: HashMap<PathBuf, Vec<String>> = HashMap::new();
    let Ok(rd) = fs::read_dir(block_dir) else {
        return (blocks, dev_map);
    };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Ok(canon) = fs::canonicalize(entry.path().join("device")) {
            dev_map.entry(canon).or_default().push(name.clone());
        }
        blocks.push(name);
    }
    (blocks, dev_map)
}

fn temps_from(hwmon_dir: &Path, block_dir: &Path) -> HashMap<String, f64> {
    let mut out = HashMap::new();
    let Ok(hw) = fs::read_dir(hwmon_dir) else {
        return out;
    };
    let (blocks, dev_map) = collect_block_devices(block_dir);

    for entry in hw.flatten() {
        let p = entry.path();
        let Ok(name) = fs::read_to_string(p.join("name")) else {
            continue;
        };
        let name = name.trim();
        if name != "nvme" && name != "drivetemp" {
            continue;
        }
        let Ok(raw_t) = fs::read_to_string(p.join("temp1_input")) else {
            continue;
        };
        let Ok(t_mc) = raw_t.trim().parse::<i64>() else {
            continue;
        };
        let t = t_mc as f64 / 1000.0;
        let Ok(dev) = fs::canonicalize(p.join("device")) else {
            continue;
        };
        if name == "nvme" {
            let Some(ctrl) = dev.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            for b in &blocks {
                if let Some(idx) = b.rfind('n')
                    && b.starts_with("nvme")
                    && idx > 4
                    && b.get(4..idx)
                        .is_some_and(|s| s.bytes().all(|c| c.is_ascii_digit()))
                    && b.get(idx + 1..)
                        .is_some_and(|s| s.bytes().all(|c| c.is_ascii_digit()))
                    && b.get(..idx) == Some(ctrl)
                {
                    out.insert(b.clone(), t);
                }
            }
        } else if let Some(matched) = dev_map.get(&dev) {
            for b in matched {
                out.insert(b.clone(), t);
            }
        }
    }
    out
}

fn temps() -> HashMap<String, f64> {
    temps_from(Path::new("/sys/class/hwmon"), Path::new("/sys/block"))
}

fn is_python_isupper(s: &str) -> bool {
    let mut has_cased = false;
    for ch in s.chars() {
        if ch.is_lowercase() {
            return false;
        }
        if ch.is_uppercase() {
            has_cased = true;
        } else if ch.is_alphabetic() {
            let lo: String = ch.to_lowercase().collect();
            let hi: String = ch.to_uppercase().collect();
            if lo != hi {
                return false;
            }
        }
    }
    has_cased
}

fn python_title(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut word = String::new();
    let flush_word = |w: &mut String, dest: &mut String| {
        if w.is_empty() {
            return;
        }
        let lower = w.to_lowercase();
        let mut chars = lower.chars();
        if let Some(first) = chars.next() {
            dest.extend(first.to_uppercase());
            dest.push_str(chars.as_str());
        }
        w.clear();
    };
    for ch in s.chars() {
        let lo: String = ch.to_lowercase().collect();
        let hi: String = ch.to_uppercase().collect();
        if lo != hi {
            word.push(ch);
        } else {
            flush_word(&mut word, &mut out);
            out.push(ch);
        }
    }
    flush_word(&mut word, &mut out);
    out
}

fn pretty_label(label: &str) -> String {
    let text = label.trim().replace('_', " ");
    if text.is_empty() {
        return String::new();
    }
    if is_python_isupper(&text) {
        python_title(&text)
    } else {
        text
    }
}

fn volume_name(
    mount: &str,
    fstype: &str,
    label: &str,
    removable: bool,
    model: Option<&str>,
    home: &str,
) -> String {
    if mount == "/" {
        return "System".to_owned();
    }
    if mount == "/home" || mount == home {
        return "Home".to_owned();
    }
    if mount == "/efi"
        || mount == "/boot/efi"
        || (fstype == "vfat" && !removable && mount.starts_with("/boot"))
    {
        return "EFI".to_owned();
    }
    if mount == "/boot" {
        return "Boot".to_owned();
    }
    let nice = pretty_label(label);
    if !nice.is_empty() {
        return nice;
    }
    if removable && let Some(m) = model {
        let trimmed = m.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    let stripped = mount.trim_end_matches('/');
    let base = match stripped.rsplit_once('/') {
        Some((_, tail)) if !tail.is_empty() => tail,
        _ => {
            if stripped.is_empty() {
                mount
            } else {
                stripped
            }
        }
    };
    let mut chars = base.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
    }
}

#[derive(Serialize)]
struct VolumeEntry {
    mount: String,
    source: String,
    fstype: String,
    label: String,
    name: String,
    size: u64,
    used: u64,
    avail: u64,
    readonly: bool,
    removable: bool,
    disk: String,
    device: String,
    home: bool,
    root: bool,
}

#[derive(Serialize)]
struct PartEntry {
    name: Option<String>,
    path: Option<String>,
    size: u64,
    fstype: String,
    label: String,
    partlabel: String,
    mounts: Vec<String>,
    used: i64,
    avail: i64,
    fssize: i64,
}

#[derive(Serialize)]
struct DriveEntry {
    name: Option<String>,
    path: Option<String>,
    model: String,
    vendor: String,
    size: u64,
    tran: String,
    rota: bool,
    removable: bool,
    temp: Value,
    parts: Vec<PartEntry>,
}

#[derive(Serialize)]
struct VolumesOut {
    volumes: Vec<VolumeEntry>,
    drives: Vec<DriveEntry>,
    home: String,
}

fn collect_devs<'a>(
    d: &'a LsblkDev,
    disk: &'a LsblkDev,
    devs: &mut HashMap<String, (&'a LsblkDev, &'a LsblkDev)>,
) {
    if let Some(ref p) = d.path {
        devs.insert(p.clone(), (d, disk));
    }
    let kpath = format!("/dev/{}", d.kname.as_deref().unwrap_or(""));
    devs.insert(kpath, (d, disk));
    if let Some(ref kids) = d.children {
        for c in kids {
            collect_devs(c, disk, devs);
        }
    }
}

pub(crate) fn cmd_volumes() -> i32 {
    let (home, _, _, _, _) = env_dirs();
    let rows = mountinfo();
    let tree = lsblk();
    let mut devs: HashMap<String, (&LsblkDev, &LsblkDev)> = HashMap::new();
    let mut disks: Vec<&LsblkDev> = Vec::new();

    for d in &tree {
        let name = d.name.as_deref().unwrap_or("");
        if d.kind.as_deref() != Some("disk")
            || name.starts_with("zram")
            || name.starts_with("loop")
            || name.starts_with("ram")
        {
            continue;
        }
        disks.push(d);
        collect_devs(d, d, &mut devs);
    }

    let home_mount = mount_of(&home, &rows);
    let th = temps();
    let mut seen: HashMap<String, &MountRow> = HashMap::new();
    for r in &rows {
        let src = r.source.as_str();
        if !src.starts_with("/dev/") {
            continue;
        }
        let replace = match seen.get(src) {
            None => true,
            Some(prev) => {
                r.mount == "/"
                    || (prev.mount != "/" && r.mount.chars().count() < prev.mount.chars().count())
            }
        };
        if replace {
            seen.insert(src.to_owned(), r);
        }
    }

    let mut vols = Vec::new();
    for (src, r) in seen {
        if r.root.contains("snapshot") {
            continue;
        }
        let Some(sv) = statvfs(&r.mount) else {
            continue;
        };
        if sv.size == 0 {
            continue;
        }
        let found = devs
            .get(&src)
            .or_else(|| devs.get(&realpath_str(&src)))
            .copied();
        let (dev_opt, disk_opt) = match found {
            Some((d, dk)) => (Some(d), Some(dk)),
            None => (None, None),
        };
        let removable =
            disk_opt.is_some_and(|dk| truthy(dk.rm.as_ref()) || truthy(dk.hotplug.as_ref()));
        let label = dev_opt
            .and_then(|d| d.label.as_deref())
            .unwrap_or("")
            .to_owned();
        let model = disk_opt.and_then(|dk| dk.model.as_deref());
        let name = volume_name(&r.mount, &r.fstype, &label, removable, model, &home);
        let disk_name = disk_opt
            .and_then(|dk| dk.name.as_deref())
            .unwrap_or("")
            .to_owned();
        let dev_name = dev_opt
            .and_then(|d| d.name.as_deref())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                Path::new(&src)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            });
        let is_home = home_mount.is_some_and(|hm| hm.source == src);
        let is_root = r.mount == "/";
        vols.push(VolumeEntry {
            mount: r.mount.clone(),
            source: src,
            fstype: r.fstype.clone(),
            label,
            name,
            size: sv.size,
            used: sv.used,
            avail: sv.avail,
            readonly: r.opts.iter().any(|o| o == "ro"),
            removable,
            disk: disk_name,
            device: dev_name,
            home: is_home,
            root: is_root,
        });
    }
    vols.sort_by_key(|v| (!v.root, !v.home, v.removable, Reverse(v.size)));

    let mut drives = Vec::new();
    for disk in disks {
        let mut parts = Vec::new();
        for c in disk.children.as_deref().unwrap_or(&[]) {
            let mounts: Vec<String> = c
                .mountpoints
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .flatten()
                .filter(|m| !m.is_empty())
                .cloned()
                .collect();
            let sv = mounts
                .iter()
                .find(|m| m.starts_with('/'))
                .and_then(|m| statvfs(m));
            parts.push(PartEntry {
                name: c.name.clone(),
                path: c.path.clone(),
                size: c.size.unwrap_or(0),
                fstype: c.fstype.clone().unwrap_or_default(),
                label: pretty_label(c.label.as_deref().unwrap_or("")),
                partlabel: c.partlabel.clone().unwrap_or_default(),
                mounts,
                used: sv.map_or(-1, |s| i64::try_from(s.used).unwrap_or(i64::MAX)),
                avail: sv.map_or(-1, |s| i64::try_from(s.avail).unwrap_or(i64::MAX)),
                fssize: sv.map_or(-1, |s| i64::try_from(s.size).unwrap_or(i64::MAX)),
            });
        }
        let temp_val = disk
            .name
            .as_deref()
            .and_then(|n| th.get(n))
            .map(|t| json!(t))
            .unwrap_or(json!(-1));
        drives.push(DriveEntry {
            name: disk.name.clone(),
            path: disk.path.clone(),
            model: disk.model.as_deref().unwrap_or("").trim().to_owned(),
            vendor: disk.vendor.as_deref().unwrap_or("").trim().to_owned(),
            size: disk.size.unwrap_or(0),
            tran: disk.tran.clone().unwrap_or_default(),
            rota: truthy(disk.rota.as_ref()),
            removable: truthy(disk.rm.as_ref()) || truthy(disk.hotplug.as_ref()),
            temp: temp_val,
            parts,
        });
    }

    if let Ok(json) = serde_json::to_string(&VolumesOut {
        volumes: vols,
        drives,
        home,
    }) {
        println!("{json}");
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unescapes_octal_mount_paths_and_formats_labels() {
        assert_eq!(unescape_mount("/mnt/My\\040Drive"), "/mnt/My Drive");
        assert_eq!(pretty_label("MY_USB_DRIVE"), "My Usb Drive");
        assert_eq!(pretty_label("DataPartition"), "DataPartition");
    }

    #[test]
    fn lsblk_truthy_matches_boolean_or_one_only() {
        assert!(truthy(Some(&json!(true))));
        assert!(truthy(Some(&json!("1"))));
        assert!(truthy(Some(&json!(1))));
        assert!(!truthy(Some(&json!("0"))));
        assert!(!truthy(Some(&json!("true"))));
        assert!(!truthy(None));
    }

    #[test]
    fn unescape_mount_handles_utf8_and_trailing_backslash() {
        assert_eq!(
            unescape_mount("/mnt/Юникод\\040Dir\\134"),
            "/mnt/Юникод Dir\\"
        );
        assert_eq!(unescape_mount("/mnt/trail\\"), "/mnt/trail\\");
        assert_eq!(unescape_mount("/mnt/a\\011b"), "/mnt/a\tb");
    }

    #[test]
    fn parses_mountinfo_and_matches_longest_mount_prefix() {
        let sample = "\
22 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw\n\
35 22 259:3 / /home rw,relatime - ext4 /dev/nvme0n1p3 rw\n\
48 35 8:17 / /mnt/My\\040USB ro,nosuid - vfat /dev/sdb1 rw\n\
malformed line without separator\n";
        let rows = parse_mountinfo(sample);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[2].mount, "/mnt/My USB");
        assert_eq!(rows[2].opts, vec!["ro", "nosuid"]);

        assert_eq!(
            mount_of("/home/user/docs", &rows).map(|r| r.mount.as_str()),
            Some("/home")
        );
        assert_eq!(
            mount_of("/home2/data", &rows).map(|r| r.mount.as_str()),
            Some("/")
        );
        assert_eq!(
            mount_of("/mnt/My USB/file.txt", &rows).map(|r| r.source.as_str()),
            Some("/dev/sdb1")
        );
        assert!(mount_of("relative/path", &rows).is_none());
    }

    #[test]
    fn formats_volume_names_and_runs_statvfs_safely() {
        assert_eq!(
            volume_name("/", "ext4", "", false, None, "/home/u"),
            "System"
        );
        assert_eq!(
            volume_name("/home/u", "ext4", "", false, None, "/home/u"),
            "Home"
        );
        assert_eq!(
            volume_name("/boot/efi", "vfat", "", false, None, "/home/u"),
            "EFI"
        );
        assert_eq!(
            volume_name(
                "/run/media/u/disk",
                "exfat",
                "",
                true,
                Some("Samsung T7"),
                "/home/u"
            ),
            "Samsung T7"
        );
        assert_eq!(
            volume_name("/mnt/games", "ext4", "", false, None, "/home/u"),
            "Games"
        );
        assert!(statvfs("/").is_some_and(|st| st.size > 0));
        assert!(statvfs("/nonexistent_lucid_path_xyz\0").is_none());
    }

    #[test]
    fn temps_from_matches_nvme_and_drivetemp_via_precomputed_block_map() {
        use std::os::unix::fs::symlink;
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();
        let hwmon_dir = dir.path().join("hwmon");
        let block_dir = dir.path().join("block");
        let dev_nvme = dir.path().join("devices/nvme0");
        let dev_sata = dir.path().join("devices/ata1/target0/0:0:0:0");
        let dev_other = dir.path().join("devices/pci_gpu");

        fs::create_dir_all(&hwmon_dir).unwrap();
        fs::create_dir_all(block_dir.join("nvme0n1")).unwrap();
        fs::create_dir_all(block_dir.join("nvme0n2")).unwrap();
        fs::create_dir_all(block_dir.join("sda")).unwrap();
        fs::create_dir_all(block_dir.join("loop0")).unwrap();
        fs::create_dir_all(&dev_nvme).unwrap();
        fs::create_dir_all(&dev_sata).unwrap();
        fs::create_dir_all(&dev_other).unwrap();

        symlink(&dev_nvme, block_dir.join("nvme0n1/device")).unwrap();
        symlink(&dev_nvme, block_dir.join("nvme0n2/device")).unwrap();
        symlink(&dev_sata, block_dir.join("sda/device")).unwrap();

        let hw0 = hwmon_dir.join("hwmon0");
        fs::create_dir_all(&hw0).unwrap();
        fs::write(hw0.join("name"), "nvme\n").unwrap();
        fs::write(hw0.join("temp1_input"), "41500\n").unwrap();
        symlink(&dev_nvme, hw0.join("device")).unwrap();

        let hw1 = hwmon_dir.join("hwmon1");
        fs::create_dir_all(&hw1).unwrap();
        fs::write(hw1.join("name"), "drivetemp\n").unwrap();
        fs::write(hw1.join("temp1_input"), "36000\n").unwrap();
        symlink(&dev_sata, hw1.join("device")).unwrap();

        let hw2 = hwmon_dir.join("hwmon2");
        fs::create_dir_all(&hw2).unwrap();
        fs::write(hw2.join("name"), "amdgpu\n").unwrap();
        fs::write(hw2.join("temp1_input"), "55000\n").unwrap();
        symlink(&dev_other, hw2.join("device")).unwrap();

        let res = temps_from(&hwmon_dir, &block_dir);
        assert_eq!(res.get("nvme0n1"), Some(&41.5));
        assert_eq!(res.get("nvme0n2"), Some(&41.5));
        assert_eq!(res.get("sda"), Some(&36.0));
        assert_eq!(res.len(), 3);
    }

    #[test]
    fn run_command_with_timeout_drains_large_output_and_kills_slow_process() {
        let mut fast_cmd = Command::new("sh");
        fast_cmd.args([
            "-c",
            "dd if=/dev/zero bs=1024 count=200 2>/dev/null | tr '\\0' 'a'; printf 'err' >&2",
        ]);
        let out = run_command_with_timeout(fast_cmd, Duration::from_secs(2))
            .expect("fast large-output command should succeed without pipe deadlock");
        assert!(out.status.success());
        assert_eq!(out.stdout.len(), 200 * 1024);
        assert_eq!(out.stderr, b"err");

        let mut slow_cmd = Command::new("sh");
        slow_cmd.args(["-c", "sleep 5"]);
        let start = Instant::now();
        let timed_out = run_command_with_timeout(slow_cmd, Duration::from_millis(80));
        assert!(timed_out.is_none());
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
