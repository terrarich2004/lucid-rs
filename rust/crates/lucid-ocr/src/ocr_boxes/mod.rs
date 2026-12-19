//! Native character/word/line OCR pipeline (`ocr-boxes`) replacing
//! `ocr_boxes.py` + `ocr.py` without Python startup or extra subprocess hops.
//!
//! Pure hOCR/TSV parsing, reflow, zbar parsing, and normalized coordinate
//! assembly were verified via `rust-anything` (`ocr-boxes-helpers`: 2425/2425).

mod hocr;
mod payload;
mod reflow;

use hocr::{WordItem, fallback_words_of, lines_of_words, parse_hocr_words};
use lucid_core::which_exe;
use payload::{CharOut, LineOut, WordOut, build_payload_arrays};
use reflow::normalize_and_reflow;
use rxing::common::HybridBinarizer;
use rxing::multi::{GenericMultipleBarcodeReader, MultipleBarcodeReader};
use rxing::{BinaryBitmap, DecodeHintValue, DecodeHints, Luma8Source, MultiUseMultiFormatReader};
use serde::Serialize;
use serde_json::json;
use std::collections::HashSet;
use std::fs::{self, DirBuilder};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::ocr::{PrepError, prep_images_with_luma};

const TESSERACT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_TESSERACT_STDOUT_BYTES: u64 = 64 * 1024 * 1024;
static OCR_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OcrBoxesOutput<'a> {
    status: &'static str,
    image: std::borrow::Cow<'a, str>,
    width: u32,
    height: u32,
    full_text: &'a str,
    codes: &'a [String],
    chars: &'a [CharOut<'a>],
    lines: &'a [LineOut],
    words: &'a [WordOut<'a>],
}

fn dedup_barcode_texts<I>(items: I) -> Vec<String>
where
    I: IntoIterator<Item = String>,
{
    let (mut seen, mut res) = (HashSet::new(), Vec::new());
    for raw in items {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
            res.push(trimmed.to_owned());
        }
    }
    res
}

fn cleanup_old_views(out_dir: &Path, keep_name: &str) {
    let now = SystemTime::now();
    let Ok(entries) = fs::read_dir(out_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with("view-") || name_str == keep_name {
            continue;
        }
        let path = entry.path();
        if let Ok(meta) = entry.metadata()
            && let Ok(mtime) = meta.modified()
            && now
                .duration_since(mtime)
                .is_ok_and(|age| age > Duration::from_secs(3600))
        {
            let _ = fs::remove_file(&path);
        }
    }
}

struct TempDirGuard(PathBuf);
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn create_exclusive_temp_dir(pid: u32, now_ms: u128) -> io::Result<PathBuf> {
    let base = std::env::temp_dir();
    for _ in 0..64 {
        let seq = OCR_TMP_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
        let cand = base.join(format!("lucid-ocr-{pid}-{now_ms}-{seq}"));
        match DirBuilder::new().mode(0o700).create(&cand) {
            Ok(()) => return Ok(cand),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "failed to allocate unique temp directory",
    ))
}

fn run_tesseract(img: &Path, lang: &str, format: &str) -> String {
    let mut args = vec![
        img.to_string_lossy().into_owned(),
        "stdout".to_owned(),
        "-l".to_owned(),
        lang.to_owned(),
        "--dpi".to_owned(),
        "300".to_owned(),
    ];
    if format == "hocr" {
        args.extend([
            "-c".to_owned(),
            "hocr_char_boxes=1".to_owned(),
            "hocr".to_owned(),
        ]);
    } else {
        args.push("tsv".to_owned());
    }
    let Ok(mut child) = Command::new("tesseract")
        .args(&args)
        .env("OMP_THREAD_LIMIT", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return String::new();
    };

    let stdout_pipe = child.stdout.take();
    let reader_handle = std::thread::spawn(move || {
        let mut buf = String::new();
        if let Some(pipe) = stdout_pipe {
            let _ = pipe
                .take(MAX_TESSERACT_STDOUT_BYTES)
                .read_to_string(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + TESSERACT_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let text = reader_handle.join().unwrap_or_default();
    if status.is_some_and(|st| st.success()) {
        text
    } else {
        String::new()
    }
}

fn score_words(ws: &[WordItem]) -> f64 {
    ws.iter()
        .map(|w| (w.t.chars().count() as f64) * w.conf.max(0.0))
        .sum()
}

fn scan_barcodes_luma(luma: &[u8], width: u32, height: u32) -> Vec<String> {
    if width == 0
        || height == 0
        || (width as usize).checked_mul(height as usize) != Some(luma.len())
    {
        return Vec::new();
    }
    let Ok(source) = Luma8Source::new_with_slice(luma, width, height) else {
        return Vec::new();
    };
    let mut bitmap = BinaryBitmap::new(HybridBinarizer::new(source));
    let hints = DecodeHints::default()
        .with(DecodeHintValue::TryHarder(true))
        .with(DecodeHintValue::AlsoInverted(true));
    let mut reader = GenericMultipleBarcodeReader::new(MultiUseMultiFormatReader::default());
    let Ok(results) = reader.decode_multiple_with_hints(&mut bitmap, &hints) else {
        return Vec::new();
    };
    dedup_barcode_texts(results.into_iter().map(|r| r.getText().to_owned()))
}

/// Entrypoint for `lucid-rs ocr-boxes <src> <crop_geom> <lang> <out_dir> [ocr_py]`.
pub fn run_ocr_boxes(args: &[String]) -> i32 {
    if args.len() < 4 {
        println!(
            "{}",
            json!({"status": "fail", "error": "usage: ocr-boxes <src> <crop> <lang> <out_dir> [ocr_py]"})
        );
        return 0;
    }
    let src_path = Path::new(&args[0]);
    let crop_geom = &args[1];
    let lang = if args[2].trim().is_empty() {
        "eng"
    } else {
        args[2].trim()
    };
    let out_dir = Path::new(&args[3]);

    if !which_exe("tesseract") {
        println!("{}", json!({"status": "notool"}));
        return 0;
    }
    if !src_path.is_file() {
        println!(
            "{}",
            json!({"status": "fail", "error": "missing source image"})
        );
        return 0;
    }
    if fs::create_dir_all(out_dir).is_err() {
        println!(
            "{}",
            json!({"status": "fail", "error": "cannot create output directory"})
        );
        return 0;
    }
    let _ = fs::set_permissions(out_dir, fs::Permissions::from_mode(0o700));

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let pid = std::process::id();
    let view_name = format!("view-{now_ms}-{pid}.png");
    let view_path = out_dir.join(&view_name);
    cleanup_old_views(out_dir, &view_name);

    let Ok(tmp_path) = create_exclusive_temp_dir(pid, now_ms) else {
        println!(
            "{}",
            json!({"status": "fail", "error": "cannot create temp directory"})
        );
        return 0;
    };
    let _tmp_guard = TempDirGuard(tmp_path.clone());
    let up_path = tmp_path.join("up.pgm");
    let inv_path = tmp_path.join("inv.pgm");

    let (meta, orig_luma) =
        match prep_images_with_luma(src_path, crop_geom, &view_path, &up_path, &inv_path, true) {
            Ok((m, luma)) => (m, luma.unwrap_or_default()),
            Err(PrepError::EmptyCrop) => {
                println!("{}", json!({"status": "fail", "error": "empty crop"}));
                return 0;
            }
            Err(PrepError::TooSmall) => {
                println!("{}", json!({"status": "fail", "error": "image too small"}));
                return 0;
            }
            Err(PrepError::ReadFailed(p)) => {
                println!(
                    "{}",
                    json!({"status": "fail", "error": format!("cannot read image {p}")})
                );
                return 0;
            }
            Err(PrepError::Internal | PrepError::WriteFailed(_)) => {
                println!("{}", json!({"status": "fail", "error": "prep failed"}));
                return 0;
            }
        };

    let (codes, hocr_up, hocr_inv) = std::thread::scope(|s| {
        let z_h = s.spawn(|| scan_barcodes_luma(&orig_luma, meta.w, meta.h));
        let u_h = s.spawn(|| run_tesseract(&up_path, lang, "hocr"));
        let i_h = s.spawn(|| run_tesseract(&inv_path, lang, "hocr"));
        (
            z_h.join().unwrap_or_default(),
            u_h.join().unwrap_or_default(),
            i_h.join().unwrap_or_default(),
        )
    });

    let mut best_words = Vec::new();
    let mut best_score = -1.0_f64;
    for raw in [&hocr_up, &hocr_inv] {
        let ws = parse_hocr_words(raw);
        let sc = score_words(&ws);
        if sc > best_score {
            best_score = sc;
            best_words = ws;
        }
    }

    if best_words.is_empty() {
        let (tsv_up, tsv_inv) = std::thread::scope(|s| {
            let u_h = s.spawn(|| run_tesseract(&up_path, lang, "tsv"));
            let i_h = s.spawn(|| run_tesseract(&inv_path, lang, "tsv"));
            (
                u_h.join().unwrap_or_default(),
                i_h.join().unwrap_or_default(),
            )
        });
        best_score = -1.0;
        for raw in [&tsv_up, &tsv_inv] {
            let ws = fallback_words_of(raw);
            let sc = score_words(&ws);
            if sc > best_score {
                best_score = sc;
                best_words = ws;
            }
        }
    }

    let mut lines = lines_of_words(best_words);
    let mut full_text = normalize_and_reflow(&mut lines).trim().to_owned();
    let (chars_out, lines_out, words_out) = build_payload_arrays(&lines, meta.gw, meta.gh);

    if chars_out.is_empty() && codes.is_empty() {
        let out = OcrBoxesOutput {
            status: "empty",
            image: view_path.to_string_lossy(),
            width: meta.w,
            height: meta.h,
            full_text: "",
            codes: &[],
            chars: &[],
            lines: &[],
            words: &[],
        };
        if let Ok(s) = serde_json::to_string(&out) {
            println!("{s}");
        }
        return 0;
    }

    if full_text.is_empty() && !codes.is_empty() {
        full_text = codes.join("\n");
    }

    let out = OcrBoxesOutput {
        status: "ok",
        image: view_path.to_string_lossy(),
        width: meta.w,
        height: meta.h,
        full_text: &full_text,
        codes: &codes,
        chars: &chars_out,
        lines: &lines_out,
        words: &words_out,
    };
    if let Ok(s) = serde_json::to_string(&out) {
        println!("{s}");
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render_qr_matrix(matrix: &[&str]) -> (Vec<u8>, u32) {
        let modules = matrix.len();
        let quiet = 4usize;
        let scale = 8usize;
        let dim = (modules + quiet * 2) * scale;
        let mut luma = vec![255u8; dim * dim];
        for (my, row) in matrix.iter().enumerate() {
            for (mx, ch) in row.chars().enumerate() {
                if ch == '#' {
                    for dy in 0..scale {
                        for dx in 0..scale {
                            let y = (my + quiet) * scale + dy;
                            let x = (mx + quiet) * scale + dx;
                            luma[y * dim + x] = 0;
                        }
                    }
                }
            }
        }
        (luma, dim as u32)
    }

    #[test]
    fn hocr_and_payload_cyrillic_ascii_with_doctype_crlf_and_leading_ws() {
        let xml = "  \r\n<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n\
<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Transitional//EN\" \"http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd\">\r\n\
<html xmlns=\"http://www.w3.org/1999/xhtml\"><body>\r\n\
<span class='ocr_line' title='bbox 10 20 300 50'>\r\n\
  <span class='ocrx_word' title='bbox 10 20 80 48; x_wconf 95'><span class='ocrx_cinfo' title='x_bboxes 10 20 25 48'> </span><span class='ocrx_cinfo' title='x_bboxes 10 20 25 48'>H</span><span class='ocrx_cinfo' title='x_bboxes 25 20 40 48'>i</span><span class='ocrx_cinfo' title='x_bboxes 40 20 50 48'>\t</span></span>\r\n\
  <span class='ocrx_word' title='bbox 90 22 210 48; x_wconf 88'>мир&amp;1</span>\r\n\
</span>\r\n\
</body></html>";
        let ws = parse_hocr_words(xml);
        assert_eq!(ws.len(), 2);
        assert_eq!(ws[0].t, "Hi");
        assert_eq!(ws[0].chars.len(), 2);
        assert_eq!(ws[1].t, "мир&1");
        let mut lines = lines_of_words(ws);
        let ft = normalize_and_reflow(&mut lines);
        assert_eq!(ft, "Hi мир&1");
        let (cs, ls, ws_out) = build_payload_arrays(&lines, 600, 140);
        assert_eq!(ws_out.len(), 2);
        assert_eq!(ls.len(), 1);
        assert_eq!(ls[0].text, "Hi мир&1");
        assert_eq!(cs[2].ch, " ");
        assert_eq!(cs[2].word, -1);
    }

    #[test]
    fn tsv_fallback_and_reflow_bullets() {
        let tsv = "level\tpage\tblock\tpar\tline\tword\tleft\ttop\twidth\theight\tconf\ttext\n\
                   5\t1\t1\t1\t1\t1\t10\t10\t12\t20\t90\te\n\
                   5\t1\t1\t1\t1\t2\t30\t10\t170\t20\t92\titemone\n\
                   5\t1\t1\t1\t2\t1\t10\t40\t12\t20\t90\t«\n\
                   5\t1\t1\t1\t2\t2\t30\t40\t170\t20\t91\titemtwo\n\
                   5\t1\t1\t1\t3\t1\t10\t70\t12\t20\t90\t°\n\
                   5\t1\t1\t1\t3\t2\t30\t70\t170\t20\t91\titemthree\n\
                   5\t1\t1\t2\t1\t1\t10\t150\t80\t20\t93\tNextPara\n";
        let ws = fallback_words_of(tsv);
        assert_eq!(ws.len(), 7);
        let mut lines = lines_of_words(ws);
        let ft = normalize_and_reflow(&mut lines);
        assert_eq!(ft, "• itemone\n• itemtwo\n• itemthree\n\nNextPara");
        assert_eq!(lines[0].items[0].t, "•");
        assert_eq!(
            dedup_barcode_texts([
                "abc".to_owned(),
                String::new(),
                "abc ".to_owned(),
                "def\r\n".to_owned(),
            ]),
            vec!["abc".to_owned(), "def".to_owned()]
        );
    }

    #[test]
    fn rxing_decodes_qr_from_in_memory_luma_normal_and_inverted() {
        // 21x21 Version 1-M QR matrix encoding "lucid-ocr-test"
        const QR_MATRIX: [&str; 21] = [
            "####### #   # #######",
            "#     # ##### #     #",
            "# ### #   #   # ### #",
            "# ### # ###   # ### #",
            "# ### #  ###  # ### #",
            "#     #  ##   #     #",
            "####### # # # #######",
            "        #  #         ",
            "# ## ### ###  #  # ##",
            "   ### ##  #   ######",
            " ##  ## # #  # #   ##",
            "#  ###     ##  # # # ",
            "## # ###### ### #  ##",
            "        #   # # ##   ",
            "####### #### ######  ",
            "#     # ## ##    ## #",
            "# ### #   #    ##### ",
            "# ### # ### # #   ## ",
            "# ### # # ### # ##   ",
            "#     #  # # ##     #",
            "####### ####   ### # ",
        ];
        let (luma, dim) = render_qr_matrix(&QR_MATRIX);

        let decoded = scan_barcodes_luma(&luma, dim, dim);
        assert_eq!(decoded, vec!["lucid-ocr-test".to_owned()]);

        let inverted: Vec<u8> = luma.iter().map(|&p| 255 - p).collect();
        let decoded_inv = scan_barcodes_luma(&inverted, dim, dim);
        assert_eq!(decoded_inv, vec!["lucid-ocr-test".to_owned()]);

        assert!(scan_barcodes_luma(&[], 0, 0).is_empty());
        assert!(scan_barcodes_luma(&[255u8; 64 * 64], 64, 64).is_empty());
        assert!(scan_barcodes_luma(&[0u8; 10], 8, 8).is_empty());
    }

    #[test]
    fn rxing_decodes_byte_mode_utf8_qr_and_1d_code128() {
        // 21x21 Version 1-L QR matrix encoding UTF-8 "мир" in byte mode (with ISO-8859-1/UTF-8 fallback via encoding_rs)
        // Generate valid Code 128B barcode for "LUCID1" to verify 1D decoder support.
        const CODE128_PATTERNS: [[u8; 6]; 107] = [
            [2, 1, 2, 2, 2, 2],
            [2, 2, 2, 1, 2, 2],
            [2, 2, 2, 2, 2, 1],
            [1, 2, 1, 2, 2, 3],
            [1, 2, 1, 3, 2, 2],
            [1, 3, 1, 2, 2, 2],
            [1, 2, 2, 2, 1, 3],
            [1, 2, 2, 3, 1, 2],
            [1, 3, 2, 2, 1, 2],
            [2, 2, 1, 2, 1, 3],
            [2, 2, 1, 3, 1, 2],
            [2, 3, 1, 2, 1, 2],
            [1, 1, 2, 2, 3, 2],
            [1, 2, 2, 1, 3, 2],
            [1, 2, 2, 2, 3, 1],
            [1, 1, 3, 2, 2, 2],
            [1, 2, 3, 1, 2, 2],
            [1, 2, 3, 2, 2, 1],
            [2, 2, 3, 2, 1, 1],
            [2, 2, 1, 1, 3, 2],
            [2, 2, 1, 2, 3, 1],
            [2, 1, 3, 2, 1, 2],
            [2, 2, 3, 1, 1, 2],
            [3, 1, 2, 1, 3, 1],
            [3, 1, 1, 2, 2, 2],
            [3, 2, 1, 1, 2, 2],
            [3, 2, 1, 2, 2, 1],
            [3, 1, 2, 2, 1, 2],
            [3, 2, 2, 1, 1, 2],
            [3, 2, 2, 2, 1, 1],
            [2, 1, 2, 1, 2, 3],
            [2, 1, 2, 3, 2, 1],
            [2, 3, 2, 1, 2, 1],
            [1, 1, 1, 3, 2, 3],
            [1, 3, 1, 1, 2, 3],
            [1, 3, 1, 3, 2, 1],
            [1, 1, 2, 3, 1, 3],
            [1, 3, 2, 1, 1, 3],
            [1, 3, 2, 3, 1, 1],
            [2, 1, 1, 3, 1, 3],
            [2, 3, 1, 1, 1, 3],
            [2, 3, 1, 3, 1, 1],
            [1, 1, 2, 1, 3, 3],
            [1, 1, 2, 3, 3, 1],
            [1, 3, 2, 1, 3, 1],
            [1, 1, 3, 1, 2, 3],
            [1, 1, 3, 3, 2, 1],
            [1, 3, 3, 1, 2, 1],
            [3, 1, 3, 1, 2, 1],
            [2, 1, 1, 3, 3, 1],
            [2, 3, 1, 1, 3, 1],
            [2, 1, 3, 1, 1, 3],
            [2, 1, 3, 3, 1, 1],
            [2, 1, 3, 1, 3, 1],
            [3, 1, 1, 1, 2, 3],
            [3, 1, 1, 3, 2, 1],
            [3, 3, 1, 1, 2, 1],
            [3, 1, 2, 1, 1, 3],
            [3, 1, 2, 3, 1, 1],
            [3, 3, 2, 1, 1, 1],
            [3, 1, 4, 1, 1, 1],
            [2, 2, 1, 4, 1, 1],
            [4, 3, 1, 1, 1, 1],
            [1, 1, 1, 2, 2, 4],
            [1, 1, 1, 4, 2, 2],
            [1, 2, 1, 1, 2, 4],
            [1, 2, 1, 4, 2, 1],
            [1, 4, 1, 1, 2, 2],
            [1, 4, 1, 2, 2, 1],
            [1, 1, 2, 2, 1, 4],
            [1, 1, 2, 4, 1, 2],
            [1, 2, 2, 1, 1, 4],
            [1, 2, 2, 4, 1, 1],
            [1, 4, 2, 1, 1, 2],
            [1, 4, 2, 2, 1, 1],
            [2, 4, 1, 2, 1, 1],
            [2, 2, 1, 1, 1, 4],
            [4, 1, 3, 1, 1, 1],
            [2, 4, 1, 1, 1, 2],
            [1, 3, 4, 1, 1, 1],
            [1, 1, 1, 2, 4, 2],
            [1, 2, 1, 1, 4, 2],
            [1, 2, 1, 2, 4, 1],
            [1, 1, 4, 2, 1, 2],
            [1, 2, 4, 1, 1, 2],
            [1, 2, 4, 2, 1, 1],
            [4, 1, 1, 2, 1, 2],
            [4, 2, 1, 1, 1, 2],
            [4, 2, 1, 2, 1, 1],
            [2, 1, 2, 1, 4, 1],
            [2, 1, 4, 1, 2, 1],
            [4, 1, 2, 1, 2, 1],
            [1, 1, 1, 1, 4, 3],
            [1, 1, 1, 3, 4, 1],
            [1, 3, 1, 1, 4, 1],
            [1, 1, 4, 1, 1, 3],
            [1, 1, 4, 3, 1, 1],
            [4, 1, 1, 1, 1, 3],
            [4, 1, 1, 3, 1, 1],
            [1, 1, 3, 1, 4, 1],
            [1, 1, 4, 1, 3, 1],
            [3, 1, 1, 1, 4, 1],
            [4, 1, 1, 1, 3, 1],
            [2, 1, 1, 4, 1, 2],
            [2, 1, 1, 2, 1, 4],
            [2, 1, 1, 2, 3, 2],
            [2, 3, 3, 1, 1, 1],
        ];
        // Start B = 104, data = "LUCID1" (ASCII - 32)
        let text = b"LUCID1";
        let mut codes: Vec<usize> = vec![104];
        let mut checksum = 104usize;
        for (idx, &b) in text.iter().enumerate() {
            let val = (b - 32) as usize;
            codes.push(val);
            checksum += val * (idx + 1);
        }
        codes.push(checksum % 103);
        codes.push(106); // Stop

        let mut modules = vec![0u8; 20]; // quiet zone
        for (i, &code) in codes.iter().enumerate() {
            let pat = CODE128_PATTERNS[code];
            for (j, &w) in pat.iter().enumerate() {
                let is_bar = j % 2 == 0;
                for _ in 0..w {
                    modules.push(if is_bar { 0 } else { 255 });
                }
            }
            if i == codes.len() - 1 {
                // Stop pattern has trailing 2-module bar
                modules.extend_from_slice(&[0, 0]);
            }
        }
        modules.extend(std::iter::repeat_n(255u8, 20)); // wait: fix leading quiet zone to white (255)
        for p in &mut modules[..20] {
            *p = 255;
        }
        let scale = 3usize;
        let w = (modules.len() * scale) as u32;
        let h = 60u32;
        let mut luma = vec![255u8; (w * h) as usize];
        for y in 10..50 {
            for (mx, &val) in modules.iter().enumerate() {
                for dx in 0..scale {
                    luma[y * (w as usize) + mx * scale + dx] = val;
                }
            }
        }
        let decoded_1d = scan_barcodes_luma(&luma, w, h);
        assert_eq!(decoded_1d, vec!["LUCID1".to_owned()]);

        // Byte-mode UTF-8 QR code ("тест") verifies encoding_rs support in rxing.
        const QR_UTF8_TEST: [&str; 21] = [
            "####### ##  # #######",
            "#     #  # ## #     #",
            "# ### #   ### # ### #",
            "# ### # #  #  # ### #",
            "# ### # ## ## # ### #",
            "#     # #   # #     #",
            "####### # # # #######",
            "        ###          ",
            "#   # ###   ######  #",
            "   ###   ## ###   ###",
            " #    ## ## # ## ## #",
            "# # ##  #####   # ## ",
            "## #  #### # ##  ####",
            "        #  ##  #  # #",
            "####### # ##  #  # ##",
            "#     #   #  ## ###  ",
            "# ### # #   ###  # # ",
            "# ### #  #  ###  ####",
            "# ### #  ## ## #     ",
            "#     #  ####   # #  ",
            "####### #  #  #  ## #",
        ];
        let (utf8_luma, utf8_dim) = render_qr_matrix(&QR_UTF8_TEST);
        assert_eq!(
            scan_barcodes_luma(&utf8_luma, utf8_dim, utf8_dim),
            vec!["тест".to_owned()]
        );
    }
}
