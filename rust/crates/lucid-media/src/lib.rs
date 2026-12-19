//! Wallpaper directory lister & parallel SIMD thumbnailer (`wallpaper-thumbs`).
//!
//! Pure media matching, cache key, listing format, and cover-crop math were
//! ported and verified via `rust-anything` (`thumbs-helpers-rs`: 1343/1343 cases, 100% coverage).

use fast_image_resize::images::Image;
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use image::codecs::jpeg::JpegEncoder;
use image::metadata::Orientation;
use image::{DynamicImage, GrayImage, ImageDecoder, ImageReader, RgbImage};
use rayon::prelude::*;

pub mod lens_thumbs;
pub mod shot;
pub mod wall;
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};
pub use wall::run_wallpaper_mode;

const THUMB_W: u32 = 680;
const THUMB_H: u32 = 422;
const CACHE_SUBDIR: &str = "680x422";
const MAX_AGE_SECS: u64 = 120 * 24 * 3600;
const FFMPEG_TIMEOUT: Duration = Duration::from_secs(30);
const JPEG_PEEK_BYTES: usize = 64 * 1024;
pub(crate) const MAX_IMAGE_DIM: u32 = 32_768;
pub(crate) const MAX_IMAGE_ALLOC: u64 = 512 * 1024 * 1024;
const MAX_JPEG_FILE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_WORKER_STDIN_BYTES: u64 = 32 * 1024 * 1024;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn next_tmp_path(dir: &Path, prefix: &str, ext: &str) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(".{prefix}.{}.{seq}.{ext}", std::process::id()))
}

pub(crate) fn safe_image_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIM);
    limits.max_image_height = Some(MAX_IMAGE_DIM);
    limits.max_alloc = Some(MAX_IMAGE_ALLOC);
    limits
}

fn posix_ext(path: &str) -> &str {
    let sep_idx = path.rfind('/').map(|i| i as isize).unwrap_or(-1);
    let mut fname_idx = (sep_idx + 1) as usize;
    let Some(dot_idx) = path.rfind('.') else {
        return "";
    };
    if (dot_idx as isize) <= sep_idx {
        return "";
    }
    let bytes = path.as_bytes();
    while fname_idx < dot_idx {
        if bytes[fname_idx] != b'.' {
            return &path[dot_idx + 1..];
        }
        fname_idx += 1;
    }
    ""
}

fn is_video(path: &str) -> bool {
    matches!(
        posix_ext(path).to_ascii_lowercase().as_str(),
        "mp4" | "webm" | "mkv" | "mov" | "m4v"
    )
}

fn is_supported_image(path: &str) -> bool {
    matches!(
        posix_ext(path).to_ascii_lowercase().as_str(),
        "jpg" | "jpeg" | "png" | "webp"
    )
}

fn is_supported_any(path: &str, live: bool) -> bool {
    is_supported_image(path) || (live && is_video(path))
}

fn thumb_cache_key(ino: u64, size: u64, mtime_sec: i64, mtime_nsec: i64) -> String {
    let ns = mtime_nsec.clamp(0, 999_999_999);
    format!("{ino}-{size}-{mtime_sec}.{ns:09}0.jpg")
}

fn cover_crop_rect(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> (f64, f64, f64, f64) {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return (0.0, 0.0, f64::from(src_w), f64::from(src_h));
    }
    let sw = f64::from(src_w);
    let sh = f64::from(src_h);
    let dw = f64::from(dst_w);
    let dh = f64::from(dst_h);
    let (left, top, mut cw, mut ch) = if sw * dh >= sh * dw {
        let cw = (sh * (dw / dh)).min(sw);
        let left = ((sw - cw) * 0.5).max(0.0);
        (left, 0.0, cw.min(sw - left), sh)
    } else {
        let ch = (sw * (dh / dw)).min(sh);
        let top = ((sh - ch) * 0.5).max(0.0);
        (0.0, top, sw, ch.min(sh - top))
    };
    while left + cw > sw && cw > 0.0 {
        cw = f64::from_bits(cw.to_bits() - 1);
    }
    while top + ch > sh && ch > 0.0 {
        ch = f64::from_bits(ch.to_bits() - 1);
    }
    (left, top, cw, ch)
}

#[cfg_attr(not(test), allow(dead_code))]
fn cover_scale_dims(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> (u32, u32, u32, u32) {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return (dst_w.max(1), dst_h.max(1), 0, 0);
    }
    let scale = f64::max(
        f64::from(dst_w) / f64::from(src_w),
        f64::from(dst_h) / f64::from(src_h),
    );
    let scaled_w = dst_w.max((f64::from(src_w) * scale).round_ties_even() as u32);
    let scaled_h = dst_h.max((f64::from(src_h) * scale).round_ties_even() as u32);
    let crop_x = (scaled_w - dst_w) / 2;
    let crop_y = (scaled_h - dst_h) / 2;
    (scaled_w, scaled_h, crop_x, crop_y)
}

fn thumbs_dir() -> PathBuf {
    lucid_core::home_dir()
        .join(".cache/lucid/wallpaper-thumbs")
        .join(CACHE_SUBDIR)
}

fn configure_setsid(cmd: &mut Command) {
    // SAFETY: `setsid()` is async-signal-safe and takes no pointers.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() != Some(libc::EPERM) {
                    return Err(err);
                }
            }
            Ok(())
        });
    }
}

fn spawn_detached_setsid(cmd: &mut Command) {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_setsid(cmd);
    let _ = cmd.spawn();
}

/// Entrypoint for `lucid-rs wallpaper-thumbs <dir> [live] [--also <file>]`.
pub fn run_list(args: &[String]) -> i32 {
    let Some(dir) = args.first().map(String::as_str) else {
        return 0;
    };
    let dir_path = Path::new(dir);
    if dir.is_empty() || !dir_path.is_dir() {
        return 0;
    }

    let mut idx = 1usize;
    let mut live = false;
    if args.get(idx).is_some_and(|a| a == "live") {
        live = true;
        idx += 1;
    }
    let mut also = "";
    if args.get(idx).is_some_and(|a| a == "--also")
        && let Some(val) = args.get(idx + 1)
    {
        also = val.as_str();
    }

    let thumbs = thumbs_dir();
    let mut existing_thumbs: HashSet<OsString> = HashSet::new();
    if let Ok(rd) = fs::read_dir(&thumbs) {
        for entry in rd.flatten() {
            let is_file = entry.file_type().is_ok_and(|ft| {
                ft.is_file() || (ft.is_symlink() && entry.metadata().is_ok_and(|m| m.is_file()))
            });
            if is_file {
                existing_thumbs.insert(entry.file_name());
            }
        }
    }

    let mut missing: Vec<(String, String)> = Vec::new();
    let stdout = io::stdout();
    let mut out = BufWriter::new(stdout.lock());

    let dir_trimmed = dir.trim_end_matches('/');
    if !also.is_empty() {
        let also_path = Path::new(also);
        let also_parent = also_path
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        if also_parent != dir_trimmed
            && is_supported_any(also, true)
            && let Ok(meta) = fs::metadata(also_path)
            && meta.is_file()
        {
            let key = thumb_cache_key(meta.ino(), meta.size(), meta.mtime(), meta.mtime_nsec());
            let thumb_path = thumbs.join(&key);
            let thumb_str = thumb_path.to_string_lossy().into_owned();
            let kind = if is_video(also) { "video" } else { "" };
            if existing_thumbs.contains(OsStr::new(&key)) {
                let _ = writeln!(out, "{also}\t{thumb_str}\t{kind}\ttemp");
            } else {
                let _ = writeln!(out, "{also}\t\t{kind}\ttemp");
                missing.push((also.to_owned(), thumb_str));
            }
        }
    }

    let mut entries: Vec<(String, String, OsString, bool)> = Vec::new();
    if let Ok(rd) = fs::read_dir(dir_path) {
        for entry in rd.flatten() {
            let p = entry.path();
            let p_str = p.to_string_lossy().into_owned();
            if !is_supported_any(&p_str, live) {
                continue;
            }
            let Ok(meta) = fs::metadata(&p) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let key = thumb_cache_key(meta.ino(), meta.size(), meta.mtime(), meta.mtime_nsec());
            let thumb_str = thumbs.join(&key).to_string_lossy().into_owned();
            let vid = is_video(&p_str);
            entries.push((p_str, thumb_str, OsString::from(key), vid));
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    for (path_str, thumb_str, key_os, vid) in entries {
        let kind_col = if vid { "\tvideo" } else { "" };
        if existing_thumbs.contains(&key_os) {
            let _ = writeln!(out, "{path_str}\t{thumb_str}{kind_col}");
        } else {
            let _ = writeln!(out, "{path_str}\t{kind_col}");
            missing.push((path_str, thumb_str));
        }
    }
    let _ = out.flush();

    let wall_script =
        lucid_core::home_dir().join(".config/hypr/scripts/wallpaper/set-wallpaper.sh");
    if let Ok(meta) = fs::metadata(&wall_script)
        && meta.is_file()
        && (meta.permissions().mode() & 0o111) != 0
    {
        let mut cmd = Command::new(&wall_script);
        cmd.arg("--warm");
        if live {
            cmd.arg("--live");
        }
        cmd.arg(dir);
        spawn_detached_setsid(&mut cmd);
    }

    if !missing.is_empty()
        && let Ok(exe) = std::env::current_exe()
    {
        let mut cmd = Command::new(exe);
        cmd.arg("wallpaper-thumbs-worker")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        configure_setsid(&mut cmd);
        if let Ok(mut child) = cmd.spawn()
            && let Some(mut stdin) = child.stdin.take()
        {
            for (src, dst) in missing {
                let _ = writeln!(stdin, "{src}\t{dst}");
            }
            let _ = stdin.flush();
        }
    }

    0
}

fn parse_magick_geom(g: &str) -> Option<(i64, i64, i64, i64)> {
    let (w_str, rest) = g.split_once('x')?;
    if w_str.is_empty() || !w_str.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let w: i64 = w_str.parse().ok()?;
    let h_end = rest.find(['+', '-'])?;
    if h_end == 0 {
        return None;
    }
    let h_str = &rest[..h_end];
    if !h_str.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let h: i64 = h_str.parse().ok()?;
    let after_h = &rest[h_end..];
    let y_start = after_h[1..].find(['+', '-'])? + 1;
    let x_str = &after_h[..y_start];
    let y_str = &after_h[y_start..];
    if x_str.len() < 2
        || y_str.len() < 2
        || !x_str[1..].chars().all(|c| c.is_ascii_digit())
        || !y_str[1..].chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let x: i64 = x_str.parse().ok()?;
    let y: i64 = y_str.parse().ok()?;
    Some((x, y, w, h))
}

#[must_use]
pub fn parse_crop(geom: &str, img_w: u32, img_h: u32) -> Option<(u32, u32, u32, u32)> {
    let g = geom.trim();
    if g.is_empty() {
        return None;
    }
    let (x, y, w, h) = if let Some(parsed) = parse_magick_geom(g) {
        parsed
    } else {
        let parts: Vec<i64> = g
            .split(',')
            .map(|p| {
                p.trim()
                    .parse::<f64>()
                    .ok()
                    .map(|v| v.round_ties_even() as i64)
            })
            .collect::<Option<Vec<i64>>>()?;
        if parts.len() != 4 {
            return None;
        }
        (parts[0], parts[1], parts[2], parts[3])
    };
    if w <= 0 || h <= 0 {
        return None;
    }
    let x0 = x.clamp(0, i64::from(img_w));
    let y0 = y.clamp(0, i64::from(img_h));
    let x1 = x.saturating_add(w).clamp(x0, i64::from(img_w));
    let y1 = y.saturating_add(h).clamp(y0, i64::from(img_h));
    Some((x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32))
}

pub(crate) fn orientation_swaps_axes(o: Orientation) -> bool {
    matches!(
        o,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    )
}

pub(crate) fn parse_jpeg_exif_orientation(data: &[u8]) -> Orientation {
    if data.get(0..2) != Some(&[0xFF, 0xD8]) {
        return Orientation::NoTransforms;
    }
    let mut pos = 2usize;
    while pos < data.len() {
        while pos < data.len() && data[pos] == 0xFF {
            pos += 1;
        }
        let Some(&marker) = data.get(pos) else {
            break;
        };
        pos += 1;
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            continue;
        }
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        let Some(len_bytes) = data.get(pos..pos + 2) else {
            break;
        };
        let seg_len = usize::from(u16::from_be_bytes([len_bytes[0], len_bytes[1]]));
        if seg_len < 2 {
            break;
        }
        let payload_start = pos + 2;
        let payload_end = payload_start.saturating_add(seg_len - 2);
        let Some(seg) = data.get(payload_start..payload_end) else {
            break;
        };
        if marker == 0xE1 && seg.starts_with(b"Exif\0\0") {
            let tiff = &seg[6..];
            let le = match tiff.get(0..4) {
                Some(b"II*\0") => true,
                Some(b"MM\0*") => false,
                _ => return Orientation::NoTransforms,
            };
            let read_u16 = |off: usize| -> Option<u16> {
                let b = tiff.get(off..off + 2)?;
                Some(if le {
                    u16::from_le_bytes([b[0], b[1]])
                } else {
                    u16::from_be_bytes([b[0], b[1]])
                })
            };
            let read_u32 = |off: usize| -> Option<u32> {
                let b = tiff.get(off..off + 4)?;
                Some(if le {
                    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
                } else {
                    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
                })
            };
            let Some(ifd0) = read_u32(4).map(|v| v as usize) else {
                return Orientation::NoTransforms;
            };
            let Some(count) = read_u16(ifd0).map(usize::from) else {
                return Orientation::NoTransforms;
            };
            for i in 0..count.min(256) {
                let Some(entry_off) = ifd0.checked_add(2).and_then(|v| v.checked_add(i * 12))
                else {
                    break;
                };
                if read_u16(entry_off) == Some(0x0112)
                    && read_u16(entry_off + 2) == Some(3)
                    && read_u32(entry_off + 4) == Some(1)
                    && let Some(val) = read_u16(entry_off + 8)
                    && let Some(o) = u8::try_from(val).ok().and_then(Orientation::from_exif)
                {
                    return o;
                }
            }
            return Orientation::NoTransforms;
        }
        pos = payload_end;
    }
    Orientation::NoTransforms
}

pub(crate) struct JpegMeta {
    pub(crate) raw_width: usize,
    pub(crate) raw_height: usize,
    pub(crate) oriented_width: u32,
    pub(crate) oriented_height: u32,
    pub(crate) colorspace: turbojpeg::Colorspace,
    pub(crate) orientation: Orientation,
}

pub(crate) struct PeekedJpeg {
    pub(crate) meta: JpegMeta,
    pub(crate) dec: turbojpeg::Decompressor,
    prefix: Vec<u8>,
    file: File,
    file_len: u64,
    eof: bool,
}

impl PeekedJpeg {
    pub(crate) fn into_full_bytes(
        mut self,
    ) -> Option<(JpegMeta, Vec<u8>, turbojpeg::Decompressor)> {
        if !self.eof {
            let remaining = self.file_len.saturating_sub(self.prefix.len() as u64);
            self.prefix
                .reserve((remaining as usize).min(16 * 1024 * 1024));
            let limit = MAX_JPEG_FILE_BYTES.saturating_sub(self.prefix.len() as u64);
            self.file.take(limit).read_to_end(&mut self.prefix).ok()?;
        }
        Some((self.meta, self.prefix, self.dec))
    }
}

fn read_prefix(file: &mut File, cap: usize) -> io::Result<(Vec<u8>, bool)> {
    let mut buf = Vec::with_capacity(cap);
    let mut chunk = [0u8; 8192];
    let mut eof = false;
    while buf.len() < cap {
        let to_read = (cap - buf.len()).min(chunk.len());
        match file.read(&mut chunk[..to_read]) {
            Ok(0) => {
                eof = true;
                break;
            }
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok((buf, eof))
}

pub(crate) fn peek_jpeg_meta(src: &Path) -> Option<PeekedJpeg> {
    let meta = fs::metadata(src).ok()?;
    if !meta.is_file() || meta.len() > MAX_JPEG_FILE_BYTES || meta.len() < 3 {
        return None;
    }
    let mut file = File::open(src).ok()?;
    let peek_cap = (meta.len() as usize).min(JPEG_PEEK_BYTES);
    let (mut prefix, mut eof) = read_prefix(&mut file, peek_cap).ok()?;
    if prefix.get(0..3) != Some(&[0xFF, 0xD8, 0xFF]) {
        return None;
    }

    let mut dec = turbojpeg::Decompressor::new().ok()?;
    dec.set_max_memory(Some(MAX_IMAGE_ALLOC as usize)).ok()?;
    let header = match dec.read_header(&prefix) {
        Ok(h) => h,
        Err(_) if !eof => {
            let limit = MAX_JPEG_FILE_BYTES.saturating_sub(prefix.len() as u64);
            (&mut file).take(limit).read_to_end(&mut prefix).ok()?;
            eof = true;
            dec.read_header(&prefix).ok()?
        }
        Err(_) => return None,
    };

    let w_u32 = u32::try_from(header.width).ok()?;
    let h_u32 = u32::try_from(header.height).ok()?;
    if w_u32 == 0 || h_u32 == 0 || w_u32 > MAX_IMAGE_DIM || h_u32 > MAX_IMAGE_DIM {
        return None;
    }
    if matches!(
        header.colorspace,
        turbojpeg::Colorspace::CMYK | turbojpeg::Colorspace::YCCK
    ) {
        return None;
    }
    let orientation = parse_jpeg_exif_orientation(&prefix);
    let (oriented_width, oriented_height) = if orientation_swaps_axes(orientation) {
        (h_u32, w_u32)
    } else {
        (w_u32, h_u32)
    };
    Some(PeekedJpeg {
        meta: JpegMeta {
            raw_width: header.width,
            raw_height: header.height,
            oriented_width,
            oriented_height,
            colorspace: header.colorspace,
            orientation,
        },
        dec,
        prefix,
        file,
        file_len: meta.len(),
        eof,
    })
}

pub(crate) fn choose_dct_scaling_factor(
    raw_w: usize,
    raw_h: usize,
    orientation: Orientation,
    target_w: u32,
    target_h: u32,
) -> turbojpeg::ScalingFactor {
    let (req_raw_w, req_raw_h) = if orientation_swaps_axes(orientation) {
        (target_h as usize, target_w as usize)
    } else {
        (target_w as usize, target_h as usize)
    };
    let mut best = turbojpeg::ScalingFactor::ONE;
    let mut best_pixels = usize::MAX;
    for sf in turbojpeg::Decompressor::supported_scaling_factors() {
        if sf.num() > sf.denom() {
            continue;
        }
        let sw = sf.scale(raw_w);
        let sh = sf.scale(raw_h);
        if sw >= req_raw_w && sh >= req_raw_h {
            let px = sw.saturating_mul(sh);
            if px < best_pixels {
                best_pixels = px;
                best = sf;
            }
        }
    }
    best
}

pub(crate) fn decode_jpeg_bytes_oriented_with(
    dec: &mut turbojpeg::Decompressor,
    bytes: &[u8],
    meta: &JpegMeta,
    target_dims: Option<(u32, u32)>,
) -> Option<DynamicImage> {
    let sf = match target_dims {
        Some((tw, th)) if tw > 0 && th > 0 => {
            choose_dct_scaling_factor(meta.raw_width, meta.raw_height, meta.orientation, tw, th)
        }
        _ => turbojpeg::ScalingFactor::ONE,
    };
    dec.set_scaling_factor(sf).ok()?;
    let out_w = sf.scale(meta.raw_width);
    let out_h = sf.scale(meta.raw_height);
    let out_w_u32 = u32::try_from(out_w).ok()?;
    let out_h_u32 = u32::try_from(out_h).ok()?;
    if out_w_u32 == 0 || out_h_u32 == 0 || out_w_u32 > MAX_IMAGE_DIM || out_h_u32 > MAX_IMAGE_DIM {
        return None;
    }

    let (format, bpp) = if meta.colorspace == turbojpeg::Colorspace::Gray {
        (turbojpeg::PixelFormat::GRAY, 1usize)
    } else {
        (turbojpeg::PixelFormat::RGB, 3usize)
    };
    let pitch = out_w.checked_mul(bpp)?;
    let total_bytes = out_h.checked_mul(pitch)?;
    if u64::try_from(total_bytes).ok()? > MAX_IMAGE_ALLOC {
        return None;
    }
    let mut pixels = vec![0u8; total_bytes];
    let mut tj_img = turbojpeg::Image {
        pixels: pixels.as_mut_slice(),
        width: out_w,
        pitch,
        height: out_h,
        format,
    };
    dec.decompress(bytes, tj_img.as_deref_mut()).ok()?;

    let mut dyn_img = if format == turbojpeg::PixelFormat::GRAY {
        DynamicImage::ImageLuma8(GrayImage::from_raw(out_w_u32, out_h_u32, pixels)?)
    } else {
        DynamicImage::ImageRgb8(RgbImage::from_raw(out_w_u32, out_h_u32, pixels)?)
    };
    dyn_img.apply_orientation(meta.orientation);
    Some(dyn_img)
}

pub(crate) fn load_oriented_image_fallback(src: &Path) -> Option<DynamicImage> {
    if !fs::metadata(src).is_ok_and(|m| m.is_file()) {
        return None;
    }
    let mut reader = ImageReader::open(src).ok()?.with_guessed_format().ok()?;
    reader.limits(safe_image_limits());
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut dyn_img = DynamicImage::from_decoder(decoder).ok()?;
    dyn_img.apply_orientation(orientation);
    Some(dyn_img)
}

pub(crate) fn load_oriented_image_for_target(
    src: &Path,
    target_dims: Option<(u32, u32)>,
) -> Option<DynamicImage> {
    if let Some(peeked) = peek_jpeg_meta(src)
        && let Some((meta, bytes, mut dec)) = peeked.into_full_bytes()
        && let Some(img) = decode_jpeg_bytes_oriented_with(&mut dec, &bytes, &meta, target_dims)
    {
        return Some(img);
    }
    load_oriented_image_fallback(src)
}

#[must_use]
pub fn load_oriented_image(src: &Path) -> Option<DynamicImage> {
    load_oriented_image_for_target(src, None)
}

pub(crate) fn resize_bytes_with(
    raw: Vec<u8>,
    src_w: u32,
    src_h: u32,
    pixel_type: PixelType,
    dst_w: u32,
    dst_h: u32,
    filter: FilterType,
) -> Option<Vec<u8>> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return None;
    }
    let src_image = Image::from_vec_u8(src_w, src_h, raw, pixel_type).ok()?;
    let mut dst_image = Image::new(dst_w, dst_h, pixel_type);
    let mut resizer = Resizer::new();
    let opts = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(filter));
    resizer.resize(&src_image, &mut dst_image, &opts).ok()?;
    Some(dst_image.into_vec())
}

pub(crate) fn resize_bytes_lanczos3(
    raw: Vec<u8>,
    src_w: u32,
    src_h: u32,
    pixel_type: PixelType,
    dst_w: u32,
    dst_h: u32,
) -> Option<Vec<u8>> {
    resize_bytes_with(
        raw,
        src_w,
        src_h,
        pixel_type,
        dst_w,
        dst_h,
        FilterType::Lanczos3,
    )
}

#[must_use]
pub fn resize_rgb_lanczos3(rgb: RgbImage, dst_w: u32, dst_h: u32) -> Option<Vec<u8>> {
    let (src_w, src_h) = rgb.dimensions();
    resize_bytes_lanczos3(rgb.into_raw(), src_w, src_h, PixelType::U8x3, dst_w, dst_h)
}

#[must_use]
pub fn resize_rgb_bilinear(rgb: RgbImage, dst_w: u32, dst_h: u32) -> Option<Vec<u8>> {
    let (src_w, src_h) = rgb.dimensions();
    resize_bytes_with(
        rgb.into_raw(),
        src_w,
        src_h,
        PixelType::U8x3,
        dst_w,
        dst_h,
        FilterType::Bilinear,
    )
}

pub(crate) fn write_jpeg_atomic_at(
    rgb: &[u8],
    w: u32,
    h: u32,
    quality: u8,
    tmp_path: &Path,
    dst: &Path,
) -> bool {
    let expected = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(3));
    if expected != Some(rgb.len()) || w == 0 || h == 0 {
        return false;
    }

    let tj_encoded = (|| -> Option<turbojpeg::OwnedBuf> {
        let mut comp = turbojpeg::Compressor::new().ok()?;
        comp.set_quality(i32::from(quality)).ok()?;
        comp.set_subsamp(turbojpeg::Subsamp::Sub2x2).ok()?;
        let tj_img = turbojpeg::Image {
            pixels: rgb,
            width: w as usize,
            pitch: (w as usize) * 3,
            height: h as usize,
            format: turbojpeg::PixelFormat::RGB,
        };
        comp.compress_to_owned(tj_img).ok()
    })();

    let write_ok = (|| -> bool {
        let Ok(file) = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(tmp_path)
        else {
            return false;
        };
        let mut writer = BufWriter::new(file);
        if let Some(buf) = tj_encoded {
            return writer.write_all(&buf).is_ok() && writer.flush().is_ok();
        }
        let mut enc = JpegEncoder::new_with_quality(&mut writer, quality);
        if enc
            .encode(rgb, w, h, image::ExtendedColorType::Rgb8)
            .is_err()
        {
            return false;
        }
        writer.flush().is_ok()
    })();

    if write_ok && fs::rename(tmp_path, dst).is_ok() {
        true
    } else {
        let _ = fs::remove_file(tmp_path);
        false
    }
}

fn generate_image_thumb_with(src: &Path, dst: &Path, resizer: &mut Resizer) -> bool {
    let dyn_img = if let Some(peeked) = peek_jpeg_meta(src)
        && let Some((meta, bytes, mut dec)) = peeked.into_full_bytes()
    {
        let (target_w, target_h, _, _) =
            cover_scale_dims(meta.oriented_width, meta.oriented_height, THUMB_W, THUMB_H);
        match decode_jpeg_bytes_oriented_with(&mut dec, &bytes, &meta, Some((target_w, target_h))) {
            Some(img) => img,
            None => match load_oriented_image_fallback(src) {
                Some(img) => img,
                None => return false,
            },
        }
    } else {
        match load_oriented_image_fallback(src) {
            Some(img) => img,
            None => return false,
        }
    };

    let rgb = dyn_img.into_rgb8();
    let (src_w, src_h) = rgb.dimensions();
    if src_w == 0 || src_h == 0 {
        return false;
    }

    let out_buf = if (src_w, src_h) == (THUMB_W, THUMB_H) {
        rgb.into_raw()
    } else {
        let (left, top, crop_w, crop_h) = cover_crop_rect(src_w, src_h, THUMB_W, THUMB_H);
        let Ok(src_image) = Image::from_vec_u8(src_w, src_h, rgb.into_raw(), PixelType::U8x3)
        else {
            return false;
        };
        let mut dst_image = Image::new(THUMB_W, THUMB_H, PixelType::U8x3);
        let opts = ResizeOptions::new()
            .resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3))
            .crop(left, top, crop_w, crop_h);
        if resizer.resize(&src_image, &mut dst_image, &opts).is_err() {
            return false;
        }
        dst_image.into_vec()
    };

    let parent = dst
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let tmp_path = next_tmp_path(parent, "thumb", "tmp.jpg");
    write_jpeg_atomic_at(&out_buf, THUMB_W, THUMB_H, 90, &tmp_path, dst)
}

fn generate_image_thumb(src: &Path, dst: &Path) -> bool {
    let mut resizer = Resizer::new();
    generate_image_thumb_with(src, dst, &mut resizer)
}

fn generate_video_thumb(src: &Path, dst: &Path) -> bool {
    let parent = dst
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let tmp_path = next_tmp_path(parent, "vthumb", "tmp.jpg");
    let filter = format!(
        "scale={THUMB_W}:{THUMB_H}:force_original_aspect_ratio=increase,crop={THUMB_W}:{THUMB_H}"
    );
    let Ok(mut child) = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-threads", "1", "-i"])
        .arg(src)
        .args(["-frames:v", "1", "-vf", &filter, "-q:v", "3"])
        .arg(&tmp_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        let _ = fs::remove_file(&tmp_path);
        return false;
    };

    let deadline = Instant::now() + FFMPEG_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };

    if status.is_some_and(|s| s.success()) && fs::rename(&tmp_path, dst).is_ok() {
        true
    } else {
        let _ = fs::remove_file(&tmp_path);
        false
    }
}

/// Entrypoint for `lucid-rs wallpaper-thumbs-worker`.
pub fn run_worker() -> i32 {
    let mut input = String::new();
    if io::stdin()
        .take(MAX_WORKER_STDIN_BYTES)
        .read_to_string(&mut input)
        .is_err()
    {
        return 0;
    }

    let jobs: Vec<(String, String)> = input
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(s, d)| (s.to_owned(), d.to_owned()))
        .collect();
    if jobs.is_empty() {
        return 0;
    }

    let thumbs = thumbs_dir();
    if fs::create_dir_all(&thumbs).is_err() {
        return 1;
    }

    let lock_path = thumbs.join(".lock");
    let Ok(lock_file) = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
    else {
        return 0;
    };
    if lock_file.try_lock().is_err() {
        return 0;
    }

    // SAFETY: `setpriority(PRIO_PROCESS, 0, 19)` lowers only this process's nice value.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 19);
    }

    let uncached: Vec<(&str, &str)> = jobs
        .iter()
        .map(|(s, d)| (s.as_str(), d.as_str()))
        .filter(|(_, dst)| !Path::new(dst).is_file())
        .collect();

    if uncached.len() == 1 {
        let (src, dst) = uncached[0];
        let src_path = Path::new(src);
        let dst_path = Path::new(dst);
        if is_video(src) {
            let _ = generate_video_thumb(src_path, dst_path);
        } else {
            let _ = generate_image_thumb(src_path, dst_path);
        }
    } else if uncached.len() > 1 {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get().clamp(1, 4))
            .unwrap_or(2)
            .min(uncached.len());
        if let Ok(pool) = rayon::ThreadPoolBuilder::new().num_threads(threads).build() {
            pool.install(|| {
                uncached
                    .par_iter()
                    .for_each_init(Resizer::new, |resizer, &(src, dst)| {
                        let dst_path = Path::new(dst);
                        let src_path = Path::new(src);
                        if is_video(src) {
                            let _ = generate_video_thumb(src_path, dst_path);
                        } else {
                            let _ = generate_image_thumb_with(src_path, dst_path, resizer);
                        }
                    });
            });
        }
    }

    let now = SystemTime::now();
    if let Ok(rd) = fs::read_dir(&thumbs) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().is_some_and(|e| e == "jpg")
                && let Ok(meta) = entry.metadata()
                && meta.is_file()
                && let Ok(mtime) = meta.modified()
                && let Ok(age) = now.duration_since(mtime)
                && age > Duration::from_secs(MAX_AGE_SECS)
            {
                let _ = fs::remove_file(p);
            }
        }
    }

    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgb};

    #[test]
    fn generates_exact_680x422_jpeg_thumbnail() {
        let dir = std::env::temp_dir().join(format!("lucid_thumbs_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        let src = dir.join("wall.png");
        let dst = dir.join("thumb.jpg");
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(1920, 1080, |x, y| {
            Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        });
        img.save(&src).unwrap();
        assert!(generate_image_thumb(&src, &dst));
        let out_dims = image::image_dimensions(&dst).unwrap();
        assert_eq!(out_dims, (THUMB_W, THUMB_H));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn turbojpeg_roundtrip_dct_scale_and_corrupt_rejection() {
        let dir = std::env::temp_dir().join(format!("lucid_tj_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let src_jpg = dir.join("src.jpg");
        let tmp_jpg = next_tmp_path(&dir, "src", "tmp.jpg");
        let rgb = RgbImage::from_fn(1920, 1080, |x, y| {
            Rgb([(x % 256) as u8, (y % 256) as u8, 64])
        });
        assert!(write_jpeg_atomic_at(
            rgb.as_raw(),
            1920,
            1080,
            92,
            &tmp_jpg,
            &src_jpg
        ));

        let full = load_oriented_image(&src_jpg).unwrap();
        assert_eq!((full.width(), full.height()), (1920, 1080));

        let scaled = load_oriented_image_for_target(&src_jpg, Some((680, 422))).unwrap();
        assert!(scaled.width() >= 680 && scaled.height() >= 422);
        assert!(scaled.width() < 1920 && scaled.height() < 1080);

        let thumb_jpg = dir.join("thumb.jpg");
        assert!(generate_image_thumb(&src_jpg, &thumb_jpg));
        assert_eq!(
            image::image_dimensions(&thumb_jpg).unwrap(),
            (THUMB_W, THUMB_H)
        );

        let corrupt = dir.join("corrupt.jpg");
        fs::write(&corrupt, b"\xff\xd8\xff\xe0garbage").unwrap();
        assert!(load_oriented_image(&corrupt).is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn generate_image_thumb_cover_crops_wide_tall_and_small_images() {
        let dir = std::env::temp_dir().join(format!("lucid_crop_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let mut resizer = Resizer::new();
        for (name, w, h) in [
            ("wide.png", 2000u32, 800u32),
            ("tall.png", 800u32, 2000u32),
            ("exact.png", THUMB_W, THUMB_H),
            ("small.png", 200u32, 100u32),
        ] {
            let src = dir.join(name);
            let dst = dir.join(format!("{name}.jpg"));
            let img: ImageBuffer<Rgb<u8>, Vec<u8>> =
                ImageBuffer::from_fn(w, h, |x, y| Rgb([(x % 256) as u8, (y % 256) as u8, 96]));
            img.save(&src).unwrap();
            assert!(
                generate_image_thumb_with(&src, &dst, &mut resizer),
                "{name}"
            );
            assert_eq!(image::image_dimensions(&dst).unwrap(), (THUMB_W, THUMB_H));
        }

        // Verify peek_jpeg_meta reads header without reading full file (eof == false for >64KB JPEG)
        let big_jpg = dir.join("big.jpg");
        let big_tmp = next_tmp_path(&dir, "big", "tmp.jpg");
        let big_rgb = RgbImage::from_fn(2400, 1600, |x, y| {
            Rgb([
                ((x * 7) % 256) as u8,
                ((y * 13) % 256) as u8,
                ((x ^ y) % 256) as u8,
            ])
        });
        assert!(write_jpeg_atomic_at(
            big_rgb.as_raw(),
            2400,
            1600,
            95,
            &big_tmp,
            &big_jpg
        ));
        let peeked = peek_jpeg_meta(&big_jpg).unwrap();
        assert_eq!(
            (peeked.meta.oriented_width, peeked.meta.oriented_height),
            (2400, 1600)
        );
        if fs::metadata(&big_jpg).unwrap().len() > JPEG_PEEK_BYTES as u64 {
            assert!(!peeked.eof);
        }
        let (meta, bytes, mut dec) = peeked.into_full_bytes().unwrap();
        let decoded =
            decode_jpeg_bytes_oriented_with(&mut dec, &bytes, &meta, Some((680, 422))).unwrap();
        assert!(decoded.width() >= 680 && decoded.height() >= 422);

        let _ = fs::remove_dir_all(&dir);
    }
}
