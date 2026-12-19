//! File extension, path rule, and category classification for `lucid-storage`.

use std::collections::HashMap;
use std::path::Path;

pub(crate) const CATS: [&str; 12] = [
    "system", "apps", "pkgcache", "caches", "trash", "video", "image", "audio", "docs", "archive",
    "code", "other",
];
pub(crate) const CAT_SYSTEM: i8 = 0;
pub(crate) const CAT_APPS: i8 = 1;
pub(crate) const CAT_PKGCACHE: i8 = 2;
pub(crate) const CAT_CACHES: i8 = 3;
pub(crate) const CAT_TRASH: i8 = 4;
pub(crate) const CAT_OTHER: usize = 11;
pub(crate) const BY_KIND: i8 = -1;
pub(crate) const KIND_CAT: [usize; 8] = [11, 5, 6, 7, 8, 9, 10, 1];

pub(crate) fn ext_kind(ext: &str) -> Option<usize> {
    let kind = match ext {
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "m4v" | "wmv" | "flv" | "mpg" | "mpeg" | "3gp"
        | "m2ts" | "mts" | "vob" | "ogv" => 1,
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "tif" | "tiff" | "heic" | "heif"
        | "avif" | "svg" | "ico" | "jxl" | "raw" | "cr2" | "cr3" | "nef" | "arw" | "dng"
        | "orf" | "rw2" | "psd" | "xcf" | "kra" | "exr" | "hdr" => 2,
        "mp3" | "flac" | "wav" | "ogg" | "oga" | "opus" | "m4a" | "aac" | "wma" | "aiff"
        | "aif" | "alac" | "ape" | "mid" | "midi" | "mka" => 3,
        "pdf" | "doc" | "docx" | "odt" | "rtf" | "txt" | "md" | "epub" | "mobi" | "azw3"
        | "xls" | "xlsx" | "ods" | "csv" | "ppt" | "pptx" | "odp" | "tex" | "djvu" => 4,
        "zip" | "tar" | "gz" | "tgz" | "xz" | "txz" | "zst" | "bz2" | "tbz" | "7z" | "rar"
        | "lz4" | "lzma" | "iso" | "img" | "qcow2" | "vdi" | "vmdk" | "vhd" | "vhdx" | "dmg"
        | "wim" | "cab" | "deb" | "rpm" => 5,
        "py" | "pyc" | "js" | "mjs" | "cjs" | "ts" | "tsx" | "jsx" | "c" | "h" | "cc" | "cpp"
        | "hpp" | "rs" | "go" | "java" | "kt" | "kts" | "class" | "jar" | "dart" | "swift"
        | "rb" | "php" | "lua" | "sh" | "json" | "yaml" | "yml" | "toml" | "lock" | "o" | "a"
        | "rlib" | "rmeta" | "pack" | "idx" | "dex" | "map" | "wasm" => 6,
        "so" | "exe" | "dll" | "appimage" | "apk" | "aab" | "msi" | "flatpak" | "snap" => 7,
        _ => return None,
    };
    Some(kind)
}

pub(crate) fn kind_of(name: &str, mode: u32) -> usize {
    if let Some(i) = name.rfind('.')
        && i > 0
    {
        let ext = name[i + 1..].to_lowercase();
        if let Some(k) = ext_kind(&ext) {
            return k;
        }
        if name.contains(".so.") {
            return 7;
        }
        return 0;
    }
    if (mode & 0o111) != 0 { 7 } else { 0 }
}

pub(crate) fn is_library_path(path: &str) -> bool {
    const NEEDLES: [&str; 9] = [
        "/site-packages/",
        "/dist-packages/",
        "/node_modules/",
        "/.git/",
        "/.venv/",
        "/venv/",
        "/.tox/",
        "/.gradle/",
        "/.m2/",
    ];
    NEEDLES.iter().any(|n| path.contains(n))
}

pub(crate) fn path_rules(
    mount: &str,
    home: &str,
    cache: &str,
    data: &str,
    trash: &str,
    uid: u32,
) -> HashMap<String, i8> {
    let mut r = HashMap::new();
    r.insert("/var/cache/pacman".to_owned(), CAT_PKGCACHE);
    r.insert("/var/lib/flatpak".to_owned(), CAT_APPS);
    r.insert("/opt".to_owned(), CAT_APPS);
    r.insert(format!("{cache}/yay"), CAT_PKGCACHE);
    r.insert(format!("{cache}/paru"), CAT_PKGCACHE);
    r.insert(cache.to_owned(), CAT_CACHES);
    r.insert(trash.to_owned(), CAT_TRASH);
    r.insert(format!("{data}/flatpak"), CAT_APPS);
    r.insert(format!("{data}/Steam"), CAT_APPS);
    r.insert(format!("{home}/.steam"), CAT_APPS);
    r.insert(format!("{home}/.npm"), CAT_CACHES);
    r.insert(format!("{home}/.gradle/caches"), CAT_CACHES);
    r.insert(format!("{home}/.cargo/registry"), CAT_CACHES);
    r.insert(format!("{home}/.m2/repository"), CAT_CACHES);
    r.insert(format!("{home}/.pub-cache"), CAT_CACHES);
    r.insert(format!("{home}/go/pkg/mod"), CAT_CACHES);
    r.insert(format!("{home}/.bun/install/cache"), CAT_CACHES);
    r.insert("/home".to_owned(), BY_KIND);
    r.insert(home.to_owned(), BY_KIND);

    let m = mount.trim_end_matches('/');
    r.insert(format!("{m}/.Trash-{uid}"), CAT_TRASH);
    r.insert(format!("{m}/.Trash"), CAT_TRASH);
    if Path::new(&format!("{m}/Windows/System32")).is_dir() {
        r.insert(format!("{m}/Windows"), CAT_SYSTEM);
        r.insert(format!("{m}/Program Files"), CAT_APPS);
        r.insert(format!("{m}/Program Files (x86)"), CAT_APPS);
        r.insert(format!("{m}/ProgramData"), CAT_APPS);
        r.insert(format!("{m}/$Recycle.Bin"), CAT_TRASH);
        for f in ["pagefile.sys", "hiberfil.sys", "swapfile.sys"] {
            r.insert(format!("{m}/{f}"), CAT_SYSTEM);
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_extensions_and_library_paths() {
        assert_eq!(ext_kind("rs"), Some(6));
        assert_eq!(ext_kind("mkv"), Some(1));
        assert_eq!(ext_kind("unknown_ext"), None);
        assert_eq!(kind_of("libfoo.so.6", 0o644), 7);
        assert_eq!(kind_of("run_script", 0o755), 7);
        assert_eq!(kind_of("README", 0o644), 0);
        assert!(is_library_path("/home/u/proj/node_modules/pkg/index.js"));
        assert!(!is_library_path("/home/u/proj/src/main.rs"));
    }

    #[test]
    fn builds_xdg_and_trash_path_rules() {
        let rules = path_rules(
            "/mnt/data",
            "/home/u",
            "/home/u/.cache",
            "/home/u/.local/share",
            "/home/u/.local/share/Trash",
            1000,
        );
        assert_eq!(rules.get("/var/cache/pacman"), Some(&CAT_PKGCACHE));
        assert_eq!(rules.get("/home/u/.cache"), Some(&CAT_CACHES));
        assert_eq!(rules.get("/mnt/data/.Trash-1000"), Some(&CAT_TRASH));
        assert_eq!(rules.get("/home/u"), Some(&BY_KIND));
    }

    #[test]
    fn handles_case_insensitive_dotfiles_trailing_dots_and_trailing_slashes() {
        assert_eq!(kind_of("PHOTO.JPG", 0o644), 2);
        assert_eq!(kind_of("archive.TAR.GZ", 0o644), 5);
        assert_eq!(kind_of(".bashrc", 0o644), 0);
        assert_eq!(kind_of(".hidden_exec", 0o755), 7);
        assert_eq!(kind_of("trailing.", 0o644), 0);
        assert_eq!(kind_of("libssl.so.3.1", 0o644), 7);
        assert_eq!(kind_of("foo.со", 0o644), 0);

        let rules = path_rules(
            "/mnt/usb/",
            "/home/u",
            "/home/u/.cache",
            "/home/u/.local/share",
            "/home/u/.local/share/Trash",
            1000,
        );
        assert_eq!(rules.get("/mnt/usb/.Trash-1000"), Some(&CAT_TRASH));
        assert_eq!(rules.get("/mnt/usb/.Trash"), Some(&CAT_TRASH));
        assert!(is_library_path("/work/app/.venv/lib/python3.12/site.py"));
    }
}
