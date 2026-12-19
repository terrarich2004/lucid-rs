//! Parallel SIMD Freedesktop thumbnail generator for Lucid Lens (`lens-thumbs`).
//!
//! Writes spec-compliant `~/.cache/thumbnails/large/<md5(uri)>.png` files with
//! `Thumb::URI`, `Thumb::MTime`, and `Software` chunks via `fast_image_resize` Lanczos3.

use fast_image_resize::PixelType;
use serde::{Deserialize, Serialize};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

const PNG_SIG: [u8; 8] = *b"\x89PNG\r\n\x1a\n";
const PNG_IEND_TAIL: [u8; 8] = *b"IEND\xaeB`\x82";
const THUMB_MAX: u32 = 256;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Deserialize)]
struct ThumbRequest {
    path: String,
    #[serde(deserialize_with = "deserialize_mtime")]
    mtime: i64,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum WorkerLine {
    Thumb { path: String, thumb: String },
    Fallback { path: String, fallback: bool },
    Error { path: String, error: String },
    Done { done: bool },
}

#[derive(Debug, PartialEq, Eq)]
pub enum ThumbOutcome {
    Done(String),
    Fallback,
    Error(String),
}

fn deserialize_mtime<'de, D: serde::Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    struct MtimeVisitor;

    impl serde::de::Visitor<'_> for MtimeVisitor {
        type Value = i64;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an integer or floating-point mtime")
        }

        fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<i64, E> {
            Ok(v)
        }

        fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<i64, E> {
            i64::try_from(v).map_err(|_| E::custom("mtime out of i64 range"))
        }

        fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<i64, E> {
            if v.is_finite() {
                Ok(v as i64)
            } else {
                Err(E::custom("non-finite mtime"))
            }
        }
    }

    d.deserialize_any(MtimeVisitor)
}

/// Pure RFC 1321 MD5 lowercase hex digest.
#[must_use]
pub fn md5_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9 + 63) & !63);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0) = (
        0x6745_2301_u32,
        0xefcd_ab89_u32,
        0x98ba_dcfe_u32,
        0x1032_5476_u32,
    );
    for chunk in padded.as_chunks::<64>().0 {
        let mut m = [0_u32; 16];
        for (idx, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            m[idx] = u32::from_le_bytes(*word);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            b = b.wrapping_add(
                a.wrapping_add(f)
                    .wrapping_add(K[i])
                    .wrapping_add(m[g])
                    .rotate_left(S[i]),
            );
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut digest = [0_u8; 16];
    digest[0..4].copy_from_slice(&a0.to_le_bytes());
    digest[4..8].copy_from_slice(&b0.to_le_bytes());
    digest[8..12].copy_from_slice(&c0.to_le_bytes());
    digest[12..16].copy_from_slice(&d0.to_le_bytes());

    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(32);
    for byte in digest {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn is_glib_uri_unescaped(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'-' | b'.'
                | b'_'
                | b'~'
                | b'/'
                | b'!'
                | b'$'
                | b'&'
                | b'\''
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b':'
                | b'='
                | b'@'
        )
}

/// Convert a POSIX absolute path into a GLib `Gio.File.new_for_path(p).get_uri()` string.
#[must_use]
pub fn file_uri_for_path(path: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let trimmed = if path.len() > 1 {
        path.trim_end_matches('/')
    } else {
        path
    };
    let normalized = if trimmed.is_empty() && path.starts_with('/') {
        "/"
    } else {
        trimmed
    };
    let mut out = String::with_capacity(normalized.len() + 16);
    out.push_str("file://");
    let mut prev_slash = false;
    for &b in normalized.as_bytes() {
        if b == b'/' {
            if prev_slash {
                continue;
            }
            prev_slash = true;
            out.push('/');
            continue;
        }
        prev_slash = false;
        if is_glib_uri_unescaped(b) {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

fn read_up_to<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut total = 0usize;
    while total < buf.len() {
        match reader.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(total)
}

fn check_thumb_mtime_text(payload: &[u8], expected_mtime: i64) -> Option<bool> {
    let nul = payload.iter().position(|&b| b == 0)?;
    if &payload[..nul] != b"Thumb::MTime" {
        return None;
    }
    let val = std::str::from_utf8(&payload[nul + 1..]).ok()?;
    let parsed = val.trim().parse::<i64>().ok()?;
    Some(parsed == expected_mtime)
}

fn thumb_valid_reader<R: Read + Seek>(reader: &mut BufReader<R>, expected_mtime: i64) -> bool {
    let mut hdr = [0_u8; 8];
    for _ in 0..10_000 {
        if reader.read_exact(&mut hdr).is_err() {
            return false;
        }
        let chunk_len = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let kind = [hdr[4], hdr[5], hdr[6], hdr[7]];
        if &kind == b"IDAT" || &kind == b"IEND" {
            return false;
        }
        if &kind == b"tEXt" && chunk_len <= 64 * 1024 {
            let mut payload = vec![0_u8; chunk_len as usize];
            if reader.read_exact(&mut payload).is_err() {
                return false;
            }
            if let Some(matched) = check_thumb_mtime_text(&payload, expected_mtime) {
                return matched;
            }
            if reader.seek(SeekFrom::Current(4)).is_err() {
                return false;
            }
        } else if reader
            .seek(SeekFrom::Current(i64::from(chunk_len) + 4))
            .is_err()
        {
            return false;
        }
    }
    false
}

/// Check Freedesktop thumbnail PNG completeness (`IEND` tail) and `Thumb::MTime` without decoding pixels.
#[must_use]
pub fn thumb_valid(path: &Path, expected_mtime: i64) -> bool {
    let Ok(lmeta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !lmeta.file_type().is_file() || lmeta.len() < 32 {
        return false;
    }
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut tail = [0_u8; 8];
    if file.seek(SeekFrom::End(-8)).is_err() || file.read_exact(&mut tail).is_err() {
        return false;
    }
    if tail != PNG_IEND_TAIL {
        return false;
    }

    let mut hdr_buf = [0_u8; 4096];
    if file.seek(SeekFrom::Start(0)).is_err() {
        return false;
    }
    let Ok(hdr_len) = read_up_to(&mut file, &mut hdr_buf) else {
        return false;
    };
    if hdr_len < 8 || hdr_buf[..8] != PNG_SIG {
        return false;
    }

    let mut pos = 8usize;
    for _ in 0..10_000 {
        if pos + 8 > hdr_len {
            if file.seek(SeekFrom::Start(pos as u64)).is_err() {
                return false;
            }
            let mut br = BufReader::new(file);
            return thumb_valid_reader(&mut br, expected_mtime);
        }
        let chunk_len = u32::from_be_bytes([
            hdr_buf[pos],
            hdr_buf[pos + 1],
            hdr_buf[pos + 2],
            hdr_buf[pos + 3],
        ]) as usize;
        let kind = [
            hdr_buf[pos + 4],
            hdr_buf[pos + 5],
            hdr_buf[pos + 6],
            hdr_buf[pos + 7],
        ];
        if &kind == b"IDAT" || &kind == b"IEND" {
            return false;
        }
        let Some(next_pos) = pos
            .checked_add(8)
            .and_then(|p| p.checked_add(chunk_len))
            .and_then(|p| p.checked_add(4))
        else {
            return false;
        };
        if next_pos > hdr_len {
            if file.seek(SeekFrom::Start(pos as u64)).is_err() {
                return false;
            }
            let mut br = BufReader::new(file);
            return thumb_valid_reader(&mut br, expected_mtime);
        }
        if &kind == b"tEXt" && chunk_len <= 64 * 1024 {
            let payload = &hdr_buf[pos + 8..pos + 8 + chunk_len];
            if let Some(matched) = check_thumb_mtime_text(payload, expected_mtime) {
                return matched;
            }
        }
        pos = next_pos;
    }
    false
}

fn fit_256(src_w: u32, src_h: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 {
        return (1, 1);
    }
    if src_w <= THUMB_MAX && src_h <= THUMB_MAX {
        return (src_w, src_h);
    }
    if src_w >= src_h {
        let h = ((f64::from(src_h) * f64::from(THUMB_MAX)) / f64::from(src_w))
            .round()
            .max(1.0) as u32;
        (THUMB_MAX, h.min(THUMB_MAX))
    } else {
        let w = ((f64::from(src_w) * f64::from(THUMB_MAX)) / f64::from(src_h))
            .round()
            .max(1.0) as u32;
        (w.min(THUMB_MAX), THUMB_MAX)
    }
}

fn is_native_thumb_ext(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "jpe" | "jfif" | "webp" | "bmp" | "gif"
    )
}

fn write_thumb_png_atomic(
    dest: &Path,
    width: u32,
    height: u32,
    has_alpha: bool,
    pixels: &[u8],
    uri: &str,
    mtime: i64,
) -> io::Result<()> {
    let Some(parent) = dest.parent() else {
        return Err(io::Error::other("thumbnail path has no parent directory"));
    };
    if !parent.is_dir() {
        let _ = DirBuilder::new().recursive(true).mode(0o700).create(parent);
    }

    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = dest.file_name().and_then(|n| n.to_str()).unwrap_or("thumb");
    let tmp = parent.join(format!("{file_name}.rs-{}-{seq}", std::process::id()));

    let write_res = (|| -> io::Result<()> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        let bw = BufWriter::with_capacity(32 * 1024, file);
        let mut encoder = png::Encoder::new(bw, width, height);
        encoder.set_color(if has_alpha {
            png::ColorType::Rgba
        } else {
            png::ColorType::Rgb
        });
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        encoder
            .add_text_chunk("Thumb::URI".to_string(), uri.to_string())
            .map_err(io::Error::other)?;
        encoder
            .add_text_chunk("Thumb::MTime".to_string(), mtime.to_string())
            .map_err(io::Error::other)?;
        encoder
            .add_text_chunk("Software".to_string(), "Lucid Lens".to_string())
            .map_err(io::Error::other)?;
        let mut writer = encoder.write_header().map_err(io::Error::other)?;
        writer.write_image_data(pixels).map_err(io::Error::other)?;
        writer.finish().map_err(io::Error::other)?;
        fs::rename(&tmp, dest)
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_res
}

/// Generate or verify one Freedesktop large thumbnail natively if its format is supported.
#[must_use]
pub fn make_thumb_native(path: &Path, mtime: i64, thumb_root: &Path) -> ThumbOutcome {
    let path_str = path.to_string_lossy();
    let uri = file_uri_for_path(&path_str);
    let dest = thumb_root
        .join("large")
        .join(format!("{}.png", md5_hex(uri.as_bytes())));
    let dest_str = dest.to_string_lossy().into_owned();

    if thumb_valid(&dest, mtime) {
        return ThumbOutcome::Done(dest_str);
    }

    if !is_native_thumb_ext(path) {
        return ThumbOutcome::Fallback;
    }
    if !path.is_file() {
        return ThumbOutcome::Error("file does not exist".to_string());
    }

    let (dyn_img, target_override) = if let Some(peeked) = crate::peek_jpeg_meta(path)
        && let Some((jmeta, bytes, mut dec)) = peeked.into_full_bytes()
    {
        let target = fit_256(jmeta.oriented_width, jmeta.oriented_height);
        match crate::decode_jpeg_bytes_oriented_with(&mut dec, &bytes, &jmeta, Some(target)) {
            Some(im) => (im, Some(target)),
            None => match crate::load_oriented_image_fallback(path) {
                Some(im) => (im, None),
                None => return ThumbOutcome::Fallback,
            },
        }
    } else {
        match crate::load_oriented_image_fallback(path) {
            Some(im) => (im, None),
            None => return ThumbOutcome::Fallback,
        }
    };

    let has_alpha = dyn_img.color().has_alpha();
    let (dst_w, dst_h, pixels) = if has_alpha {
        let rgba = dyn_img.into_rgba8();
        let (src_w, src_h) = rgba.dimensions();
        let (dw, dh) = target_override.unwrap_or_else(|| fit_256(src_w, src_h));
        let buf = if (dw, dh) == (src_w, src_h) {
            rgba.into_raw()
        } else {
            let Some(resized) = crate::resize_bytes_lanczos3(
                rgba.into_raw(),
                src_w,
                src_h,
                PixelType::U8x4,
                dw,
                dh,
            ) else {
                return ThumbOutcome::Fallback;
            };
            resized
        };
        (dw, dh, buf)
    } else {
        let rgb = dyn_img.into_rgb8();
        let (src_w, src_h) = rgb.dimensions();
        let (dw, dh) = target_override.unwrap_or_else(|| fit_256(src_w, src_h));
        let buf = if (dw, dh) == (src_w, src_h) {
            rgb.into_raw()
        } else {
            let Some(resized) = crate::resize_rgb_lanczos3(rgb, dw, dh) else {
                return ThumbOutcome::Fallback;
            };
            resized
        };
        (dw, dh, buf)
    };

    match write_thumb_png_atomic(&dest, dst_w, dst_h, has_alpha, &pixels, &uri, mtime) {
        Ok(()) => ThumbOutcome::Done(dest_str),
        Err(e) => ThumbOutcome::Error(e.to_string()),
    }
}

fn default_thumb_root() -> PathBuf {
    if let Ok(cache) = std::env::var("XDG_CACHE_HOME")
        && !cache.is_empty()
    {
        return PathBuf::from(cache).join("thumbnails");
    }
    lucid_core::home_dir().join(".cache/thumbnails")
}

fn emit_worker_line(out: &Mutex<io::Stdout>, line: &WorkerLine) -> bool {
    let Ok(mut stdout) = out.lock() else {
        return false;
    };
    serde_json::to_writer(&mut *stdout, line).is_ok()
        && stdout.write_all(b"\n").is_ok()
        && stdout.flush().is_ok()
}

fn emit_item_outcome(item: &ThumbRequest, thumb_root: &Path, out: &Mutex<io::Stdout>) {
    let msg = match make_thumb_native(Path::new(&item.path), item.mtime, thumb_root) {
        ThumbOutcome::Done(thumb) => WorkerLine::Thumb {
            path: item.path.clone(),
            thumb,
        },
        ThumbOutcome::Fallback => WorkerLine::Fallback {
            path: item.path.clone(),
            fallback: true,
        },
        ThumbOutcome::Error(error) => WorkerLine::Error {
            path: item.path.clone(),
            error,
        },
    };
    let _ = emit_worker_line(out, &msg);
}

fn process_batch(
    pool_slot: &mut Option<rayon::ThreadPool>,
    items: &[ThumbRequest],
    thumb_root: &Path,
    out: &Mutex<io::Stdout>,
) -> bool {
    use rayon::prelude::*;

    if items.is_empty() {
        return true;
    }
    if items.len() == 1 {
        emit_item_outcome(&items[0], thumb_root, out);
        return true;
    }
    let pool = match pool_slot {
        Some(p) => p,
        None => {
            let threads = std::thread::available_parallelism().map_or(4, |n| n.get().clamp(2, 8));
            let Ok(built) = rayon::ThreadPoolBuilder::new().num_threads(threads).build() else {
                return false;
            };
            pool_slot.insert(built)
        }
    };
    pool.install(|| {
        items
            .par_iter()
            .for_each(|item| emit_item_outcome(item, thumb_root, out));
    });
    true
}

/// CLI entrypoint for `lucid-rs lens-thumbs [--worker] [--thumb-root <dir>]`.
pub fn run_lens_thumbs(args: &[String]) -> i32 {
    let mut worker = false;
    let mut thumb_root: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if let Some(dir) = arg.strip_prefix("--thumb-root=") {
            if dir.is_empty() {
                return 2;
            }
            thumb_root = Some(PathBuf::from(dir));
        } else {
            match arg {
                "--worker" => worker = true,
                "--thumb-root" => {
                    i += 1;
                    if let Some(dir) = args.get(i)
                        && !dir.is_empty()
                    {
                        thumb_root = Some(PathBuf::from(dir));
                    } else {
                        return 2;
                    }
                }
                _ => return 2,
            }
        }
        i += 1;
    }

    if worker {
        lucid_core::die_with_parent();
    }

    let root = thumb_root.unwrap_or_else(default_thumb_root);
    let mut pool: Option<rayon::ThreadPool> = None;
    let out = Mutex::new(io::stdout());

    if worker {
        let stdin = io::stdin();
        for line_res in BufReader::new(stdin.lock()).lines() {
            let Ok(line) = line_res else {
                break;
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(items) = serde_json::from_str::<Vec<ThumbRequest>>(trimmed)
                && !process_batch(&mut pool, &items, &root, &out)
            {
                return 1;
            }
            if !emit_worker_line(&out, &WorkerLine::Done { done: true }) {
                break;
            }
        }
        return 0;
    }

    const MAX_STDIN_BYTES: u64 = 16 * 1024 * 1024;
    let mut raw = String::new();
    if io::stdin()
        .take(MAX_STDIN_BYTES)
        .read_to_string(&mut raw)
        .is_err()
    {
        return 1;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let items: Vec<ThumbRequest> = if trimmed.starts_with('[') {
        let Ok(parsed) = serde_json::from_str(trimmed) else {
            return 2;
        };
        parsed
    } else {
        trimmed
            .lines()
            .filter_map(|l| {
                let s = l.trim();
                if s.is_empty() {
                    None
                } else {
                    serde_json::from_str::<ThumbRequest>(s).ok()
                }
            })
            .collect()
    };
    if !process_batch(&mut pool, &items, &root, &out) {
        return 1;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgb, Rgba};

    #[test]
    fn md5_rfc1321_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex(b"message digest"),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
        assert_eq!(
            md5_hex(b"abcdefghijklmnopqrstuvwxyz"),
            "c3fcd3d76192e4007dfb496cca67e13b"
        );
    }

    #[test]
    fn file_uri_matches_glib_rules() {
        assert_eq!(
            file_uri_for_path("/home/user/Pictures/a b.png"),
            "file:///home/user/Pictures/a%20b.png"
        );
        assert_eq!(
            file_uri_for_path(
                "/home/user/Pictures/тест#1?v=2&x=3%20[ok]'quote'(p)@host!$,*;+=:~.png"
            ),
            "file:///home/user/Pictures/%D1%82%D0%B5%D1%81%D1%82%231%3Fv=2&x=3%2520%5Bok%5D'quote'(p)@host!$,*%3B+=:~.png"
        );
        assert_eq!(file_uri_for_path("/a/b/"), "file:///a/b");
        assert_eq!(file_uri_for_path("/"), "file:///");
    }

    #[test]
    fn creates_and_validates_rgb_and_rgba_thumbnails() {
        let tmp_dir =
            std::env::temp_dir().join(format!("lucid-lens-thumb-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();
        let thumb_root = tmp_dir.join("thumbs");

        let rgb_path = tmp_dir.join("big.png");
        let rgb: ImageBuffer<Rgb<u8>, Vec<u8>> =
            ImageBuffer::from_pixel(600, 300, Rgb([10, 20, 30]));
        rgb.save(&rgb_path).unwrap();

        let rgba_path = tmp_dir.join("alpha.png");
        let rgba: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_pixel(120, 80, Rgba([10, 20, 30, 128]));
        rgba.save(&rgba_path).unwrap();

        let out_rgb = make_thumb_native(&rgb_path, 1700000100, &thumb_root);
        let ThumbOutcome::Done(dest_rgb) = out_rgb else {
            panic!("expected Done, got {out_rgb:?}");
        };
        assert!(thumb_valid(Path::new(&dest_rgb), 1700000100));
        assert!(!thumb_valid(Path::new(&dest_rgb), 1700000101));
        assert_eq!(image::image_dimensions(&dest_rgb).unwrap(), (256, 128));

        let out_rgba = make_thumb_native(&rgba_path, 1700000200, &thumb_root);
        let ThumbOutcome::Done(dest_rgba) = out_rgba else {
            panic!("expected Done, got {out_rgba:?}");
        };
        assert!(thumb_valid(Path::new(&dest_rgba), 1700000200));
        let loaded = image::open(&dest_rgba).unwrap();
        assert!(loaded.color().has_alpha());
        assert_eq!((loaded.width(), loaded.height()), (120, 80));

        assert_eq!(
            make_thumb_native(&tmp_dir.join("clip.mp4"), 1, &thumb_root),
            ThumbOutcome::Fallback
        );
        assert_eq!(
            make_thumb_native(&tmp_dir.join("photo.heic"), 1, &thumb_root),
            ThumbOutcome::Fallback
        );

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn creates_jpeg_thumbnail_with_dct_scaling_and_handles_corrupt() {
        let tmp_dir =
            std::env::temp_dir().join(format!("lucid-lens-tj-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();
        let thumb_root = tmp_dir.join("thumbs");

        let jpg_path = tmp_dir.join("photo.jpg");
        let tmp_jpg = crate::next_tmp_path(&tmp_dir, "photo", "tmp.jpg");
        let rgb = image::RgbImage::from_fn(1920, 1080, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 120])
        });
        assert!(crate::write_jpeg_atomic_at(
            rgb.as_raw(),
            1920,
            1080,
            90,
            &tmp_jpg,
            &jpg_path
        ));

        let out = make_thumb_native(&jpg_path, 1700000300, &thumb_root);
        let ThumbOutcome::Done(dest) = out else {
            panic!("expected Done, got {out:?}");
        };
        assert!(thumb_valid(Path::new(&dest), 1700000300));
        assert_eq!(image::image_dimensions(&dest).unwrap(), (256, 144));

        let bad_jpg = tmp_dir.join("corrupt.jpg");
        fs::write(&bad_jpg, b"\xff\xd8\xff\xe0bad").unwrap();
        assert_eq!(
            make_thumb_native(&bad_jpg, 1, &thumb_root),
            ThumbOutcome::Fallback
        );
        assert!(matches!(
            make_thumb_native(&tmp_dir.join("missing.jpg"), 1, &thumb_root),
            ThumbOutcome::Error(_)
        ));

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn thumb_valid_handles_valid_corrupt_and_large_header_pngs() {
        let tmp_dir =
            std::env::temp_dir().join(format!("lucid-lens-hdr-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();

        // Build a valid PNG with > 5 KB of tEXt chunk before Thumb::MTime + IDAT.
        let large_png = tmp_dir.join("large_hdr.png");
        {
            let file = File::create(&large_png).unwrap();
            let mut enc = png::Encoder::new(file, 4, 4);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            enc.add_text_chunk("Padding".to_owned(), "x".repeat(5000))
                .unwrap();
            enc.add_text_chunk("Thumb::MTime".to_owned(), "1700000999".to_owned())
                .unwrap();
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&[128u8; 4 * 4 * 3]).unwrap();
            w.finish().unwrap();
        }
        assert!(thumb_valid(&large_png, 1700000999));
        assert!(!thumb_valid(&large_png, 1700000998));

        // Truncated / corrupt IEND tail must fail.
        let corrupt_png = tmp_dir.join("corrupt.png");
        let mut bytes = fs::read(&large_png).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        fs::write(&corrupt_png, &bytes).unwrap();
        assert!(!thumb_valid(&corrupt_png, 1700000999));

        // Too short file fails.
        let tiny = tmp_dir.join("tiny.png");
        fs::write(&tiny, b"\x89PNG\r\n\x1a\nshort").unwrap();
        assert!(!thumb_valid(&tiny, 0));

        // Deserialize mtime accepts int and float without Value intermediate.
        let req_int: ThumbRequest =
            serde_json::from_str(r#"{"path":"/a.png","mtime":1700000100}"#).unwrap();
        assert_eq!(req_int.mtime, 1700000100);
        let req_flt: ThumbRequest =
            serde_json::from_str(r#"{"path":"/a.png","mtime":1700000100.9}"#).unwrap();
        assert_eq!(req_flt.mtime, 1700000100);

        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
