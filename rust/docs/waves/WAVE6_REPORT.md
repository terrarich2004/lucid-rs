# Lucid Rust Migration — Wave 6 Report

## Scope Implemented
- **`crates/lucid-tools` + `lucid-rs` subcommands (`steam-library`, `startuptool-list`, `templates-list`, `usertool-probe`):**
  - Ported via `rust-anything` from `steam-library.py`, `startuptool.py list`, `templates.py list`, and `usertool.py probe` (`rust-anything gate` on `tools-helpers-rs`: **116/116 lines 100%**, **1805/1805 recorded + 187 fresh + 350 perturbed held-out cases**, 0 warnings, 0 unsafe).
  - Read-only queries run in native Rust (no Python/PyGObject startup overhead); all mutating administrative actions (`startuptool.py set`, `templates.py set/add/remove`, `usertool.py create/delete/modify`) stay cleanly on Python + Polkit.
- **`lucid-rs ocr-prep` (`crates/lucid-thumbs/src/ocr.rs`) + [`ocr_boxes.py`](../../../lucid/custom/lucidshot/ocr_boxes.py):**
  - Offloaded crop + upscale + grayscale (`fast_image_resize` + `image`) and dual-pass variant PPM generation to `lucid-rs ocr-prep`, made `PIL` import lazy inside [`ocr_boxes.py`](../../../lucid/custom/lucidshot/ocr_boxes.py), and launched `zbarimg` concurrently with dual `tesseract` passes (`LUCID_USE_PYTHON=1` & automatic PIL fallback preserved).
- **Idempotent Patcher ([`apply.py`](../../../lucid/custom/apply.py)):**
  - Added `patch_games_widget` (`lucidwidgets/GamesWidget.qml`), `patch_startup` (`Startup.qml`), `patch_templates` (`Templates.qml`), and `patch_users` (`Users.qml`), all guarding `LUCID_USE_PYTHON=1` and falling back automatically to `python3` on failure.

## Parity & Benchmarks
- **100% exact JSON output parity** verified against Python helpers for all 4 CLIs and `ocr_boxes.py`:

| Command / Operation | Python Baseline | After (`lucid-rs`) | Speedup |
|---|---:|---:|---|
| `steam-library` | 32.54 ms | **2.68 ms** | **12.1×** |
| `startuptool list` | 42.35 ms | **6.84 ms** | **6.2×** |
| `templates list` | 65.89 ms | **8.66 ms** | **7.6×** |
| `usertool probe` | 121.16 ms | **4.53 ms** | **26.8×** |
| `ocr-prep` (1080p prep-only) | 111.7 ms | **60.0 ms** | **1.86×** |

## Verification
- `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (12/12 unit tests): **ALL PASSED**.
- `apply.py --dry-run`: `4 applied, 29 already patched, 0 errors` (`GamesWidget.qml`, `Startup.qml`, `Templates.qml`, `Users.qml`, `ocr_boxes.py`).
