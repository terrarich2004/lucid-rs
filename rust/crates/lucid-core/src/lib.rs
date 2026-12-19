//! Shared primitives and verified helper functions for Lucid Rust daemons.

#[cfg(feature = "dbus")]
pub mod dbus;
pub mod http;
#[cfg(feature = "pulse")]
pub mod pulse;
pub mod stdin_ndjson;

use serde::Serialize;
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Ensure this process exits with SIGTERM if its parent process dies or exits.
pub fn die_with_parent() {
    use rustix::process::{Signal, getppid, set_parent_process_death_signal};

    let orig_ppid = getppid();
    if orig_ppid.is_none_or(|p| p.as_raw_nonzero().get() == 1) {
        std::process::exit(0);
    }
    if set_parent_process_death_signal(Some(Signal::TERM)).is_err() {
        return;
    }
    let after_ppid = getppid();
    if after_ppid != orig_ppid || after_ppid.is_none_or(|p| p.as_raw_nonzero().get() == 1) {
        std::process::exit(0);
    }
}

/// Block `SIGTERM` and `SIGINT` on the current thread and return an owned non-blocking `signalfd`.
///
/// # Precondition
/// MUST be called while the process is single-threaded (before spawning Tokio runtimes, Rayon
/// thread pools, or other worker threads). Calling `pthread_sigmask` after threads have already
/// been spawned only masks signals on the calling thread, leaving worker threads able to receive
/// `SIGTERM`/`SIGINT` instead of the `signalfd`.
#[must_use]
pub fn open_term_signalfd_owned() -> Option<std::os::fd::OwnedFd> {
    use std::os::fd::{FromRawFd, OwnedFd};
    // SAFETY: Standard sigset + signalfd setup blocking SIGTERM/SIGINT for synchronous poll handling.
    unsafe {
        let mut mask: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut mask);
        libc::sigaddset(&mut mask, libc::SIGTERM);
        libc::sigaddset(&mut mask, libc::SIGINT);
        let mut old_mask: libc::sigset_t = std::mem::zeroed();
        if libc::pthread_sigmask(libc::SIG_BLOCK, &mask, &mut old_mask) != 0 {
            return None;
        }
        let sfd = libc::signalfd(-1, &mask, libc::SFD_NONBLOCK | libc::SFD_CLOEXEC);
        if sfd < 0 {
            let _ = libc::pthread_sigmask(libc::SIG_SETMASK, &old_mask, std::ptr::null_mut());
            None
        } else {
            Some(OwnedFd::from_raw_fd(sfd))
        }
    }
}

/// Acquire an advisory exclusive `flock(LOCK_EX)` on `file`.
pub fn flock_exclusive(file: &std::fs::File) -> io::Result<()> {
    file.lock()
}

/// Serialize `val` as single-line JSON on stdout and flush.
/// Exits cleanly with code 0 on BrokenPipe (parent closed pipe).
pub fn emit_json<T: Serialize>(val: &T) {
    let Ok(line) = serde_json::to_string(val) else {
        return;
    };
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    if let Err(err) = writeln!(handle, "{line}").and_then(|()| handle.flush())
        && err.kind() == ErrorKind::BrokenPipe
    {
        std::process::exit(0);
    }
}

/// Escape text matching `GLib.markup_escape_text` (verified via `rust-anything` `bt-helpers-rs`).
#[must_use]
pub fn markup_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Format byte sizes identically to `bt-receive.py`'s `human_size` (verified via `rust-anything`).
#[must_use]
pub fn human_size(n: Option<i64>) -> String {
    let Some(n) = n else {
        return String::new();
    };
    if n < 0 {
        return String::new();
    }
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = n as f64;
    for (idx, unit) in UNITS.iter().enumerate() {
        if v < 1000.0 || idx == UNITS.len() - 1 {
            if *unit == "B" {
                return format!("{} B", v.trunc() as i64);
            }
            if v < 10.0 {
                return format!("{v:.1} {unit}");
            }
            return format!("{v:.0} {unit}");
        }
        v /= 1000.0;
    }
    String::new()
}

/// Replace `$HOME` prefix with `~` (verified via `rust-anything`).
#[must_use]
pub fn pretty_path(path: &str, home: &str) -> String {
    if !home.is_empty() && path == home {
        return "~".to_owned();
    }
    if !home.is_empty()
        && let Some(rest) = path.strip_prefix(home)
        && rest.starts_with('/')
    {
        return format!("~{rest}");
    }
    path.to_owned()
}

/// Sanitize an incoming filename like `bt-receive.py`'s `safe_name` (verified via `rust-anything`).
#[must_use]
pub fn safe_name(name: &str) -> String {
    let cleaned: String = name
        .replace('/', "_")
        .chars()
        .filter(|&c| c != '\0')
        .collect();
    let mut trimmed = cleaned.as_str();
    loop {
        let next = trimmed.trim().trim_start_matches('.');
        if next == trimmed {
            break;
        }
        trimmed = next;
    }
    if trimmed.is_empty() {
        "file".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Format Bluetooth passkey notification body (verified via `rust-anything`).
#[must_use]
pub fn format_passkey_body(passkey: u32, device_name: &str, is_confirm: bool) -> String {
    let digits = passkey % 1_000_000;
    let code = format!("{digits:06}");
    let escaped = markup_escape(device_name);
    if is_confirm {
        format!("Check that {escaped} shows <b>{code}</b>.")
    } else {
        format!("Type <b>{code}</b> on {escaped}, then press Enter.")
    }
}

/// Format OBEX transfer progress body (verified via `rust-anything`).
#[must_use]
pub fn format_progress_line(
    name: &str,
    done_bytes: i64,
    size: i64,
    files_count: usize,
    failed_count: usize,
    status: &str,
) -> String {
    let mut line = if done_bytes == 0 {
        "Starting…".to_owned()
    } else if size > 0 {
        format!(
            "{} of {}",
            human_size(Some(done_bytes)),
            human_size(Some(size))
        )
    } else {
        human_size(Some(done_bytes))
    };
    let extra = if status == "complete" { 0usize } else { 1usize };
    let nth = files_count + failed_count + extra;
    if nth > 1 {
        line = format!("File {nth} · {line}");
    }
    format!("{} · {line}", markup_escape(name))
}

/// Format OBEX batch summary title & body (verified via `rust-anything`).
#[must_use]
pub fn format_batch_summary(
    files_count: usize,
    first_basename: &str,
    device: &str,
    where_str: &str,
    failed_count: usize,
) -> (String, String) {
    let summary = if files_count == 1 {
        format!("Received {first_basename}")
    } else {
        format!("Received {files_count} files")
    };
    let mut body = format!(
        "From {} · saved to {}",
        markup_escape(device),
        markup_escape(where_str)
    );
    if failed_count > 0 {
        body.push_str(&format!(" · {failed_count} didn't arrive"));
    }
    (summary, body)
}

/// Pick a non-colliding path in `folder` keeping `.tar.*` suffixes intact.
#[must_use]
pub fn unique_path(folder: &Path, name: &str) -> PathBuf {
    let initial = folder.join(name);
    if std::fs::symlink_metadata(&initial).is_err() {
        return initial;
    }
    let (mut stem, mut ext) = match name.rfind('.') {
        Some(dot) if dot > 0 => (&name[..dot], name[dot..].to_owned()),
        _ => (name, String::new()),
    };
    if let Some(tar_stem) = stem.strip_suffix(".tar") {
        stem = tar_stem;
        ext = format!(".tar{ext}");
    }
    let mut n = 1usize;
    loop {
        let cand = folder.join(format!("{stem} ({n}){ext}"));
        if std::fs::symlink_metadata(&cand).is_err() {
            return cand;
        }
        n += 1;
    }
}

/// Expand leading `~` or `~/` using `$HOME`.
#[must_use]
pub fn expand_tilde(path: &str, home: &str) -> String {
    if home.is_empty() {
        return path.to_owned();
    }
    if path == "~" {
        return home.to_owned();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return format!("{home}/{rest}");
    }
    path.to_owned()
}

/// Return `$HOME` as a `PathBuf`, falling back to NSS `getpwuid_r` when `$HOME` is unset or empty.
#[must_use]
pub fn home_dir() -> PathBuf {
    if let Some(val) = std::env::var_os("HOME")
        && !val.is_empty()
    {
        return PathBuf::from(val);
    }
    home_dir_from_nss().unwrap_or_default()
}

fn home_dir_from_nss() -> Option<PathBuf> {
    use std::ffi::CStr;
    use std::os::unix::ffi::OsStringExt;

    let uid = rustix::process::getuid().as_raw();
    let mut buf_len = 1024usize;
    loop {
        let mut buf = vec![0u8; buf_len];
        let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: `pwd` and `buf` are valid writable buffers of length `buf.len()`,
        // and `result` receives either null or a pointer to `pwd`.
        let rc = unsafe {
            libc::getpwuid_r(
                uid,
                pwd.as_mut_ptr(),
                buf.as_mut_ptr().cast::<libc::c_char>(),
                buf.len(),
                &mut result,
            )
        };
        if rc == 0 {
            if result.is_null() {
                return None;
            }
            // SAFETY: `rc == 0` and `result` is non-null, so `pwd` is initialized.
            let dir_ptr = unsafe { (*result).pw_dir };
            if dir_ptr.is_null() {
                return None;
            }
            // SAFETY: `dir_ptr` is non-null and NUL-terminated by `getpwuid_r`.
            let bytes = unsafe { CStr::from_ptr(dir_ptr) }.to_bytes();
            if bytes.is_empty() {
                return None;
            }
            return Some(PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec())));
        }
        if rc == libc::ERANGE && buf_len < 65_536 {
            buf_len *= 2;
            continue;
        }
        return None;
    }
}

/// Expand leading `~` or `~/` into a `PathBuf` using `$HOME`.
#[must_use]
pub fn expand_tilde_path(path: &str) -> PathBuf {
    if path == "~" {
        return home_dir();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return home_dir().join(rest);
    }
    PathBuf::from(path)
}

/// Check whether `path` is a regular file (following symlinks) with at least one execute bit set.
#[must_use]
pub fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
}

/// Check whether `cmd` resolves to an executable file (directly if containing `/`, or via `$PATH`).
#[must_use]
pub fn which_exe(cmd: &str) -> bool {
    if cmd.is_empty() {
        return false;
    }
    if cmd.contains('/') {
        return is_executable_file(Path::new(cmd));
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| is_executable_file(&dir.join(cmd)))
}

/// Split string into lines using Python `str.splitlines()` Unicode line-break semantics.
#[must_use]
pub fn py_splitlines(s: &str) -> Vec<&str> {
    if s.is_empty() {
        return Vec::new();
    }
    let (mut lines, mut start) = (Vec::new(), 0usize);
    let mut it = s.char_indices().peekable();
    while let Some((idx, ch)) = it.next() {
        let len = match ch {
            '\r' if matches!(it.peek(), Some(&(_, '\n'))) => {
                it.next();
                2
            }
            '\r' | '\n' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}'
            | '\u{2029}' => ch.len_utf8(),
            _ => continue,
        };
        lines.push(&s[start..idx]);
        start = idx + len;
    }
    if start < s.len() {
        lines.push(&s[start..]);
    }
    lines
}

/// Resolve XDG Downloads directory matching `GLib.get_user_special_dir(DIRECTORY_DOWNLOAD)`.
#[must_use]
pub fn default_download_folder() -> String {
    let home = home_dir().to_string_lossy().into_owned();
    let env_download = std::env::var("XDG_DOWNLOAD_DIR").ok();
    let xdg_config_home = std::env::var("XDG_CONFIG_HOME").ok();
    default_download_folder_with(&home, env_download.as_deref(), xdg_config_home.as_deref())
}

fn default_download_folder_with(
    home: &str,
    env_download: Option<&str>,
    xdg_config_home: Option<&str>,
) -> String {
    let fallback = if home.is_empty() {
        "/tmp".to_owned()
    } else {
        format!("{home}/Downloads")
    };
    if let Some(env_dir) = env_download
        && !env_dir.is_empty()
        && env_dir != home
    {
        return env_dir.to_owned();
    }
    let cfg_home = xdg_config_home
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| (!home.is_empty()).then(|| format!("{home}/.config")));
    if let Some(cfg_home) = cfg_home
        && let Ok(contents) = std::fs::read_to_string(format!("{cfg_home}/user-dirs.dirs"))
    {
        for line in contents.lines() {
            let line = line.trim();
            if let Some(val) = line.strip_prefix("XDG_DOWNLOAD_DIR=") {
                let unquoted = val.trim_matches('"').trim_matches('\'');
                let resolved = if let Some(rest) = unquoted.strip_prefix("$HOME") {
                    if home.is_empty() {
                        continue;
                    }
                    format!("{home}{rest}")
                } else {
                    unquoted.to_owned()
                };
                if !resolved.is_empty() && resolved != home {
                    return resolved;
                }
            }
        }
    }
    fallback
}

/// Check if filename extension corresponds to an image MIME type (`Gio.content_type_guess(path, None)`).
#[must_use]
pub fn is_image_path(path: &str) -> bool {
    let Some(ext) = Path::new(path).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "jpe"
            | "gif"
            | "webp"
            | "bmp"
            | "svg"
            | "svgz"
            | "ico"
            | "tif"
            | "tiff"
            | "avif"
            | "heic"
            | "heif"
            | "jxl"
            | "pnm"
            | "ppm"
            | "pgm"
            | "pbm"
            | "xbm"
            | "xpm"
            | "tga"
    )
}

/// Convert a local path to a percent-encoded `file://` URI.
#[must_use]
pub fn path_to_file_uri(path: &str) -> String {
    let mut out = String::from("file://");
    for byte in path.as_bytes() {
        let b = *byte;
        let safe = b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~');
        if safe {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Percent-decode a URL path segment.
#[must_use]
pub fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Convert a `file://` URI to a local filesystem path matching `Gio.File.new_for_uri(u).get_path()`.
#[must_use]
pub fn file_uri_to_path(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let path_part = if rest.starts_with('/') {
        rest
    } else {
        let rest_local = rest.strip_prefix("localhost/")?;
        return percent_decode(&format!("/{rest_local}"));
    };
    percent_decode(path_part)
}

/// Convert an sRGB color channel value in `[0.0, 1.0]` to linear light.
#[inline]
#[must_use]
pub fn srgb_to_linear(c: f64) -> f64 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Convert an 8-bit sRGB channel `[0..=255]` to linear light `[0.0, 1.0]`.
#[inline]
#[must_use]
pub fn srgb_u8_to_linear(v: u8) -> f64 {
    srgb_to_linear(f64::from(v) / 255.0)
}

/// Atomically write raw bytes to `path` via a sibling tempfile + `rename`, preserving existing permissions or `mode` (default `0o644`).
pub fn atomic_write_bytes(path: &Path, content: &[u8], mode: Option<u32>) -> io::Result<()> {
    atomic_write_bytes_opts(path, content, mode, true)
}

/// Atomically write raw bytes to `path` via a sibling tempfile + `rename`, with configurable `sync_all`.
pub fn atomic_write_bytes_opts(
    path: &Path,
    content: &[u8],
    mode: Option<u32>,
    sync: bool,
) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;

    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent)?;
    let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("tmp");
    let pid = std::process::id();
    let mut n = 0usize;
    let (tmp_path, mut file) = loop {
        let cand = parent.join(format!(".{fname}.{pid}.{n}.tmp"));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&cand)
        {
            Ok(f) => break (cand, f),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e),
        }
    };
    let res = (|| -> io::Result<()> {
        file.write_all(content)?;
        if sync {
            file.sync_all()?;
        }
        let target_mode = if let Some(m) = mode {
            m
        } else if let Ok(meta) = fs::symlink_metadata(path) {
            if meta.file_type().is_symlink() {
                0o644
            } else {
                meta.permissions().mode()
            }
        } else {
            0o644
        };
        file.set_permissions(fs::Permissions::from_mode(target_mode))?;
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    res
}

/// Atomically write UTF-8 text to `path` via a sibling tempfile + `rename`, preserving existing permissions or `mode` (default `0o644`).
pub fn atomic_write_text(path: &Path, content: &str, mode: Option<u32>) -> io::Result<()> {
    atomic_write_text_opts(path, content, mode, true)
}

/// Atomically write UTF-8 text to `path` via a sibling tempfile + `rename`, with configurable `sync_all`.
pub fn atomic_write_text_opts(
    path: &Path,
    content: &str,
    mode: Option<u32>,
    sync: bool,
) -> io::Result<()> {
    atomic_write_bytes_opts(path, content.as_bytes(), mode, sync)
}

/// Strip ANSI SGR/CSI and OSC escape sequences from text.
#[must_use]
pub fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1B && i + 1 < bytes.len() {
            if bytes[i + 1] == b'[' {
                i += 2;
                while i < bytes.len() {
                    let b = bytes[i];
                    i += 1;
                    if (0x40..=0x7E).contains(&b) && !b.is_ascii_digit() && b != b';' {
                        break;
                    }
                }
                continue;
            }
            if bytes[i + 1] == b']' {
                i += 2;
                while i < bytes.len() {
                    if bytes[i] == 0x07 {
                        i += 1;
                        break;
                    }
                    if bytes[i] == 0x1B && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
                continue;
            }
        }
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

/// Extract a concise single-line summary from `matugen`'s boxed ANSI error output.
#[must_use]
pub fn explain_matugen_error(raw: &str) -> String {
    let text = strip_ansi(raw);

    let mut msg = String::new();
    for l in text.lines() {
        if let Some(pos) = l.find('╰')
            && let Some(dash) = l[pos..].find("─ ")
        {
            msg = l[pos + dash + "─ ".len()..].trim().to_owned();
        }
    }
    if msg.is_empty() {
        for l in text.lines() {
            if let Some(rest) = l.strip_prefix("Error:") {
                let trimmed = rest.trim();
                if !trimmed.is_empty() {
                    msg = trimmed.to_owned();
                    break;
                }
            }
        }
    }
    if msg.is_empty() {
        let mut numbered = Vec::new();
        for l in text.lines() {
            let t = l.trim_start();
            let digits = t.bytes().take_while(u8::is_ascii_digit).count();
            if digits > 0
                && let Some(after) = t[digits..].strip_prefix(": ")
            {
                numbered.push(after);
            }
        }
        if !numbered.is_empty() {
            msg = numbered.join(" · ");
        }
    }

    let mut line_no = None;
    const OPEN_PREFIX: &str = "╭─[ ";
    for l in text.lines() {
        if let Some(open) = l.find(OPEN_PREFIX)
            && let Some(close) = l[open..].find(" ]")
            && close >= OPEN_PREFIX.len()
        {
            let inner = &l[open + OPEN_PREFIX.len()..open + close];
            let parts: Vec<&str> = inner.rsplitn(3, ':').collect();
            if parts.len() == 3
                && !parts[0].is_empty()
                && !parts[1].is_empty()
                && parts[0].bytes().all(|b| b.is_ascii_digit())
                && parts[1].bytes().all(|b| b.is_ascii_digit())
            {
                line_no = Some(parts[1].to_owned());
                break;
            }
        }
    }
    if let Some(ln) = line_no {
        msg = format!("line {ln}: {msg}");
    }

    let final_msg = if msg.is_empty() {
        "matugen failed".to_owned()
    } else {
        msg
    };
    final_msg
        .chars()
        .map(|c| match c {
            '\t' | '\n' => ' ',
            _ => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers_match_glib_and_python_semantics() {
        assert_eq!(
            markup_escape("a<b>c&d\"e'f"),
            "a&lt;b&gt;c&amp;d&quot;e&apos;f"
        );
        assert_eq!(human_size(None), "");
        assert_eq!(human_size(Some(-1)), "");
        assert_eq!(human_size(Some(512)), "512 B");
        assert_eq!(human_size(Some(1500)), "1.5 KB");
        assert_eq!(human_size(Some(12_500_000)), "12 MB");
        assert_eq!(pretty_path("/home/u/Downloads", "/home/u"), "~/Downloads");
        assert_eq!(pretty_path("/home/u", "/home/u"), "~");
        assert_eq!(safe_name("..hidden/file\0 "), "hidden_file");
        assert_eq!(safe_name("..."), "file");
        assert_eq!(
            format_passkey_body(42, "A & B", true),
            "Check that A &amp; B shows <b>000042</b>."
        );
        assert_eq!(
            format_progress_line("a<b.zip", 0, 100, 1, 0, "active"),
            "a&lt;b.zip · File 2 · Starting…"
        );
        let (sum, body) = format_batch_summary(1, "img.png", "Phone", "~/Downloads", 1);
        assert_eq!(sum, "Received img.png");
        assert_eq!(body, "From Phone · saved to ~/Downloads · 1 didn't arrive");
        assert!(is_image_path("/tmp/photo.WEBP"));
        assert!(!is_image_path("/tmp/archive.tar.gz"));
        assert_eq!(path_to_file_uri("/tmp/a b.png"), "file:///tmp/a%20b.png");
    }

    #[test]
    fn unique_path_preserves_tar_extensions() {
        let dir = std::env::temp_dir().join(format!("lucid_core_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let first = dir.join("backup.tar.gz");
        std::fs::write(&first, b"x").unwrap();
        let next = unique_path(&dir, "backup.tar.gz");
        assert_eq!(next.file_name().unwrap(), "backup (1).tar.gz");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn py_splitlines_matches_python_unicode_boundaries() {
        assert!(py_splitlines("").is_empty());
        assert_eq!(
            py_splitlines("a\r\nb\nc\u{2028}d\n"),
            vec!["a", "b", "c", "d"]
        );
        assert_eq!(py_splitlines("x\x0by\rz"), vec!["x", "y", "z"]);
    }

    #[test]
    fn safe_name_and_percent_decode_edge_cases() {
        assert_eq!(safe_name(". .hidden "), "hidden");
        assert_eq!(safe_name(" . . . "), "file");
        assert_eq!(percent_decode("abc%20def"), Some("abc def".to_owned()));
        assert_eq!(percent_decode("100%"), None);
        assert_eq!(percent_decode("bad%2"), None);
        assert_eq!(percent_decode("bad%zz"), None);
    }

    #[test]
    fn strip_ansi_and_explain_matugen_error_edge_cases() {
        assert_eq!(strip_ansi("\x1b[31mred\x1b[0m"), "red");
        assert_eq!(
            strip_ansi("\x1b]8;;https://example.com\x07link\x1b]8;;\x1b\\"),
            "link"
        );
        assert_eq!(explain_matugen_error("╭─[ ]\n╰─ oops"), "oops");
    }

    #[test]
    fn atomic_write_text_handles_relative_and_symlink_and_sync_opts() {
        let dir = std::env::temp_dir().join(format!("lucid_core_atomic_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let target = dir.join("real.txt");
        fs::write(&target, "orig").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();

        let link = dir.join("link.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        atomic_write_text_opts(&link, "replaced", None, false).unwrap();
        assert!(
            !fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(&link).unwrap(), "replaced");
        assert_eq!(fs::read_to_string(&target).unwrap(), "orig");
        assert_eq!(
            fs::symlink_metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let cwd = std::env::current_dir().unwrap();
        std::env::set_current_dir(&dir).unwrap();
        let rel_res = atomic_write_text(Path::new("rel.txt"), "hello", Some(0o640));
        std::env::set_current_dir(&cwd).unwrap();
        rel_res.unwrap();
        assert_eq!(fs::read_to_string(dir.join("rel.txt")).unwrap(), "hello");
        assert_eq!(
            fs::symlink_metadata(dir.join("rel.txt"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o640
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn flock_and_home_nss_work() {
        let dir = std::env::temp_dir().join(format!("lucid_core_flock_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let lock_path = dir.join("lock");
        let f = fs::File::create(&lock_path).unwrap();
        flock_exclusive(&f).unwrap();
        drop(f);
        assert!(home_dir_from_nss().is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_write_bytes_preserves_mode_and_cleans_temp_on_error() {
        let dir = std::env::temp_dir().join(format!("lucid_core_bytes_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let target = dir.join("blob.bin");
        atomic_write_bytes(&target, b"\x00\x01\xff", Some(0o640)).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"\x00\x01\xff");
        assert_eq!(
            fs::symlink_metadata(&target).unwrap().permissions().mode() & 0o777,
            0o640
        );

        // Passing `mode: None` preserves existing non-symlink permissions.
        atomic_write_bytes_opts(&target, b"next", None, false).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"next");
        assert_eq!(
            fs::symlink_metadata(&target).unwrap().permissions().mode() & 0o777,
            0o640
        );

        // Writing onto an existing directory fails rename and removes sibling `.tmp`.
        let dir_target = dir.join("subdir");
        fs::create_dir_all(&dir_target).unwrap();
        let err = atomic_write_bytes_opts(&dir_target, b"fail", None, false)
            .expect_err("renaming file over existing directory must fail");
        assert!(err.raw_os_error().is_some());
        let leftover_tmps: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(
            leftover_tmps.is_empty(),
            "leftover tmp files: {leftover_tmps:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_download_folder_handles_unset_empty_home_and_srgb_helpers() {
        let dir = std::env::temp_dir().join(format!("lucid_core_dl_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Empty home without XDG_CONFIG_HOME falls back to /tmp and never probes "/.config/user-dirs.dirs".
        assert_eq!(default_download_folder_with("", None, None), "/tmp");
        assert_eq!(default_download_folder_with("", None, Some("")), "/tmp");

        // Empty home with explicit XDG_CONFIG_HOME ignores "$HOME/..." entries and accepts absolute ones.
        let cfg_file = dir.join("user-dirs.dirs");
        fs::write(&cfg_file, "XDG_DOWNLOAD_DIR=\"$HOME/Downloads\"\n").unwrap();
        assert_eq!(
            default_download_folder_with("", None, Some(dir.to_str().unwrap())),
            "/tmp"
        );
        fs::write(&cfg_file, "XDG_DOWNLOAD_DIR=\"/var/tmp/dl\"\n").unwrap();
        assert_eq!(
            default_download_folder_with("", None, Some(dir.to_str().unwrap())),
            "/var/tmp/dl"
        );

        // With HOME unset in env, default_download_folder() resolves via NSS home_dir().
        let nss_home = home_dir_from_nss().expect("NSS home");
        let prev_home = std::env::var_os("HOME");
        let prev_dl = std::env::var_os("XDG_DOWNLOAD_DIR");
        let prev_cfg = std::env::var_os("XDG_CONFIG_HOME");
        // SAFETY: Test-only env restoration inside a single test; other tests do not depend on HOME.
        unsafe {
            std::env::remove_var("HOME");
            std::env::remove_var("XDG_DOWNLOAD_DIR");
            std::env::set_var("XDG_CONFIG_HOME", &dir);
        }
        let resolved = default_download_folder();
        // SAFETY: Restore prior environment variables.
        unsafe {
            match prev_home {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
            match prev_dl {
                Some(v) => std::env::set_var("XDG_DOWNLOAD_DIR", v),
                None => std::env::remove_var("XDG_DOWNLOAD_DIR"),
            }
            match prev_cfg {
                Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
                None => std::env::remove_var("XDG_CONFIG_HOME"),
            }
        }
        assert!(!nss_home.as_os_str().is_empty());
        assert_eq!(resolved, "/var/tmp/dl");

        // sRGB helpers
        assert!((srgb_to_linear(0.0) - 0.0).abs() < 1e-12);
        assert!((srgb_to_linear(0.04045) - (0.04045 / 12.92)).abs() < 1e-12);
        assert!((srgb_u8_to_linear(255) - 1.0).abs() < 1e-12);
        assert!((srgb_u8_to_linear(0) - 0.0).abs() < 1e-12);

        let _ = fs::remove_dir_all(&dir);
    }
}
