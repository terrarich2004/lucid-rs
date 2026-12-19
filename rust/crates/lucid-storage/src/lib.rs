//! Read-only disk volume & directory tree scanner for Lucid `Storage.qml`.
//!
//! Pure classification, mountinfo parsing, and naming helpers were verified via
//! `rust-anything` (`storage-helpers-rs`: 1695/1695 recorded + 540 held-out cases).

mod classify;
mod scan;
mod volumes;

use std::fs;

pub(crate) const MIB: u64 = 1 << 20;

pub(crate) fn realpath_str(p: &str) -> String {
    fs::canonicalize(p)
        .map(|pb| pb.to_string_lossy().into_owned())
        .unwrap_or_else(|_| p.to_owned())
}

pub(crate) fn env_dirs() -> (String, String, String, String, u32) {
    let raw_home = std::env::var("HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/".to_owned());
    let home = realpath_str(&raw_home);
    let raw_cache = std::env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{home}/.cache"));
    let cache = realpath_str(&raw_cache);
    let raw_data = std::env::var("XDG_DATA_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{home}/.local/share"));
    let data = realpath_str(&raw_data);
    let trash = format!("{data}/Trash");
    // SAFETY: `getuid()` takes no args and cannot fail.
    let uid = unsafe { libc::getuid() };
    (home, cache, data, trash, uid)
}

/// Entrypoint for `lucid-rs storage`.
pub fn run_volumes() -> i32 {
    volumes::cmd_volumes()
}

/// Entrypoint for `lucid-rs storage scan`.
pub fn run_scan(path: &str, out: &str, hint: Option<u64>) -> i32 {
    scan::cmd_scan(path, out, hint.unwrap_or(0))
}
