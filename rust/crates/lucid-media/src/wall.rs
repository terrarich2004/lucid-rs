//! Wallpaper screen-fit cache (`wall-fit`) and demo mood color (`wall-avg-hex`).

use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageReader};
use rayon::prelude::*;
use serde::Serialize;
use std::fs::{self, OpenOptions};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, SystemTime};

const FIT_MAX_AGE_SECS: u64 = 60 * 24 * 3600;

#[derive(Serialize)]
struct LumaOut<'a> {
    cols: usize,
    rows: usize,
    l: &'a [i32],
}

/// Compute lowercase 40-char SHA-1 digest (RFC 3174) matching `sha1sum`.
#[must_use]
pub fn sha1_hex(data: &[u8]) -> String {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (wi, bytes) in w.iter_mut().take(16).zip(chunk.as_chunks::<4>().0) {
            *wi = u32::from_be_bytes(*bytes);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    format!(
        "{:08x}{:08x}{:08x}{:08x}{:08x}",
        h[0], h[1], h[2], h[3], h[4]
    )
}

fn parse_wxh(s: &str) -> Option<(u32, u32)> {
    let (w, h) = s.split_once('x')?;
    let tw = w.parse::<u32>().ok()?;
    let th = h.parse::<u32>().ok()?;
    if tw == 0 || th == 0 {
        return None;
    }
    Some((tw, th))
}

fn fit_cache_paths(
    img: &str,
    fit_dir: &Path,
    fit_size: &str,
) -> Option<(std::path::PathBuf, std::path::PathBuf, String)> {
    let src_path = Path::new(img);
    let meta = fs::metadata(src_path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let key_input = format!("{img}|{}|{fit_size}", meta.mtime());
    let key = sha1_hex(key_input.as_bytes())[..16].to_owned();
    let dst_path = fit_dir.join(format!("{key}.jpg"));
    let orig_path = fit_dir.join(format!("{key}.orig"));
    Some((dst_path, orig_path, key))
}

fn fit_one_with_paths(
    img: &str,
    fit_dir: &Path,
    dst_path: &Path,
    orig_path: &Path,
    key: &str,
    tw: u32,
    th: u32,
) {
    let src_path = Path::new(img);
    if dst_path.is_file() || orig_path.is_file() {
        return;
    }

    let dyn_img = if let Some(peeked) = super::peek_jpeg_meta(src_path) {
        let (sw, sh) = (peeked.meta.oriented_width, peeked.meta.oriented_height);
        let max_orig_bytes = u64::from(tw)
            .saturating_mul(u64::from(th))
            .saturating_mul(4);
        if u64::from(sw)
            .saturating_mul(u64::from(sh))
            .saturating_mul(3)
            <= max_orig_bytes
        {
            let _ = fs::write(orig_path, b"");
            return;
        }
        let Some((jmeta, bytes, mut dec)) = peeked.into_full_bytes() else {
            return;
        };
        let scale = f64::max(f64::from(tw) / f64::from(sw), f64::from(th) / f64::from(sh));
        let target_w = tw.max((f64::from(sw) * scale).round_ties_even() as u32);
        let target_h = th.max((f64::from(sh) * scale).round_ties_even() as u32);
        match super::decode_jpeg_bytes_oriented_with(
            &mut dec,
            &bytes,
            &jmeta,
            Some((target_w, target_h)),
        ) {
            Some(im) => im,
            None => match super::load_oriented_image_fallback(src_path) {
                Some(im) => im,
                None => return,
            },
        }
    } else {
        let Ok(reader) = ImageReader::open(src_path) else {
            return;
        };
        let Ok(mut reader) = reader.with_guessed_format() else {
            return;
        };
        reader.limits(super::safe_image_limits());
        let Ok(mut decoder) = reader.into_decoder() else {
            return;
        };
        let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
        let (mut sw, mut sh) = decoder.dimensions();
        if super::orientation_swaps_axes(orientation) {
            std::mem::swap(&mut sw, &mut sh);
        }

        let max_orig_bytes = u64::from(tw)
            .saturating_mul(u64::from(th))
            .saturating_mul(4);
        if u64::from(sw)
            .saturating_mul(u64::from(sh))
            .saturating_mul(3)
            <= max_orig_bytes
        {
            let _ = fs::write(orig_path, b"");
            return;
        }

        let Ok(mut dyn_img) = DynamicImage::from_decoder(decoder) else {
            return;
        };
        dyn_img.apply_orientation(orientation);
        dyn_img
    };

    let rgb = dyn_img.into_rgb8();
    let (src_w, src_h) = rgb.dimensions();
    if src_w == 0 || src_h == 0 {
        return;
    }

    let scale = f64::max(
        f64::from(tw) / f64::from(src_w),
        f64::from(th) / f64::from(src_h),
    );
    let dst_w = tw.max((f64::from(src_w) * scale).round_ties_even() as u32);
    let dst_h = th.max((f64::from(src_h) * scale).round_ties_even() as u32);

    let resized = if (src_w, src_h) == (dst_w, dst_h) {
        rgb.into_raw()
    } else {
        let Some(r) = super::resize_rgb_lanczos3(rgb, dst_w, dst_h) else {
            return;
        };
        r
    };
    let tmp_path = super::next_tmp_path(fit_dir, key, "tmp.jpg");
    let _ = super::write_jpeg_atomic_at(&resized, dst_w, dst_h, 95, &tmp_path, dst_path);
}

#[cfg_attr(not(test), allow(dead_code))]
fn fit_one(img: &str, fit_dir: &Path, fit_size: &str, tw: u32, th: u32) {
    let Some((dst_path, orig_path, key)) = fit_cache_paths(img, fit_dir, fit_size) else {
        return;
    };
    fit_one_with_paths(img, fit_dir, &dst_path, &orig_path, &key, tw, th);
}

/// Entrypoint for `lucid-rs wall-fit <fit_dir> <WxH> <img...>`.
pub fn run_wall_fit(args: &[String]) -> i32 {
    if args.len() < 3 {
        eprintln!("usage: lucid-rs wall-fit <fit_dir> <WxH> <img...>");
        return 2;
    }
    let fit_dir = Path::new(&args[0]);
    let fit_size = &args[1];
    let Some((tw, th)) = parse_wxh(fit_size) else {
        return 1;
    };
    if fs::create_dir_all(fit_dir).is_err() {
        return 1;
    }

    let imgs = &args[2..];
    let uncached: Vec<(&str, std::path::PathBuf, std::path::PathBuf, String)> = imgs
        .iter()
        .filter_map(|img| {
            let (dst, orig, key) = fit_cache_paths(img, fit_dir, fit_size)?;
            if dst.is_file() || orig.is_file() {
                None
            } else {
                Some((img.as_str(), dst, orig, key))
            }
        })
        .collect();

    if uncached.len() == 1 {
        let (img, dst, orig, key) = &uncached[0];
        fit_one_with_paths(img, fit_dir, dst, orig, key, tw, th);
    } else if uncached.len() > 1 {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get().clamp(1, 4))
            .unwrap_or(2)
            .min(uncached.len());
        if let Ok(pool) = rayon::ThreadPoolBuilder::new().num_threads(threads).build() {
            pool.install(|| {
                uncached.par_iter().for_each(|(img, dst, orig, key)| {
                    fit_one_with_paths(img, fit_dir, dst, orig, key, tw, th);
                });
            });
        }
    }

    prune_old_files(fit_dir, FIT_MAX_AGE_SECS);
    0
}

fn rgb_modulate_lightness(r: f64, g: f64, b: f64, factor: f64) -> (u8, u8, u8) {
    let maxc = r.max(g).max(b);
    let minc = r.min(g).min(b);
    let l = (maxc + minc) / 2.0;
    let new_l = (l * factor).clamp(0.0, 1.0);
    if (maxc - minc).abs() < 1e-12 {
        let v = (new_l * 255.0).round_ties_even() as u8;
        return (v, v, v);
    }
    let d = maxc - minc;
    let s = if l > 0.5 {
        d / (2.0 - maxc - minc)
    } else {
        d / (maxc + minc)
    };
    let h = if (r - maxc).abs() < 1e-12 {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if (g - maxc).abs() < 1e-12 {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    } / 6.0;

    let q = if new_l < 0.5 {
        new_l * (1.0 + s)
    } else {
        new_l + s - new_l * s
    };
    let p = 2.0 * new_l - q;
    let hue2rgb = |mut t: f64| -> u8 {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        let v = if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        };
        (v.clamp(0.0, 1.0) * 255.0).round_ties_even() as u8
    };
    (hue2rgb(h + 1.0 / 3.0), hue2rgb(h), hue2rgb(h - 1.0 / 3.0))
}

/// Entrypoint for `lucid-rs wall-avg-hex <img_path>`.
pub fn run_wall_avg_hex(args: &[String]) -> i32 {
    let [path] = args else {
        eprintln!("usage: lucid-rs wall-avg-hex <img_path>");
        return 2;
    };
    let Some(dyn_img) = super::load_oriented_image_for_target(Path::new(path), Some((256, 256)))
    else {
        return 1;
    };
    let rgb = dyn_img.into_rgb8();
    let raw = rgb.as_raw();
    let px_count = (raw.len() / 3) as u64;
    if px_count == 0 {
        return 1;
    }
    let (mut sr, mut sg, mut sb) = (0u64, 0u64, 0u64);
    for px in raw.as_chunks::<3>().0 {
        sr += u64::from(px[0]);
        sg += u64::from(px[1]);
        sb += u64::from(px[2]);
    }
    let denom = (px_count as f64) * 255.0;
    let (r, g, b) = rgb_modulate_lightness(
        (sr as f64) / denom,
        (sg as f64) / denom,
        (sb as f64) / denom,
        0.55,
    );
    println!("{r:02X}{g:02X}{b:02X}");
    0
}

fn luma_target_dims(iw: u32, ih: u32, cols: usize, rows: usize) -> (u32, u32) {
    let k = f64::max(cols as f64 / f64::from(iw), rows as f64 / f64::from(ih)) * 2.0;
    // Preserve aspect ratio identically to GdkPixbuf.new_from_file_at_scale(..., preserve_aspect_ratio=True)
    let box_w = (cols as f64).max((f64::from(iw) * k).round());
    let box_h = (rows as f64).max((f64::from(ih) * k).round());
    let fit_scale = f64::min(box_w / f64::from(iw), box_h / f64::from(ih));
    let target_w = ((f64::from(iw) * fit_scale).round() as u32).max(1);
    let target_h = ((f64::from(ih) * fit_scale).round() as u32).max(1);
    (target_w, target_h)
}

/// Entrypoint for `lucid-rs desktop-luma <path> <sw> <sh> [cols] [rows]`.
pub fn run_desktop_luma(args: &[String]) -> i32 {
    if args.len() < 3 {
        eprintln!("usage: lucid-rs desktop-luma <path> <screen_w> <screen_h> [cols] [rows]");
        return 2;
    }
    let path = &args[0];
    let sw: f64 = args[1].parse().unwrap_or(1920.0);
    let sh: f64 = args[2].parse().unwrap_or(1080.0);
    let cols: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(96);
    let rows: usize = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(54);

    if cols == 0
        || rows == 0
        || cols.checked_mul(rows).is_none_or(|n| n > 1_000_000)
        || !sw.is_finite()
        || !sh.is_finite()
        || sw <= 0.0
        || sh <= 0.0
    {
        println!("{{\"cols\": 0, \"rows\": 0, \"l\": []}}");
        return 0;
    }

    let src_path = Path::new(path);
    let decoded = super::peek_jpeg_meta(src_path)
        .and_then(|peeked| peeked.into_full_bytes())
        .and_then(|(jmeta, bytes, mut dec)| {
            let (tw, th) =
                luma_target_dims(jmeta.oriented_width, jmeta.oriented_height, cols, rows);
            super::decode_jpeg_bytes_oriented_with(&mut dec, &bytes, &jmeta, Some((tw, th)))
                .map(|im| (im, tw, th))
        })
        .or_else(|| {
            super::load_oriented_image_fallback(src_path).and_then(|im| {
                let (iw, ih) = (im.width(), im.height());
                if iw == 0 || ih == 0 {
                    None
                } else {
                    let (tw, th) = luma_target_dims(iw, ih, cols, rows);
                    Some((im, tw, th))
                }
            })
        });

    let Some((dyn_img, target_w, target_h)) = decoded else {
        println!("{{\"cols\": 0, \"rows\": 0, \"l\": []}}");
        return 0;
    };
    let rgb = dyn_img.into_rgb8();
    let (iw, ih) = rgb.dimensions();
    if iw == 0 || ih == 0 {
        println!("{{\"cols\": 0, \"rows\": 0, \"l\": []}}");
        return 0;
    }

    let scaled = if (iw, ih) == (target_w, target_h) {
        rgb.into_raw()
    } else {
        let Some(s) = super::resize_rgb_bilinear(rgb, target_w, target_h) else {
            println!("{{\"cols\": 0, \"rows\": 0, \"l\": []}}");
            return 0;
        };
        s
    };

    let w = f64::from(target_w);
    let h = f64::from(target_h);
    let scale = f64::max(sw / w, sh / h);
    let vw = sw / scale;
    let vh = sh / scale;
    let ox = (w - vw) / 2.0;
    let oy = (h - vh) / 2.0;

    let mut lut = [0.0f64; 256];
    for (idx, val) in lut.iter_mut().enumerate() {
        *val = lucid_core::srgb_u8_to_linear(idx as u8);
    }

    let mut out = Vec::with_capacity(rows * cols);
    let stride = (target_w as usize) * 3;
    for r in 0..rows {
        for c in 0..cols {
            let mut acc = 0.0f64;
            for sy in [0.25f64, 0.75f64] {
                for sx in [0.25f64, 0.75f64] {
                    let x = ((ox + (c as f64 + sx) * vw / (cols as f64)) as isize)
                        .clamp(0, (target_w as isize) - 1) as usize;
                    let y = ((oy + (r as f64 + sy) * vh / (rows as f64)) as isize)
                        .clamp(0, (target_h as isize) - 1) as usize;
                    let i = y * stride + x * 3;
                    acc += 0.2126 * lut[scaled[i] as usize]
                        + 0.7152 * lut[scaled[i + 1] as usize]
                        + 0.0722 * lut[scaled[i + 2] as usize];
                }
            }
            let y_mean = acc / 4.0;
            let lstar = if y_mean <= 0.008856 {
                y_mean * 903.3
            } else {
                116.0 * y_mean.cbrt() - 16.0
            };
            out.push(lstar.round() as i32);
        }
    }

    let out_json = LumaOut {
        cols,
        rows,
        l: &out,
    };
    if let Ok(json_str) = serde_json::to_string(&out_json) {
        println!("{json_str}");
    }
    0
}

fn prune_old_files(dir: &Path, max_age_secs: u64) {
    let now = SystemTime::now();
    if let Ok(rd) = fs::read_dir(dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if let Ok(meta) = entry.metadata()
                && meta.is_file()
                && let Ok(mtime) = meta.modified()
                && let Ok(age) = now.duration_since(mtime)
                && age > Duration::from_secs(max_age_secs)
            {
                let _ = fs::remove_file(p);
            }
        }
    }
}

fn wallpaper_mode_with_cache(image_arg: &str, cache_dir: &Path) -> Result<&'static str, ()> {
    let src_path = Path::new(image_arg);
    let meta = fs::metadata(src_path).map_err(|_| ())?;
    if !meta.is_file() {
        return Err(());
    }

    let key = sha1_hex(format!("{image_arg}|{}", meta.mtime()).as_bytes())[..16].to_owned();
    let cache_file = cache_dir.join(&key);
    if cache_file.is_file()
        && let Ok(raw) = fs::read_to_string(&cache_file)
    {
        let mode = match raw.trim() {
            "light" => Some("light"),
            "dark" => Some("dark"),
            _ => None,
        };
        if let Some(m) = mode {
            if let Ok(f) = OpenOptions::new().write(true).open(&cache_file) {
                let _ = f.set_modified(SystemTime::now());
            }
            return Ok(m);
        }
    }

    let dyn_img = super::load_oriented_image_for_target(src_path, Some((128, 128))).ok_or(())?;
    let rgb = dyn_img.into_rgb8();
    let (w, h) = rgb.dimensions();
    if w == 0 || h == 0 {
        return Err(());
    }
    let resized = if (w, h) == (64, 64) {
        rgb.into_raw()
    } else {
        super::resize_rgb_lanczos3(rgb, 64, 64).ok_or(())?
    };

    let px_count = resized.len() / 3;
    if px_count == 0 {
        return Err(());
    }
    let mut sum_luma = 0.0_f64;
    for px in resized.as_chunks::<3>().0 {
        sum_luma += 0.212656 * (f64::from(px[0]) / 255.0)
            + 0.715158 * (f64::from(px[1]) / 255.0)
            + 0.072186 * (f64::from(px[2]) / 255.0);
    }
    let mean = sum_luma / (px_count as f64);
    let mode = if mean > 0.5 { "light" } else { "dark" };

    let _ = lucid_core::atomic_write_text_opts(&cache_file, mode, None, false);
    prune_old_files(cache_dir, FIT_MAX_AGE_SECS);
    Ok(mode)
}

/// Entrypoint for `lucid-rs wallpaper-mode <image>`.
pub fn run_wallpaper_mode(args: &[String]) -> i32 {
    let [image_arg] = args else {
        eprintln!("usage: wallpaper-mode <image>");
        return 2;
    };
    let cache_dir = lucid_core::home_dir().join(".cache/lucid/wallpaper-mode");
    match wallpaper_mode_with_cache(image_arg, &cache_dir) {
        Ok(mode) => {
            println!("{mode}");
            0
        }
        Err(()) => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_matches_rfc3174_vectors() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    #[test]
    fn fit_one_skips_when_cache_hit_exists() {
        let dir = std::env::temp_dir().join(format!("lucid_wall_cache_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let src = dir.join("big.png");
        fs::write(&src, b"not-a-valid-png-if-opened").unwrap();
        let meta = fs::metadata(&src).unwrap();
        let key_input = format!("{}|{}|1920x1080", src.display(), meta.mtime());
        let key = &sha1_hex(key_input.as_bytes())[..16];
        let cached = dir.join(format!("{key}.jpg"));
        fs::write(&cached, b"sentinel-cached").unwrap();

        // If fit_one failed to short-circuit, decoding b"not-a-valid-png-if-opened" or overwriting
        // would happen; cache hit must preserve exact sentinel bytes.
        fit_one(&src.to_string_lossy(), &dir, "1920x1080", 1920, 1080);
        assert_eq!(fs::read(&cached).unwrap(), b"sentinel-cached");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fit_one_handles_large_and_small_jpegs_via_turbojpeg() {
        let dir = std::env::temp_dir().join(format!("lucid_wall_tj_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let big_jpg = dir.join("big.jpg");
        let big_tmp = super::super::next_tmp_path(&dir, "big", "tmp.jpg");
        let big_rgb = image::RgbImage::from_fn(2560, 1440, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 200])
        });
        assert!(super::super::write_jpeg_atomic_at(
            big_rgb.as_raw(),
            2560,
            1440,
            90,
            &big_tmp,
            &big_jpg
        ));

        let small_jpg = dir.join("small.jpg");
        let small_tmp = super::super::next_tmp_path(&dir, "small", "tmp.jpg");
        let small_rgb = image::RgbImage::from_pixel(800, 600, image::Rgb([10, 20, 30]));
        assert!(super::super::write_jpeg_atomic_at(
            small_rgb.as_raw(),
            800,
            600,
            90,
            &small_tmp,
            &small_jpg
        ));

        let fit_dir = dir.join("fit");
        let args = vec![
            fit_dir.to_string_lossy().into_owned(),
            "1280x720".to_owned(),
            big_jpg.to_string_lossy().into_owned(),
            small_jpg.to_string_lossy().into_owned(),
        ];
        assert_eq!(run_wall_fit(&args), 0);

        let big_meta = fs::metadata(&big_jpg).unwrap();
        let big_key =
            &sha1_hex(format!("{}|{}|1280x720", big_jpg.display(), big_meta.mtime()).as_bytes())
                [..16];
        let fitted = fit_dir.join(format!("{big_key}.jpg"));
        assert!(fitted.is_file());
        assert_eq!(image::image_dimensions(&fitted).unwrap(), (1280, 720));

        let small_meta = fs::metadata(&small_jpg).unwrap();
        let small_key = &sha1_hex(
            format!("{}|{}|1280x720", small_jpg.display(), small_meta.mtime()).as_bytes(),
        )[..16];
        assert!(fit_dir.join(format!("{small_key}.orig")).is_file());

        assert_eq!(
            run_wall_avg_hex(&[small_jpg.to_string_lossy().into_owned()]),
            0
        );
        assert_eq!(
            run_desktop_luma(&[
                big_jpg.to_string_lossy().into_owned(),
                "1920".to_owned(),
                "1080".to_owned(),
                "16".to_owned(),
                "9".to_owned(),
            ]),
            0
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wallpaper_mode_classifies_dark_light_and_hits_cache() {
        let dir = std::env::temp_dir().join(format!("lucid_wmode_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let cache = dir.join("cache");

        let dark_png = dir.join("dark.png");
        let dark_img = image::RgbImage::from_pixel(64, 64, image::Rgb([20, 20, 20]));
        dark_img.save(&dark_png).unwrap();

        let light_png = dir.join("light.png");
        let light_img = image::RgbImage::from_pixel(64, 64, image::Rgb([240, 240, 240]));
        light_img.save(&light_png).unwrap();

        let dark_arg = dark_png.to_string_lossy().into_owned();
        let light_arg = light_png.to_string_lossy().into_owned();

        assert_eq!(wallpaper_mode_with_cache(&dark_arg, &cache), Ok("dark"));
        assert_eq!(wallpaper_mode_with_cache(&light_arg, &cache), Ok("light"));

        // Verify cache hit using `given_arg|mtime` key even if file is corrupted while preserving mtime.
        let mtime = fs::metadata(&dark_png).unwrap().mtime();
        let key = sha1_hex(format!("{dark_arg}|{mtime}").as_bytes())[..16].to_owned();
        assert_eq!(fs::read_to_string(cache.join(&key)).unwrap(), "dark");
        let orig_mtime = fs::metadata(&dark_png).unwrap().modified().unwrap();
        fs::write(&dark_png, b"not-a-png").unwrap();
        OpenOptions::new()
            .write(true)
            .open(&dark_png)
            .unwrap()
            .set_modified(orig_mtime)
            .unwrap();
        assert_eq!(wallpaper_mode_with_cache(&dark_arg, &cache), Ok("dark"));

        // Missing file returns Err / exit 1.
        assert!(
            wallpaper_mode_with_cache(&dir.join("missing.png").to_string_lossy(), &cache).is_err()
        );
        assert_eq!(
            run_wallpaper_mode(&[dir.join("missing.png").to_string_lossy().into_owned()]),
            1
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
