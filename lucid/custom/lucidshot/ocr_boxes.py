#!/usr/bin/env python3
"""Character-level OCR with normalized bounding boxes for LucidShot.

Usage:
  ocr_boxes.py <src_path> <crop_geom> <lang> <out_dir> [upstream_ocr_py]

<crop_geom> is "" for whole image or "x,y,w,h" in source image pixels.
Runs dual-polarity Tesseract with hocr_char_boxes=1, reuses Lucid's upstream
lucidshot/ocr.py (emoji, lines_of, reflow) when available, and emits JSON with
per-character, per-word, and per-line normalized [0..1] coordinates.
Always prints a single JSON object to stdout and exits 0.
"""

from __future__ import annotations

import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import xml.etree.ElementTree as ET
from pathlib import Path

LINE_CLASSES = {"ocr_line", "ocr_header", "ocr_caption", "ocr_textfloat"}
BBOX_RE = re.compile(r"bbox\s+(\d+)\s+(\d+)\s+(\d+)\s+(\d+)")
CBBOX_RE = re.compile(r"x_bboxes\s+(\d+)\s+(\d+)\s+(\d+)\s+(\d+)")
CONF_RE = re.compile(r"x_wconf\s+(-?\d+(?:\.\d+)?)")
DOCTYPE_RE = re.compile(r"<!DOCTYPE[^>]*>", re.IGNORECASE)

NARROW_CHARS = set("iIl1|.,;:'!`\"()-[]{}ijltf")
WIDE_CHARS = set("mwMWШЩЖЮФЫ@#%&_")


def emit(payload: dict) -> None:
    sys.stdout.write(json.dumps(payload, ensure_ascii=False))
    sys.stdout.flush()


def clamp(v: float, lo: float = 0.0, hi: float = 1.0) -> float:
    return lo if v < lo else (hi if v > hi else v)


def cleanup_old_views(out_dir: Path, keep_name: str, max_age_sec: int = 3600) -> None:
    now = time.time()
    try:
        for p in out_dir.iterdir():
            if not p.name.startswith("view-") or p.name == keep_name:
                continue
            try:
                if now - p.stat().st_mtime > max_age_sec:
                    p.unlink(missing_ok=True)
            except OSError:
                pass
    except OSError:
        pass


def parse_crop(geom: str, img_w: int, img_h: int) -> tuple[int, int, int, int] | None:
    geom = geom.strip()
    if not geom:
        return None
    parts = [int(round(float(x))) for x in geom.split(",")]
    if len(parts) != 4:
        return None
    x, y, w, h = parts
    x0 = max(0, min(img_w, x))
    y0 = max(0, min(img_h, y))
    x1 = max(x0, min(img_w, x + w))
    y1 = max(y0, min(img_h, y + h))
    return (x0, y0, x1, y1)


def _parse_zbar_stdout(out: str) -> list[str]:
    seen: set[str] = set()
    res: list[str] = []
    for raw in out.splitlines():
        line = raw.strip()
        if line and line not in seen:
            seen.add(line)
            res.append(line)
    return res


def start_barcode_scan(img_path: Path):
    if not shutil.which("zbarimg"):
        return None
    try:
        return subprocess.Popen(
            ["zbarimg", "-q", "--raw", str(img_path)],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
        )
    except Exception:
        return None


def finish_barcode_scan(proc) -> list[str]:
    if proc is None:
        return []
    try:
        out, _ = proc.communicate(timeout=3)
        if proc.returncode not in (0, 4):
            return []
        return _parse_zbar_stdout(out or "")
    except Exception:
        try:
            proc.kill()
            proc.communicate()
        except Exception:
            pass
        return []


def _prep_images_rust(
    src_path: Path, crop_geom: str, view_path: Path, up_path: Path, inv_path: Path
) -> tuple[dict | None, str | None]:
    if os.environ.get("LUCID_USE_PYTHON") == "1":
        return None, None
    rs_bin = Path.home() / ".local" / "bin" / "lucid-rs"
    if not os.access(rs_bin, os.X_OK):
        return None, None
    try:
        res = subprocess.run(
            [str(rs_bin), "ocr-prep", str(src_path), crop_geom, str(view_path), str(up_path), str(inv_path)],
            capture_output=True,
            text=True,
            timeout=15,
            check=False,
        )
    except Exception:
        return None, None
    if res.returncode == 3:
        return None, "empty crop"
    if res.returncode == 4:
        return None, "image too small"
    if res.returncode != 0:
        return None, None
    try:
        meta = json.loads(res.stdout.strip() or "{}")
        if all(int(meta.get(k, 0)) > 0 for k in ("w", "h", "gw", "gh")):
            return meta, None
    except Exception:
        pass
    return None, None


def _prep_images_pil(
    src_path: Path, crop_geom: str, view_path: Path, up_path: Path, inv_path: Path
) -> tuple[dict | None, str | None]:
    from PIL import Image, ImageFilter, ImageOps

    with Image.open(src_path) as im_raw:
        im = im_raw.convert("RGB")

    box = parse_crop(crop_geom, im.width, im.height)
    if box is not None:
        if box[2] - box[0] < 2 or box[3] - box[1] < 2:
            return None, "empty crop"
        im = im.crop(box)

    orig_w, orig_h = im.size
    if orig_w < 2 or orig_h < 2:
        return None, "image too small"

    im.save(view_path, format="PNG", compress_level=3)
    gray = ImageOps.grayscale(im)
    if gray.width < 1200:
        gray = gray.resize((gray.width * 3, gray.height * 3), Image.Resampling.LANCZOS)
    gray = gray.filter(ImageFilter.UnsharpMask(radius=1, percent=120, threshold=2))
    gray = ImageOps.autocontrast(gray, cutoff=0.5)
    gw, gh = gray.size
    gray.save(up_path, format="PNG", compress_level=1)
    ImageOps.invert(gray).save(inv_path, format="PNG", compress_level=1)
    return {"w": orig_w, "h": orig_h, "gw": gw, "gh": gh}, None


def load_upstream_ocr(ocr_py_path: str):
    if not ocr_py_path:
        return None
    p = Path(ocr_py_path)
    if not p.is_file():
        return None
    spec = importlib.util.spec_from_file_location("lucidshot_upstream_ocr", str(p))
    if spec is None or spec.loader is None:
        return None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def char_weight(ch: str) -> float:
    if ch in NARROW_CHARS:
        return 0.45
    if ch in WIDE_CHARS:
        return 1.35
    return 1.0


def synth_chars(x0: float, x1: float, text: str) -> list[tuple[float, float, str]]:
    if not text:
        return []
    if x1 <= x0:
        x1 = x0 + max(1.0, float(len(text)))
    weights = [char_weight(ch) for ch in text]
    total = sum(weights) or float(len(text))
    span = x1 - x0
    cur = x0
    out: list[tuple[float, float, str]] = []
    for i, ch in enumerate(text):
        if i == len(text) - 1:
            nx = x1
        else:
            nx = cur + span * (weights[i] / total)
        out.append((cur, nx, ch))
        cur = nx
    return out


def parse_hocr_words(hocr_xml: str) -> list[dict]:
    if not hocr_xml.strip():
        return []
    cleaned = DOCTYPE_RE.sub("", hocr_xml)
    try:
        root = ET.fromstring(cleaned)
    except ET.ParseError:
        return []

    words: list[dict] = []
    line_seq = 0
    for el in root.iter():
        if not el.tag.endswith("span"):
            continue
        cls_tokens = set(el.attrib.get("class", "").split())
        if not (cls_tokens & LINE_CLASSES):
            continue
        line_key = (0, 0, line_seq)
        line_seq += 1

        for w_el in el.iter():
            if not w_el.tag.endswith("span"):
                continue
            w_cls = set(w_el.attrib.get("class", "").split())
            if "ocrx_word" not in w_cls:
                continue
            title = w_el.attrib.get("title", "")
            bm = BBOX_RE.search(title)
            if not bm:
                continue
            wx0, wy0, wx1, wy1 = (int(bm.group(1)), int(bm.group(2)), int(bm.group(3)), int(bm.group(4)))
            cm = CONF_RE.search(title)
            conf = float(cm.group(1)) if cm else -1.0

            c_list: list[tuple[float, float, str]] = []
            for c_el in w_el.iter():
                if not c_el.tag.endswith("span"):
                    continue
                if "ocrx_cinfo" not in c_el.attrib.get("class", "").split():
                    continue
                ct = "".join(c_el.itertext())
                if not ct or not ct.strip():
                    continue
                cbm = CBBOX_RE.search(c_el.attrib.get("title", ""))
                if not cbm:
                    continue
                cx0, cx1 = float(int(cbm.group(1))), float(int(cbm.group(3)))
                if len(ct) == 1:
                    c_list.append((cx0, max(cx0, cx1), ct))
                else:
                    c_list.extend(synth_chars(cx0, max(cx0, cx1), ct))

            if c_list:
                raw_text = "".join(c[2] for c in c_list)
                # Trim leading/trailing whitespace char slots if any existed
                while c_list and c_list[0][2].isspace():
                    c_list.pop(0)
                while c_list and c_list[-1][2].isspace():
                    c_list.pop()
                w_txt = "".join(c[2] for c in c_list)
            else:
                w_txt = "".join(w_el.itertext()).strip()
                c_list = synth_chars(float(wx0), float(wx1), w_txt)

            if not w_txt:
                continue

            words.append(
                {
                    "key": line_key,
                    "x": wx0,
                    "y": wy0,
                    "w": max(1, wx1 - wx0),
                    "h": max(1, wy1 - wy0),
                    "conf": conf,
                    "t": w_txt,
                    "chars": c_list,
                }
            )
    return words


def read_hocr_dual(up_path: Path, inv_path: Path, lang: str) -> list[dict]:
    procs = [
        subprocess.Popen(
            ["tesseract", str(p), "stdout", "-l", lang, "--dpi", "300", "-c", "hocr_char_boxes=1", "hocr"],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
        )
        for p in (up_path, inv_path)
    ]
    best_words: list[dict] = []
    best_score = -1.0
    for proc in procs:
        out, _ = proc.communicate()
        ws = parse_hocr_words(out)
        score = sum(len(w["t"]) * max(w["conf"], 0.0) for w in ws)
        if score > best_score:
            best_score = score
            best_words = ws
    return best_words


def fallback_words_of(tsv: str) -> list[dict]:
    words = []
    for row in tsv.splitlines()[1:]:
        p = row.split("\t")
        if len(p) < 12 or not p[11].strip():
            continue
        try:
            conf = float(p[10])
        except ValueError:
            conf = -1.0
        wx, wy, ww, wh = int(p[6]), int(p[7]), int(p[8]), int(p[9])
        wt = p[11].strip()
        words.append(
            {
                "key": (int(p[2]), int(p[3]), int(p[4])),
                "x": wx,
                "y": wy,
                "w": ww,
                "h": wh,
                "conf": conf,
                "t": wt,
                "chars": synth_chars(float(wx), float(wx + ww), wt),
            }
        )
    return words


def fallback_lines_from_words(best_words: list[dict]) -> list[dict]:
    lines_map: dict[tuple, dict] = {}
    order: list[tuple] = []
    for wd in best_words:
        k = wd["key"]
        if k not in lines_map:
            lines_map[k] = {
                "key": k,
                "items": [],
                "left": wd["x"],
                "right": wd["x"] + wd["w"],
                "top": wd["y"],
                "bottom": wd["y"] + wd["h"],
            }
            order.append(k)
        ln = lines_map[k]
        ln["items"].append(wd)
        ln["left"] = min(ln["left"], wd["x"])
        ln["right"] = max(ln["right"], wd["x"] + wd["w"])
        ln["top"] = min(ln["top"], wd["y"])
        ln["bottom"] = max(ln["bottom"], wd["y"] + wd["h"])

    lines = []
    for k in order:
        ln = lines_map[k]
        ln["items"].sort(key=lambda it: it["x"])
        ln["text"] = " ".join(it["t"] for it in ln["items"])
        lines.append(ln)
    return lines


def run_ocr(
    view_path: Path, up_path: Path, inv_path: Path, lang: str, upstream_py: str
) -> tuple[list[dict], str]:
    try:
        mod = load_upstream_ocr(upstream_py)
    except Exception:
        mod = None

    words = read_hocr_dual(up_path, inv_path, lang)

    # Fallback to upstream TSV / direct TSV if hOCR returned nothing
    if not words:
        if mod is not None and hasattr(mod, "read"):
            try:
                words = mod.read(str(up_path), str(inv_path), lang)
            except Exception:
                words = []
        if not words:
            procs = [
                subprocess.Popen(
                    ["tesseract", str(p), "stdout", "-l", lang, "--dpi", "300", "tsv"],
                    stdout=subprocess.PIPE,
                    stderr=subprocess.DEVNULL,
                    text=True,
                )
                for p in (up_path, inv_path)
            ]
            best_score = -1.0
            for proc in procs:
                out, _ = proc.communicate()
                ws = fallback_words_of(out)
                score = sum(len(w["t"]) * max(w["conf"], 0.0) for w in ws)
                if score > best_score:
                    best_score = score
                    words = ws

    if mod is not None and all(hasattr(mod, name) for name in ("emoji", "lines_of", "reflow")):
        try:
            cache_dir = getattr(mod, "CACHE", os.path.expanduser("~/.cache/lucidshot-ocr"))
            if cache_dir:
                os.makedirs(cache_dir, exist_ok=True)
            try:
                found, eaten = mod.emoji(str(view_path), str(up_path), words)
            except Exception:
                found, eaten = [], set()
            lines = mod.lines_of(words, found, eaten)
            full_text = str(mod.reflow(lines) or "").strip()
            return lines, full_text
        except Exception:
            pass

    lines = fallback_lines_from_words(words)
    full_text = "\n".join(ln["text"] for ln in lines).strip()
    return lines, full_text


def main() -> int:
    if len(sys.argv) < 5:
        emit({"status": "fail", "error": "usage: ocr_boxes.py <src> <crop> <lang> <out_dir> [ocr_py]"})
        return 0

    src_path = Path(sys.argv[1])
    crop_geom = sys.argv[2]
    lang = sys.argv[3].strip() or "eng"
    out_dir = Path(sys.argv[4])
    upstream_py = sys.argv[5] if len(sys.argv) > 5 else ""

    if not shutil.which("tesseract"):
        emit({"status": "notool"})
        return 0

    if not src_path.is_file():
        emit({"status": "fail", "error": "missing source image"})
        return 0

    out_dir.mkdir(parents=True, exist_ok=True)
    try:
        os.chmod(out_dir, 0o700)
    except OSError:
        pass

    ts_ms = int(time.time() * 1000)
    view_path = out_dir / f"view-{ts_ms}-{os.getpid()}.png"
    cleanup_old_views(out_dir, view_path.name)

    with tempfile.TemporaryDirectory(prefix="lucid-ocr-") as tmp:
        tmp_dir = Path(tmp)
        up_path = tmp_dir / "up.png"
        inv_path = tmp_dir / "inv.png"

        meta, prep_err = _prep_images_rust(src_path, crop_geom, view_path, up_path, inv_path)
        if meta is None and prep_err is None:
            meta, prep_err = _prep_images_pil(src_path, crop_geom, view_path, up_path, inv_path)
        if prep_err is not None or meta is None:
            emit({"status": "fail", "error": prep_err or "prep failed"})
            return 0

        orig_w, orig_h = int(meta["w"]), int(meta["h"])
        gw, gh = int(meta["gw"]), int(meta["gh"])

        zbar_proc = start_barcode_scan(view_path)
        lines, full_text = run_ocr(view_path, up_path, inv_path, lang, upstream_py)
        codes = finish_barcode_scan(zbar_proc)

    chars_out: list[dict] = []
    words_out: list[dict] = []
    lines_out: list[dict] = []

    inv_gw = 1.0 / max(1, gw)
    inv_gh = 1.0 / max(1, gh)

    for ln in lines:
        items = ln.get("items") or []
        valid_items = [it for it in items if str(it.get("t", "")).strip()]
        if not valid_items:
            continue

        cur_line = len(lines_out)
        line_start_char = len(chars_out)

        for idx_in_line, it in enumerate(valid_items):
            t = str(it.get("t", "")).strip()
            if idx_in_line > 0 and chars_out:
                prev_x1 = chars_out[-1]["x1"]
                next_x0 = clamp(float(it["x"]) * inv_gw)
                raw_chars = it.get("chars")
                if raw_chars and "".join(c[2] for c in raw_chars) == t:
                    next_x0 = clamp(float(raw_chars[0][0]) * inv_gw)
                sp_x0 = min(prev_x1, next_x0)
                sp_x1 = max(prev_x1, next_x0)
                chars_out.append(
                    {
                        "ch": " ",
                        "x0": round(sp_x0, 5),
                        "x1": round(sp_x1, 5),
                        "line": cur_line,
                        "word": -1,
                    }
                )

            raw_chars = it.get("chars")
            if not raw_chars or "".join(c[2] for c in raw_chars) != t:
                ix = float(it["x"])
                iw = float(it["w"])
                raw_chars = synth_chars(ix, ix + iw, t)

            word_id = len(words_out)
            w_start_char = len(chars_out)
            for cx0, cx1, ch in raw_chars:
                nx0 = clamp(float(cx0) * inv_gw)
                nx1 = clamp(max(float(cx0), float(cx1)) * inv_gw)
                if nx1 < nx0:
                    nx1 = nx0
                chars_out.append(
                    {
                        "ch": ch,
                        "x0": round(nx0, 5),
                        "x1": round(nx1, 5),
                        "line": cur_line,
                        "word": word_id,
                    }
                )
            w_end_char = len(chars_out) - 1

            wx = clamp(float(it["x"]) * inv_gw)
            wy = clamp(float(it["y"]) * inv_gh)
            ww = clamp(float(it["w"]) * inv_gw, 0.0, 1.0 - wx)
            wh = clamp(float(it["h"]) * inv_gh, 0.0, 1.0 - wy)
            words_out.append(
                {
                    "idx": word_id,
                    "line": cur_line,
                    "start": w_start_char,
                    "end": w_end_char,
                    "t": t,
                    "x": round(wx, 5),
                    "y": round(wy, 5),
                    "w": round(ww, 5),
                    "h": round(wh, 5),
                }
            )

        line_end_char = len(chars_out) - 1
        lx = clamp(float(ln["left"]) * inv_gw)
        ly = clamp(float(ln["top"]) * inv_gh)
        lr = clamp(float(ln["right"]) * inv_gw)
        lb = clamp(float(ln["bottom"]) * inv_gh)
        line_text = "".join(c["ch"] for c in chars_out[line_start_char : line_end_char + 1])
        lines_out.append(
            {
                "line": cur_line,
                "start": line_start_char,
                "end": line_end_char,
                "text": line_text,
                "x": round(lx, 5),
                "y": round(ly, 5),
                "w": round(max(0.0, lr - lx), 5),
                "h": round(max(0.0, lb - ly), 5),
            }
        )

    if not chars_out and not codes:
        emit(
            {
                "status": "empty",
                "image": str(view_path),
                "width": orig_w,
                "height": orig_h,
                "fullText": "",
                "codes": [],
                "chars": [],
                "lines": [],
                "words": [],
            }
        )
        return 0

    if not full_text and codes:
        full_text = "\n".join(codes)

    emit(
        {
            "status": "ok",
            "image": str(view_path),
            "width": orig_w,
            "height": orig_h,
            "fullText": full_text,
            "codes": codes,
            "chars": chars_out,
            "lines": lines_out,
            "words": words_out,
        }
    )
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except Exception as exc:
        emit({"status": "fail", "error": str(exc)})
        raise SystemExit(0)
