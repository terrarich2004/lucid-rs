use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::CStr;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Mutex;

pub(super) const ADMIN_GROUPS: [&str; 2] = ["wheel", "sudo"];

#[derive(Clone)]
pub(super) struct NssPasswd {
    pub(super) name: String,
    pub(super) uid: u32,
    pub(super) gid: u32,
    pub(super) gecos: String,
    pub(super) dir: String,
    pub(super) shell: String,
}

#[derive(Clone)]
pub(super) struct NssGroup {
    pub(super) name: String,
    pub(super) gid: u32,
    pub(super) members: Vec<String>,
}

static NSS_LOCK: Mutex<()> = Mutex::new(());

struct PwEntGuard;
impl Drop for PwEntGuard {
    fn drop(&mut self) {
        // SAFETY: Balances `libc::setpwent()` called immediately before constructing `PwEntGuard`.
        unsafe { libc::endpwent() };
    }
}

struct GrEntGuard;
impl Drop for GrEntGuard {
    fn drop(&mut self) {
        // SAFETY: Balances `libc::setgrent()` called immediately before constructing `GrEntGuard`.
        unsafe { libc::endgrent() };
    }
}

/// Convert a nullable C string pointer to an owned `String`.
///
/// # Safety
/// If `ptr` is non-null, it must point to a valid, NUL-terminated C string that remains
/// readable and unmodified for the duration of this call.
unsafe fn cstr_to_string(ptr: *const libc::c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: Caller guarantees `ptr` is a valid NUL-terminated C string.
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

pub(super) fn read_nss_passwd() -> Vec<NssPasswd> {
    let _lock = NSS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    // SAFETY: Guarded by `NSS_LOCK`; `PwEntGuard` guarantees `endpwent()` runs before unlock.
    unsafe {
        libc::setpwent();
        let _guard = PwEntGuard;
        loop {
            let pw = libc::getpwent();
            if pw.is_null() {
                break;
            }
            let r = &*pw;
            out.push(NssPasswd {
                name: cstr_to_string(r.pw_name),
                uid: r.pw_uid,
                gid: r.pw_gid,
                gecos: cstr_to_string(r.pw_gecos),
                dir: cstr_to_string(r.pw_dir),
                shell: cstr_to_string(r.pw_shell),
            });
        }
    }
    out
}

pub(super) fn read_nss_groups() -> Vec<NssGroup> {
    let _lock = NSS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    // SAFETY: Guarded by `NSS_LOCK`; `GrEntGuard` guarantees `endgrent()` runs before unlock.
    unsafe {
        libc::setgrent();
        let _guard = GrEntGuard;
        loop {
            let gr = libc::getgrent();
            if gr.is_null() {
                break;
            }
            let r = &*gr;
            let mut members = Vec::new();
            if !r.gr_mem.is_null() {
                let mut p = r.gr_mem;
                while !(*p).is_null() {
                    members.push(cstr_to_string(*p));
                    p = p.add(1);
                }
            }
            out.push(NssGroup {
                name: cstr_to_string(r.gr_name),
                gid: r.gr_gid,
                members,
            });
        }
    }
    out
}

pub(super) fn readable_file(path: &str) -> bool {
    !path.is_empty() && Path::new(path).is_file() && fs::File::open(path).is_ok()
}

pub(super) fn avatar_for(
    name: &str,
    icon_file: &str,
    home_by_name: &HashMap<&str, &str>,
) -> String {
    if readable_file(icon_file) {
        return icon_file.to_owned();
    }
    let acct = format!("/var/lib/AccountsService/icons/{name}");
    if readable_file(&acct) {
        return acct;
    }
    if let Some(&dir) = home_by_name.get(name)
        && !dir.is_empty()
    {
        for suffix in [".face", ".face.icon"] {
            let p = format!("{dir}/{suffix}");
            if readable_file(&p) {
                return p;
            }
        }
    }
    String::new()
}

pub(super) fn canon_shell(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let Some(base) = Path::new(path).file_name().and_then(|n| n.to_str()) else {
        return path.to_owned();
    };
    let cand = format!("/usr/bin/{base}");
    if cand != path
        && let (Ok(m1), Ok(m2)) = (fs::metadata(&cand), fs::metadata(path))
        && (m1.dev(), m1.ino()) == (m2.dev(), m2.ino())
    {
        return cand;
    }
    path.to_owned()
}

pub(super) fn read_shells() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(text) = fs::read_to_string("/etc/shells") {
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || !Path::new(line).exists() {
                continue;
            }
            let c = canon_shell(line);
            if !out.contains(&c) {
                out.push(c);
            }
        }
    }
    if out.is_empty() {
        vec!["/bin/bash".to_owned()]
    } else {
        out
    }
}

pub(super) fn groups_of(
    name: &str,
    pw_by_name: &HashMap<&str, &NssPasswd>,
    grp_by_gid: &HashMap<u32, &str>,
    groups: &[NssGroup],
) -> Vec<String> {
    let mut out = BTreeSet::new();
    if let Some(pw) = pw_by_name.get(name)
        && let Some(&gname) = grp_by_gid.get(&pw.gid)
    {
        out.insert(gname.to_owned());
    }
    for g in groups {
        if g.members.iter().any(|m| m == name) {
            out.insert(g.name.clone());
        }
    }
    out.into_iter().collect()
}

pub(super) fn all_offer_groups(groups: &[NssGroup], people: &HashSet<&str>) -> Vec<String> {
    let mut out = BTreeSet::new();
    for g in groups {
        let n = g.name.as_str();
        if n.starts_with("systemd-")
            || n.starts_with('_')
            || people.contains(n)
            || ADMIN_GROUPS.contains(&n)
        {
            continue;
        }
        if (g.gid < 900 && g.gid != 0) || n == "root" || n == "nobody" {
            continue;
        }
        out.insert(g.name.clone());
    }
    out.into_iter().collect()
}

pub(super) fn passwd_has_user(name: &str) -> bool {
    read_nss_passwd().iter().any(|p| p.name == name)
}

pub(super) fn valid_username(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 {
        return false;
    }
    let first_ok = bytes[0].is_ascii_lowercase() || bytes[0] == b'_';
    first_ok
        && bytes[1..]
            .iter()
            .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}
