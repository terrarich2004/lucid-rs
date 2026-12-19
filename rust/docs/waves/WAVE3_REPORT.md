# Lucid Rust Migration — Wave 3 Report

## Scope Implemented
- **`crates/lucid-palette`** (`lucid-rs app-palette`, `lucid-rs gen-light-palette`, `lucid-rs gen-pywal-palette`):
  - Exact CIE L* (`tone`) / linear-light (`at_tone`) / CPython-exact `colorsys.rgb_to_hls` & `hls_to_rgb` engine with IEEE-754 banker's rounding (`f64::round_ties_even()`), `serde_json` `preserve_order`, and `Theme.qml` light-mode `surfaceTint` surface shifting/tinting.
  - Wired into [`apply-theme.sh`](../../../lucid/apply-theme.sh) and [`render-templates.sh`](../../../lucid/render-templates.sh) via `LUCID_PATCHES` in [`apply.py`](../../../lucid/custom/apply.py), honoring `LUCID_USE_PYTHON=1` and falling back automatically to Python if `lucid-rs` fails.
  - Intentionally **not** ported in Wave 3: [`ocr_boxes.py`](../../../lucid/custom/lucidshot/ocr_boxes.py) (relies on upstream [`ocr.py`](../../../quickshell/lucidshot/ocr.py) color-emoji bitmap matching using `fontTools.ttLib` + `numpy` + `PIL`) and on-demand daemons (`lumend.py`, `lensd.py`, `printd.py`, `desktop-icons.py`, `kdeconnect-bridge.py`).

## `rust-anything` Verification Summary
- `staging/palette-helpers/rust/palette-helpers-rs`: `rust-anything gate` **PASSED** (275/275 lines = **100% coverage**; **2744/2744** recorded cases match; **371 fresh + 372 perturbed** held-out cases pass; zero unsafe code, zero clippy warnings).
- Workspace checks (`cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` — 8 tests): **ALL PASSED**.

## Live CLI Parity & Latency Benchmarks
- **Byte-for-byte JSON & stdout parity** verified across all 6 shipped themes (`catppuccin-mocha`, `gruvbox`, `nightfox`, `nord`, `pywal`, `tokyo-night`) for `gen-light-palette`, `app-palette` (dark & light), `app-palette --scheme` (matugen format), and `gen-pywal-palette` (dark & light).

| CLI Command (5-run median) | Python | `lucid-rs` | Speedup |
|---|---:|---:|---|
| `app-palette` (light palette) | 24.44 ms | **1.85 ms** | **13.2× faster** |
| `gen-light-palette` (`tokyo-night`) | 24.29 ms | **2.01 ms** | **12.1× faster** |

## Patcher & Binary Status
- `~/.local/bin/lucid-rs`: **6.8 MB** release binary.
- `bash -n ~/.config/lucid/apply-theme.sh` & `bash -n ~/.config/lucid/render-templates.sh`: passed cleanly; executable permissions preserved.
- `apply.py --check`: `All 28 files already patched cleanly.`
