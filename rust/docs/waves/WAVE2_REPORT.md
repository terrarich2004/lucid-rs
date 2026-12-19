# Lucid Rust Migration — Wave 2 Report

## Scope Implemented
- **`crates/lucid-storage`** (`lucid-rs storage volumes | scan <path> <out> [hint]`):
  - Read-only disk/filesystem volume inspection (`volumes`) and recursive directory/category/duplicate/large-file scanner (`scan`).
  - Destructive and privileged operations (`clean`, `cleanup`, `health`, `trash-old`) intentionally remain on the original Python [`storagetool.py`](../../../quickshell/lucidprefs/storagetool.py).
  - Wired into [`Storage.qml`](../../../quickshell/Storage.qml) via [`apply.py`](../../../lucid/custom/apply.py) (`patch_storage`) with `rustFallback` and `LUCID_USE_PYTHON=1` fallback.
- **`crates/lucid-thumbs`** (`lucid-rs wallpaper-thumbs <dir> [live] [--also <file>]` + `wallpaper-thumbs-worker`):
  - Media filtering, GNU-find-compatible `{ino}-{size}-{mtime_sec}.{mtime_nsec:09}0.jpg` cache keying, cover-crop geometry (`cover_scale_dims`), detached `setsid`/`nice 19`/`flock` worker with Rayon (capped at 4 threads) + `fast_image_resize` (SIMD Lanczos3) JPEG generation + `ffmpeg` fallback for videos + 120-day cache pruning.
  - Wired into [`Dock.qml`](../../../quickshell/luciddocks/Dock.qml) (`patch_dock`) and [`ThemePage.qml`](../../../quickshell/lucidprefs/ThemePage.qml) (`patch_theme_page`) via [`apply.py`](../../../lucid/custom/apply.py) with automatic `wallpaper-thumbs.sh` fallback.

## `rust-anything` Verification Summary
- `staging/storage-helpers/rust/storage-helpers-rs`: `rust-anything gate` **PASSED** (65/66 lines 98% coverage; 1695/1695 recorded + 190 fresh + 350 perturbed held-out; caught Greek Final_Sigma lowercase parity edge case in `pretty_label`).
- `staging/thumbs-helpers/rust/thumbs-helpers-rs`: `rust-anything gate` **PASSED** (31/31 lines 100% coverage; 1343/1343 recorded + 193 fresh + 300 perturbed held-out; caught `i64` overflow edge case in `cover_scale_dims`).
- CLI parity verified:
  - `volumes`, `scan ~/.config/quickshell` (`d 699 17821696 0`), and `scan ~/.cache` (139,364 files) matched Python output cleanly.
  - `wallpaper-thumbs` cold/warm and `--also` listings matched `wallpaper-thumbs.sh` byte-for-byte.

## Benchmarks (Before vs After)

| Workload | Python / bash | `lucid-rs` | Speedup |
|---|---:|---:|---|
| `storagetool.py volumes` (5-run median) | 57.41 ms | **13.19 ms** | **4.35× faster** |
| `storagetool.py scan ~/.config/quickshell` | 52.92 ms | **4.93 ms** | **10.7× faster** |
| `storagetool.py scan ~/.cache` (139k files) | 667.11 ms | **351.57 ms** | **1.9× faster** |
| `wallpaper-thumbs` cold listing | 11.26 ms | **2.96 ms** | **3.8× faster** |
| 12× 1920×1080 wallpaper listing (6 JPG + 6 PNG) | 7.02 ms | **2.93 ms** | **2.40× faster** |
| 12× 1920×1080 full thumbnail batch generation | 778.77 ms | **64.11 ms** | **12.15× faster** |

## Live Shell & Binary Status
- Binary: `~/.local/bin/lucid-rs` — **6.65 MiB** (6,971,552 bytes; LTO thin, stripped, `panic = "abort"`).
- `apply.py --check`: `All 26 files already patched cleanly.`
- Live `quickshell` (`PID 10637`): single instance running, **0** QML errors in `log.qslog`, **0** `PPID=1` orphaned monitors.
