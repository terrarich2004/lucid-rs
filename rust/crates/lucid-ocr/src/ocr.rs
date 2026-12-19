//! Fast native OCR image preprocessing (`ocr-prep`): crop, grayscale, SIMD 3x Lanczos3, UnsharpMask, autocontrast, and PNG/PGM output for OCR.

use fast_image_resize::images::Image;
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::{GrayImage, ImageEncoder, RgbImage};
use lucid_media::{load_oriented_image, parse_crop};
use rayon::prelude::*;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;

const UNSHARP_K: [f32; 5] = [0.054488685, 0.24420135, 0.40261996, 0.24420135, 0.054488685];

/// Convert `RgbImage` to `GrayImage` without cloning, matching `image` 0.25's exact BT.709 integer luminance.
fn rgb_to_luma8(rgb: &RgbImage) -> Option<GrayImage> {
    let (w, h) = rgb.dimensions();
    let src = rgb.as_raw();
    let px_count = (w as usize).checked_mul(h as usize)?;
    if src.len() < px_count.checked_mul(3)? {
        return None;
    }
    let mut out = vec![0u8; px_count];
    if px_count >= 16_384 {
        let row_in = (w as usize) * 3;
        out.par_chunks_mut(w as usize)
            .enumerate()
            .for_each(|(y, dst_row)| {
                let src_row = &src[y * row_in..(y + 1) * row_in];
                for (dst, px) in dst_row.iter_mut().zip(src_row.as_chunks::<3>().0) {
                    let l = 2126u32 * u32::from(px[0])
                        + 7152u32 * u32::from(px[1])
                        + 722u32 * u32::from(px[2]);
                    *dst = (l / 10000) as u8;
                }
            });
    } else {
        for (dst, px) in out.iter_mut().zip(src.as_chunks::<3>().0) {
            let l =
                2126u32 * u32::from(px[0]) + 7152u32 * u32::from(px[1]) + 722u32 * u32::from(px[2]);
            *dst = (l / 10000) as u8;
        }
    }
    GrayImage::from_raw(w, h, out)
}

#[inline]
fn apply_unsharp_px(orig_u8: u8, blur: f32, factor: f32, threshold: i32) -> u8 {
    let orig = i32::from(orig_u8);
    let b_i = blur.round_ties_even() as i32;
    let diff = orig - b_i;
    if diff.abs() >= threshold {
        (f32::from(orig as i16) + diff as f32 * factor)
            .round_ties_even()
            .clamp(0.0, 255.0) as u8
    } else {
        orig_u8
    }
}

fn unsharp_mask_in_place(src: &mut GrayImage, percent: i32, threshold: i32) {
    let (w, h) = src.dimensions();
    let wu = w as usize;
    let hu = h as usize;
    if wu == 0 || hu == 0 {
        return;
    }
    let raw = src.as_mut();
    let Some(total) = wu.checked_mul(hu) else {
        return;
    };
    if raw.len() < total {
        return;
    }
    let mut tmp = vec![0f32; total];

    tmp.par_chunks_mut(wu).enumerate().for_each(|(y, tmp_row)| {
        let src_row = &raw[y * wu..(y + 1) * wu];
        if wu < 5 {
            let max_x = wu as isize - 1;
            for (x, slot) in tmp_row.iter_mut().enumerate() {
                let mut acc = 0.0f32;
                for (ki, &kv) in UNSHARP_K.iter().enumerate() {
                    let sx = (x as isize + ki as isize - 2).clamp(0, max_x) as usize;
                    acc += f32::from(src_row[sx]) * kv;
                }
                *slot = acc;
            }
            return;
        }
        let max_x = wu as isize - 1;
        for x in [0usize, 1, wu - 2, wu - 1] {
            let mut acc = 0.0f32;
            for (ki, &kv) in UNSHARP_K.iter().enumerate() {
                let sx = (x as isize + ki as isize - 2).clamp(0, max_x) as usize;
                acc += f32::from(src_row[sx]) * kv;
            }
            tmp_row[x] = acc;
        }
        // Interior pass with zero clamping/bounds-branching so LLVM auto-vectorizes.
        let s0 = &src_row[..wu - 4];
        let s1 = &src_row[1..wu - 3];
        let s2 = &src_row[2..wu - 2];
        let s3 = &src_row[3..wu - 1];
        let s4 = &src_row[4..wu];
        let dst = &mut tmp_row[2..wu - 2];
        for i in 0..dst.len() {
            dst[i] = f32::from(s0[i]) * UNSHARP_K[0]
                + f32::from(s1[i]) * UNSHARP_K[1]
                + f32::from(s2[i]) * UNSHARP_K[2]
                + f32::from(s3[i]) * UNSHARP_K[3]
                + f32::from(s4[i]) * UNSHARP_K[4];
        }
    });

    let factor = percent as f32 / 100.0;
    let max_y = hu as isize - 1;
    raw.par_chunks_mut(wu).enumerate().for_each(|(y, out_row)| {
        let yi = y as isize;
        let y0 = (yi - 2).clamp(0, max_y) as usize;
        let y1 = (yi - 1).clamp(0, max_y) as usize;
        let y2 = y;
        let y3 = (yi + 1).clamp(0, max_y) as usize;
        let y4 = (yi + 2).clamp(0, max_y) as usize;
        let r0 = &tmp[y0 * wu..(y0 + 1) * wu];
        let r1 = &tmp[y1 * wu..(y1 + 1) * wu];
        let r2 = &tmp[y2 * wu..(y2 + 1) * wu];
        let r3 = &tmp[y3 * wu..(y3 + 1) * wu];
        let r4 = &tmp[y4 * wu..(y4 + 1) * wu];
        for x in 0..wu {
            let blur = r0[x] * UNSHARP_K[0]
                + r1[x] * UNSHARP_K[1]
                + r2[x] * UNSHARP_K[2]
                + r3[x] * UNSHARP_K[3]
                + r4[x] * UNSHARP_K[4];
            out_row[x] = apply_unsharp_px(out_row[x], blur, factor, threshold);
        }
    });
}

fn autocontrast_half_pct(img: &mut GrayImage) {
    let raw = img.as_mut();
    if raw.is_empty() {
        return;
    }
    let mut hist = [0usize; 256];
    for &p in raw.iter() {
        hist[usize::from(p)] += 1;
    }
    let cut = ((raw.len() as f64) * 0.005) as usize;
    let mut lo_acc = 0usize;
    let mut lo = 0usize;
    for (i, &c) in hist.iter().enumerate() {
        lo_acc += c;
        if lo_acc > cut {
            lo = i;
            break;
        }
    }
    let mut hi_acc = 0usize;
    let mut hi = 255usize;
    for (i, &c) in hist.iter().enumerate().rev() {
        hi_acc += c;
        if hi_acc > cut {
            hi = i;
            break;
        }
    }
    if hi <= lo {
        return;
    }
    let scale = 255.0 / ((hi - lo) as f64);
    let mut lut = [0u8; 256];
    for (i, entry) in lut.iter_mut().enumerate() {
        if i <= lo {
            *entry = 0;
        } else if i >= hi {
            *entry = 255;
        } else {
            *entry = (((i - lo) as f64) * scale)
                .round_ties_even()
                .clamp(0.0, 255.0) as u8;
        }
    }
    for p in raw.iter_mut() {
        *p = lut[usize::from(*p)];
    }
}

fn save_fast_png(
    path: &Path,
    data: &[u8],
    w: u32,
    h: u32,
    color: image::ExtendedColorType,
) -> io::Result<()> {
    let file = File::create(path)?;
    let writer = BufWriter::new(file);
    let enc = PngEncoder::new_with_quality(writer, CompressionType::Fast, PngFilter::NoFilter);
    enc.write_image(data, w, h, color).map_err(io::Error::other)
}

fn save_gray_ocr(path: &Path, data: &[u8], w: u32, h: u32) -> io::Result<()> {
    if path.extension().and_then(|e| e.to_str()) == Some("pgm") {
        let file = File::create(path)?;
        let mut writer = BufWriter::new(file);
        write!(writer, "P5\n{w} {h}\n255\n")?;
        writer.write_all(data)?;
        return writer.flush();
    }
    save_fast_png(path, data, w, h, image::ExtendedColorType::L8)
}

fn save_gray_pgm_inverted(path: &Path, data: &[u8], w: u32, h: u32) -> io::Result<()> {
    let file = File::create(path)?;
    let mut writer = BufWriter::new(file);
    write!(writer, "P5\n{w} {h}\n255\n")?;
    let mut row_buf = vec![0u8; (w as usize).max(1)];
    for chunk in data.chunks((w as usize).max(1)) {
        for (dst, &src) in row_buf[..chunk.len()].iter_mut().zip(chunk) {
            *dst = 255 - src;
        }
        writer.write_all(&row_buf[..chunk.len()])?;
    }
    writer.flush()
}

pub(crate) struct PrepMeta {
    pub(crate) w: u32,
    pub(crate) h: u32,
    pub(crate) gw: u32,
    pub(crate) gh: u32,
}

#[derive(Debug)]
pub(crate) enum PrepError {
    ReadFailed(String),
    EmptyCrop,
    TooSmall,
    Internal,
    WriteFailed(String),
}

pub(crate) fn prep_images_with_luma(
    src_path: &Path,
    crop_geom: &str,
    view_out: &Path,
    up_out: &Path,
    inv_out: &Path,
    capture_luma: bool,
) -> Result<(PrepMeta, Option<Vec<u8>>), PrepError> {
    let Some(mut dyn_img) = load_oriented_image(src_path) else {
        return Err(PrepError::ReadFailed(src_path.display().to_string()));
    };
    let (iw, ih) = (dyn_img.width(), dyn_img.height());
    if let Some((cx, cy, cw, ch)) = parse_crop(crop_geom, iw, ih) {
        if cw < 2 || ch < 2 {
            return Err(PrepError::EmptyCrop);
        }
        if (cx, cy, cw, ch) != (0, 0, iw, ih) {
            dyn_img = dyn_img.crop_imm(cx, cy, cw, ch);
        }
    }
    let rgb = dyn_img.into_rgb8();
    let (orig_w, orig_h) = rgb.dimensions();
    if orig_w < 2 || orig_h < 2 {
        return Err(PrepError::TooSmall);
    }

    let luma = rgb_to_luma8(&rgb).ok_or(PrepError::Internal)?;
    let (lw, lh) = luma.dimensions();
    let orig_luma = if capture_luma {
        Some(luma.as_raw().to_vec())
    } else {
        None
    };
    let mut sharp = if lw < 1200 {
        let nw = lw.checked_mul(3).ok_or(PrepError::Internal)?;
        let nh = lh.checked_mul(3).ok_or(PrepError::Internal)?;
        let Ok(src_im) = Image::from_vec_u8(lw, lh, luma.into_raw(), PixelType::U8) else {
            return Err(PrepError::Internal);
        };
        let mut dst_im = Image::new(nw, nh, PixelType::U8);
        let mut resizer = Resizer::new();
        let opts = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3));
        if resizer.resize(&src_im, &mut dst_im, &opts).is_err() {
            return Err(PrepError::Internal);
        }
        GrayImage::from_raw(nw, nh, dst_im.into_vec()).ok_or(PrepError::Internal)?
    } else {
        luma
    };

    unsharp_mask_in_place(&mut sharp, 120, 2);
    autocontrast_half_pct(&mut sharp);
    let (gw, gh) = sharp.dimensions();

    let inv_is_pgm = inv_out.extension().and_then(|e| e.to_str()) == Some("pgm");
    let write_res = if inv_is_pgm {
        let (r_view, (r_up, r_inv)) = rayon::join(
            || {
                save_fast_png(
                    view_out,
                    rgb.as_raw(),
                    orig_w,
                    orig_h,
                    image::ExtendedColorType::Rgb8,
                )
            },
            || {
                rayon::join(
                    || save_gray_ocr(up_out, sharp.as_raw(), gw, gh),
                    || save_gray_pgm_inverted(inv_out, sharp.as_raw(), gw, gh),
                )
            },
        );
        r_view.and(r_up).and(r_inv)
    } else {
        let (r_view, r_gray) = rayon::join(
            || {
                save_fast_png(
                    view_out,
                    rgb.as_raw(),
                    orig_w,
                    orig_h,
                    image::ExtendedColorType::Rgb8,
                )
            },
            || {
                save_gray_ocr(up_out, sharp.as_raw(), gw, gh)?;
                for p in sharp.as_mut() {
                    *p = 255 - *p;
                }
                save_gray_ocr(inv_out, sharp.as_raw(), gw, gh)
            },
        );
        r_view.and(r_gray)
    };
    if let Err(e) = write_res {
        return Err(PrepError::WriteFailed(e.to_string()));
    }

    Ok((
        PrepMeta {
            w: orig_w,
            h: orig_h,
            gw,
            gh,
        },
        orig_luma,
    ))
}

pub(crate) fn prep_images(
    src_path: &Path,
    crop_geom: &str,
    view_out: &Path,
    up_out: &Path,
    inv_out: &Path,
) -> Result<PrepMeta, PrepError> {
    prep_images_with_luma(src_path, crop_geom, view_out, up_out, inv_out, false).map(|(m, _)| m)
}

/// Entrypoint for `lucid-rs ocr-prep <src_path> <crop_geom> <view_out> <up_out> <inv_out>`.
pub fn run_ocr_prep(args: &[String]) -> i32 {
    if args.len() != 5 {
        eprintln!("usage: lucid-rs ocr-prep <src> <crop_geom> <view_out> <up_out> <inv_out>");
        return 2;
    }
    let src_path = Path::new(&args[0]);
    let crop_geom = &args[1];
    let view_out = Path::new(&args[2]);
    let up_out = Path::new(&args[3]);
    let inv_out = Path::new(&args[4]);

    match prep_images(src_path, crop_geom, view_out, up_out, inv_out) {
        Ok(meta) => {
            println!(
                "{{\"w\":{},\"h\":{},\"gw\":{},\"gh\":{}}}",
                meta.w, meta.h, meta.gw, meta.gh
            );
            0
        }
        Err(PrepError::ReadFailed(p)) => {
            eprintln!("error: cannot read image {p}");
            1
        }
        Err(PrepError::EmptyCrop) => {
            eprintln!("error: empty crop");
            3
        }
        Err(PrepError::TooSmall) => {
            eprintln!("error: image too small");
            4
        }
        Err(PrepError::Internal) => 1,
        Err(PrepError::WriteFailed(e)) => {
            eprintln!("error writing PNG outputs: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb_to_luma8_matches_image_crate_exactly() {
        let rgb = RgbImage::from_fn(97, 63, |x, y| {
            image::Rgb([
                ((x * 37 + y * 13) % 256) as u8,
                ((x * 19 + y * 53) % 256) as u8,
                ((x * 71 + y * 29) % 256) as u8,
            ])
        });
        let fast = rgb_to_luma8(&rgb).unwrap();
        let reference = image::imageops::grayscale(&rgb);
        assert_eq!(fast.as_raw(), reference.as_raw());
    }

    #[test]
    fn unsharp_mask_matches_scalar_reference() {
        let src = GrayImage::from_fn(73, 41, |x, y| {
            image::Luma([((x * 29 + y * 17 + (x ^ y)) % 256) as u8])
        });
        let mut fast = src.clone();
        unsharp_mask_in_place(&mut fast, 120, 2);

        // Scalar reference implementation
        let (w, h) = src.dimensions();
        let (wu, hu) = (w as usize, h as usize);
        let raw = src.as_raw();
        let mut tmp = vec![0f32; wu * hu];
        for y in 0..hu {
            for x in 0..wu {
                let mut acc = 0.0f32;
                for (ki, &kv) in UNSHARP_K.iter().enumerate() {
                    let sx = (x as isize + ki as isize - 2).clamp(0, wu as isize - 1) as usize;
                    acc += f32::from(raw[y * wu + sx]) * kv;
                }
                tmp[y * wu + x] = acc;
            }
        }
        let mut expected = vec![0u8; wu * hu];
        let factor = 120.0f32 / 100.0;
        for y in 0..hu {
            for x in 0..wu {
                let mut blur = 0.0f32;
                for (ki, &kv) in UNSHARP_K.iter().enumerate() {
                    let sy = (y as isize + ki as isize - 2).clamp(0, hu as isize - 1) as usize;
                    blur += tmp[sy * wu + x] * kv;
                }
                expected[y * wu + x] = apply_unsharp_px(raw[y * wu + x], blur, factor, 2);
            }
        }
        assert_eq!(fast.as_raw(), &expected);
    }

    #[test]
    fn prep_images_with_luma_handles_crop_pgm_and_errors() {
        let dir = std::env::temp_dir().join(format!("lucid_ocr_prep_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let src = dir.join("in.png");
        let img = RgbImage::from_fn(200, 100, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        });
        img.save(&src).unwrap();

        let view = dir.join("view.png");
        let up = dir.join("up.pgm");
        let inv = dir.join("inv.pgm");

        let (meta, luma) =
            prep_images_with_luma(&src, "80x40+10+10", &view, &up, &inv, true).unwrap();
        assert_eq!((meta.w, meta.h), (80, 40));
        assert_eq!((meta.gw, meta.gh), (240, 120));
        assert_eq!(luma.unwrap().len(), 80 * 40);
        assert!(view.is_file());
        assert!(up.is_file());
        assert!(inv.is_file());

        assert!(matches!(
            prep_images_with_luma(&src, "1x1+0+0", &view, &up, &inv, false),
            Err(PrepError::EmptyCrop)
        ));
        assert!(matches!(
            prep_images_with_luma(&dir.join("missing.png"), "", &view, &up, &inv, false),
            Err(PrepError::ReadFailed(_))
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
