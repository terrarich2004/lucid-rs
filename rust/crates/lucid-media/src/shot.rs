//! Native LucidShot image pipeline (`shot-dims`, `shot-cut`, `shot-adopt`, `shot-live`).
//!
//! Pure crop parsing (`WxH+X+Y` and `x,y,w,h`), collision-free naming,
//! 4x4 supersampled rounded-corner SDF alpha, and Hyprland client lookup were
//! verified via `rust-anything` (`shot-helpers-rs`).

use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::{DynamicImage, ExtendedColorType, ImageEncoder, ImageReader, RgbaImage};
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn pick_unique_file(dir: &Path, base: &str) -> PathBuf {
    let first = dir.join(format!("{base}.png"));
    if fs::symlink_metadata(&first).is_err() {
        return first;
    }
    let mut n = 2usize;
    loop {
        let cand = dir.join(format!("{base}-{n}.png"));
        if fs::symlink_metadata(&cand).is_err() {
            return cand;
        }
        n += 1;
    }
}

fn round_rect_alpha(x: u32, y: u32, w: u32, h: u32, r: u32) -> u8 {
    if r == 0 || w == 0 || h == 0 {
        return 255;
    }
    let wf = f64::from(w);
    let hf = f64::from(h);
    let rr = f64::from(r).min(wf * 0.5).min(hf * 0.5);
    if rr <= 0.0 {
        return 255;
    }
    let rr2 = rr * rr;
    let mut hits = 0u32;
    for sy in 0..4u32 {
        let py = f64::from(y) + (f64::from(sy) + 0.5) * 0.25;
        for sx in 0..4u32 {
            let px = f64::from(x) + (f64::from(sx) + 0.5) * 0.25;
            let inside = if px < rr && py < rr {
                let dx = rr - px;
                let dy = rr - py;
                dx * dx + dy * dy <= rr2
            } else if px > wf - rr && py < rr {
                let dx = px - (wf - rr);
                let dy = rr - py;
                dx * dx + dy * dy <= rr2
            } else if px < rr && py > hf - rr {
                let dx = rr - px;
                let dy = py - (hf - rr);
                dx * dx + dy * dy <= rr2
            } else if px > wf - rr && py > hf - rr {
                let dx = px - (wf - rr);
                let dy = py - (hf - rr);
                dx * dx + dy * dy <= rr2
            } else {
                true
            };
            if inside {
                hits += 1;
            }
        }
    }
    ((f64::from(hits) * 255.0) / 16.0).round_ties_even() as u8
}

fn apply_rounded_corners(img: &mut RgbaImage, radius: u32) {
    if radius == 0 {
        return;
    }
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return;
    }
    let r = radius.min(w / 2).min(h / 2).max(1);
    let max_x = r.min(w);
    let max_y = r.min(h);
    // Only corner bounding boxes need SDF evaluation; interior pixels remain untouched.
    for y in 0..max_y {
        for x in 0..max_x {
            let a = round_rect_alpha(x, y, w, h, radius);
            if a < 255 {
                let p = img.get_pixel_mut(x, y);
                p[3] = ((u16::from(p[3]) * u16::from(a) + 127) / 255) as u8;
            }
            let rx = w - 1 - x;
            if rx >= max_x {
                let a = round_rect_alpha(rx, y, w, h, radius);
                if a < 255 {
                    let p = img.get_pixel_mut(rx, y);
                    p[3] = ((u16::from(p[3]) * u16::from(a) + 127) / 255) as u8;
                }
            }
        }
        let by = h - 1 - y;
        if by >= max_y {
            for x in 0..max_x {
                let a = round_rect_alpha(x, by, w, h, radius);
                if a < 255 {
                    let p = img.get_pixel_mut(x, by);
                    p[3] = ((u16::from(p[3]) * u16::from(a) + 127) / 255) as u8;
                }
                let rx = w - 1 - x;
                if rx >= max_x {
                    let a = round_rect_alpha(rx, by, w, h, radius);
                    if a < 255 {
                        let p = img.get_pixel_mut(rx, by);
                        p[3] = ((u16::from(p[3]) * u16::from(a) + 127) / 255) as u8;
                    }
                }
            }
        }
    }
}

fn save_shot_png(path: &Path, img: &DynamicImage) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let tmp_path = super::next_tmp_path(parent, "shot", "tmp.png");
    let res = (|| -> io::Result<()> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp_path)?;
        let writer = BufWriter::new(file);
        let enc = PngEncoder::new_with_quality(writer, CompressionType::Fast, PngFilter::NoFilter);
        if img.color().has_alpha() {
            let rgba = img.to_rgba8();
            let (w, h) = rgba.dimensions();
            enc.write_image(rgba.as_raw(), w, h, ExtendedColorType::Rgba8)
                .map_err(io::Error::other)?;
        } else {
            let rgb = img.to_rgb8();
            let (w, h) = rgb.dimensions();
            enc.write_image(rgb.as_raw(), w, h, ExtendedColorType::Rgb8)
                .map_err(io::Error::other)?;
        }
        fs::rename(&tmp_path, path)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    res
}

fn copy_png_to_clipboard(path: &Path) {
    const MAX_CLIP_PNG: u64 = 128 * 1024 * 1024;
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if !meta.is_file() || meta.len() > MAX_CLIP_PNG {
        return;
    }
    let Ok(file) = File::open(path) else {
        return;
    };
    // `wl-copy` forks a background Wayland clipboard owner; redirect stdout/stderr
    // to `/dev/null` so the background child never holds parent pipes open.
    let Ok(mut child) = Command::new("wl-copy")
        .args(["--type", "image/png"])
        .stdin(Stdio::from(file))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let _ = child.wait();
}

fn read_image_dims(path: &Path) -> Option<(u32, u32)> {
    if !fs::metadata(path).is_ok_and(|m| m.is_file()) {
        return None;
    }
    if let Ok(mut reader) = ImageReader::open(path).and_then(ImageReader::with_guessed_format) {
        reader.limits(super::safe_image_limits());
        if let Ok((w, h)) = reader.into_dimensions()
            && w > 0
            && h > 0
        {
            return Some((w, h));
        }
    }
    super::load_oriented_image(path).map(|im| (im.width(), im.height()))
}

/// Entrypoint for `lucid-rs shot-dims <path>`.
pub fn run_shot_dims(args: &[String]) -> i32 {
    let Some(path_str) = args.first() else {
        return 2;
    };
    let Some((w, h)) = read_image_dims(Path::new(path_str)) else {
        return 1;
    };
    println!("{w} {h}");
    0
}

/// Entrypoint for `lucid-rs shot-cut <src> <dir> <base> <geom> <radius> [--no-copy]`.
pub fn run_shot_cut(args: &[String]) -> i32 {
    let no_copy = args.iter().any(|a| a == "--no-copy");
    let pos: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|&a| a != "--no-copy")
        .collect();
    if pos.len() < 5 {
        eprintln!("usage: lucid-rs shot-cut <src> <dir> <base> <geom> <radius> [--no-copy]");
        return 2;
    }
    let src = Path::new(pos[0]);
    let dir = Path::new(pos[1]);
    let base = pos[2];
    let geom = pos[3];
    let Ok(radius) = pos[4].parse::<u32>() else {
        eprintln!("shot-cut: invalid radius {:?}", pos[4]);
        return 2;
    };

    if fs::create_dir_all(dir).is_err() {
        return 1;
    }
    let Some(mut img) = super::load_oriented_image(src) else {
        return 1;
    };
    if !geom.trim().is_empty() {
        let Some((cx, cy, cw, ch)) = crate::parse_crop(geom, img.width(), img.height()) else {
            return 1;
        };
        if cw == 0 || ch == 0 {
            return 1;
        }
        img = img.crop_imm(cx, cy, cw, ch);
    }
    if radius > 0 {
        let mut rgba = img.into_rgba8();
        apply_rounded_corners(&mut rgba, radius);
        img = DynamicImage::ImageRgba8(rgba);
    }
    let out_path = pick_unique_file(dir, base);
    if save_shot_png(&out_path, &img).is_err() {
        return 1;
    }
    if !no_copy {
        copy_png_to_clipboard(&out_path);
    }
    println!("{}", out_path.display());
    0
}

/// Entrypoint for `lucid-rs shot-adopt <src> <dir> <base> [--no-copy]`.
pub fn run_shot_adopt(args: &[String]) -> i32 {
    let no_copy = args.iter().any(|a| a == "--no-copy");
    let pos: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|&a| a != "--no-copy")
        .collect();
    if pos.len() < 3 {
        eprintln!("usage: lucid-rs shot-adopt <src> <dir> <base> [--no-copy]");
        return 2;
    }
    let src = Path::new(pos[0]);
    let dir = Path::new(pos[1]);
    let base = pos[2];
    if fs::create_dir_all(dir).is_err() {
        return 1;
    }
    let Some(img) = super::load_oriented_image(src) else {
        return 1;
    };
    let out_path = pick_unique_file(dir, base);
    if save_shot_png(&out_path, &img).is_err() {
        return 1;
    }
    let _ = fs::remove_file(src);
    if !no_copy {
        copy_png_to_clipboard(&out_path);
    }
    println!("{}", out_path.display());
    0
}

fn find_hypr_client_geom(addr: &str) -> Option<String> {
    let out = Command::new("hyprctl")
        .args(["-j", "clients"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let Value::Array(clients) = serde_json::from_slice::<Value>(&out.stdout).ok()? else {
        return None;
    };
    for c in clients {
        let Some(obj) = c.as_object() else {
            continue;
        };
        if obj.get("address").and_then(Value::as_str) == Some(addr)
            && let (Some(at), Some(sz)) = (
                obj.get("at").and_then(Value::as_array),
                obj.get("size").and_then(Value::as_array),
            )
            && at.len() >= 2
            && sz.len() >= 2
        {
            return Some(format!(
                "{},{} {}x{}",
                at[0].as_i64()?,
                at[1].as_i64()?,
                sz[0].as_i64()?,
                sz[1].as_i64()?
            ));
        }
    }
    None
}

/// Entrypoint for `lucid-rs shot-live <out> <dir> <base> <geom> <radius> <addr> [--no-copy]`.
pub fn run_shot_live(args: &[String]) -> i32 {
    let no_copy = args.iter().any(|a| a == "--no-copy");
    let pos: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|&a| a != "--no-copy")
        .collect();
    if pos.len() < 6 {
        eprintln!(
            "usage: lucid-rs shot-live <out> <dir> <base> <geom> <radius> <addr> [--no-copy]"
        );
        return 2;
    }
    let out_screen = pos[0];
    let dir = Path::new(pos[1]);
    let base = pos[2];
    let mut geom = pos[3].to_string();
    let Ok(radius) = pos[4].parse::<u32>() else {
        eprintln!("shot-live: invalid radius {:?}", pos[4]);
        return 2;
    };
    let addr = pos[5];

    if fs::create_dir_all(dir).is_err() {
        return 1;
    }
    let out_path = pick_unique_file(dir, base);
    if !addr.is_empty()
        && let Some(g) = find_hypr_client_geom(addr)
    {
        geom = g;
    }

    let mut grim = Command::new("grim");
    grim.args(["-l", "3"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if !geom.is_empty() {
        grim.args(["-g", &geom]);
    } else if !out_screen.is_empty() {
        grim.args(["-o", out_screen]);
    }
    grim.arg(&out_path);
    if !grim.status().is_ok_and(|s| s.success()) {
        return 1;
    }

    let (w, h) = if radius > 0 {
        if let Some(img) = super::load_oriented_image(&out_path) {
            let (w, h) = (img.width(), img.height());
            if w > 0 && h > 0 {
                let mut rgba = img.into_rgba8();
                apply_rounded_corners(&mut rgba, radius);
                let rounded = DynamicImage::ImageRgba8(rgba);
                if save_shot_png(&out_path, &rounded).is_err() {
                    return 1;
                }
            }
            (w, h)
        } else {
            (0, 0)
        }
    } else {
        read_image_dims(&out_path).unwrap_or((0, 0))
    };

    if !no_copy {
        copy_png_to_clipboard(&out_path);
    }
    println!("{}\t{}\t{}", out_path.display(), w, h);
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_and_round_corners() {
        assert_eq!(
            crate::parse_crop("800x600+100+50", 1920, 1080),
            Some((100, 50, 800, 600))
        );
        assert_eq!(
            crate::parse_crop("10,20,300,400", 1920, 1080),
            Some((10, 20, 300, 400))
        );
        let mut img = RgbaImage::from_pixel(100, 100, image::Rgba([255, 0, 0, 255]));
        apply_rounded_corners(&mut img, 14);
        assert_eq!(img.get_pixel(0, 0)[3], 0);
        assert_eq!(img.get_pixel(99, 99)[3], 0);
        assert_eq!(img.get_pixel(50, 50)[3], 255);
    }

    #[test]
    fn shot_cut_and_dims_handle_edge_cases() {
        let dir = std::env::temp_dir().join(format!("lucid_shot_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let src = dir.join("src.png");
        let im = RgbaImage::from_pixel(200, 120, image::Rgba([10, 20, 30, 255]));
        im.save(&src).unwrap();
        assert_eq!(read_image_dims(&src), Some((200, 120)));

        let out_dir = dir.join("out");
        fs::create_dir_all(&out_dir).unwrap();
        // Broken symlink at first candidate must not be overwritten.
        let _ = std::os::unix::fs::symlink(dir.join("nonexistent"), out_dir.join("shot.png"));
        let picked = pick_unique_file(&out_dir, "shot");
        assert_eq!(picked.file_name().unwrap(), "shot-2.png");

        let rc = run_shot_cut(&[
            src.to_string_lossy().into_owned(),
            out_dir.to_string_lossy().into_owned(),
            "shot".to_owned(),
            "100x80+10+10".to_owned(),
            "12".to_owned(),
            "--no-copy".to_owned(),
        ]);
        assert_eq!(rc, 0);
        let saved = out_dir.join("shot-2.png");
        assert_eq!(read_image_dims(&saved), Some((100, 80)));

        // Corrupt input returns 1 cleanly.
        let bad = dir.join("bad.png");
        fs::write(&bad, b"not-an-image").unwrap();
        assert_eq!(read_image_dims(&bad), None);
        assert_eq!(run_shot_dims(&[bad.to_string_lossy().into_owned()]), 1);

        // Invalid radius strings are rejected with exit code 2.
        assert_eq!(
            run_shot_cut(&[
                src.to_string_lossy().into_owned(),
                out_dir.to_string_lossy().into_owned(),
                "shot".to_owned(),
                "".to_owned(),
                "notanumber".to_owned(),
                "--no-copy".to_owned(),
            ]),
            2
        );
        assert_eq!(
            run_shot_live(&[
                "".to_owned(),
                out_dir.to_string_lossy().into_owned(),
                "shot".to_owned(),
                "".to_owned(),
                "-5".to_owned(),
                "".to_owned(),
                "--no-copy".to_owned(),
            ]),
            2
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
