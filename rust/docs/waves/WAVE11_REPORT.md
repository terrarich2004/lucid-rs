# Lucid Rust Migration — Wave 11 Report

## Backup & Rollback
- Pre-Wave-11 snapshot: [`~/.local/share/lucid-rust-backup-pre-wave11-20261211-162319`](~/.local/share/lucid-rust-backup-pre-wave11-20261211-162319) (`backup.tar.zst` 10,379,954 bytes, `SHA256SUMS` verified, `restore.sh --dry-run` verified).
- Original pre-Wave-1 and pre-Wave-9 snapshots remain untouched.
- All Wave 11 QML changes live inside [`apply.py`](../../../lucid/custom/apply.py) and custom QML files ([`ShotStageText.qml`](../../../lucid/custom/lucidshot/ShotStageText.qml), [`ShotTextPickerPanel.qml`](../../../lucid/custom/lucidshot/ShotTextPickerPanel.qml)), honoring `LUCID_USE_PYTHON=1` and automatic runtime fallback.

## `rust-anything` Verification Summary
- **`staging/ocr-boxes-helpers`** (`ocr_boxes_helpers.py` 476L -> `rust/src/port.rs` 1,242L, 2.6×): `rust-anything gate` **PASSED**
  - Coverage: **438/443 lines (98%)**
  - Recorded cases (`diff`): **2,425/2,425** match
  - Fuzz (`rust-anything fuzz`): **1,538/1,538** fresh cases match
  - Held-out (`gate`): **282 fresh + 450 perturbed** match
  - Clippy (`-D warnings`), `fmt`, `cargo test`: **PASSED**

## Wave 11 Improvements Implemented
- **`resolve-icons` optimization** ([`resolve_icons.rs`](../../crates/lucid-tools/src/resolve_icons.rs)):
  - Switched from scanning all inheritance levels upfront (167k files) to level-by-level traversal with `rayon` parallelism inside each level, early loop termination once all requested icons resolve, and symlink `stat()` deferred until stem match.
- **`envtool-icons` optimization** ([`envtool.rs`](../../crates/lucid-tools/src/envtool.rs)):
  - Prioritized `places/`/`scalable/`/`64x64`/`48x48` directories on LIFO traversal, pruned `symbolic/` subdirs once a non-symbolic match exists, and returned immediately on hitting max-score `folder.svg` (`10_000`).
- **Native Audio Monitor & Parallel Snapshot** ([`audio.rs`](../../crates/lucid-osd/src/audio.rs) -> `patch_audio` for `Audio.qml`):
  - `lucid-rs audio-watch`: `dlopen("libpulse.so.0")` event subscription with `die_with_parent()` (`PDEATHSIG`), filtering high-frequency `sink`/`source` `CHANGE` and `CLIENT` noise directly in Rust (eliminates the last external monitor `pactl subscribe`).
  - `lucid-rs audio-snapshot`: runs the 5 `pactl -f json list` queries + `pw-metadata -n default` concurrently via `std::thread::scope`.
- **Native LucidShot Character/Word/Line OCR** ([`ocr_boxes.rs`](../../crates/lucid-thumbs/src/ocr_boxes.rs) & shared `prep_images` in [`ocr.rs`](../../crates/lucid-thumbs/src/ocr.rs)):
  - `lucid-rs ocr-boxes`: in-process `ocr-prep`, concurrent `zbarimg` + dual-polarity `tesseract ... hocr` (and `tsv` fallback), pure-Rust hOCR XML parser, `lines_of_words`, `reflow`, and normalized box payload without Python/`PIL`/`numpy`/`fontTools` startup overhead. Wired into [`ShotStageText.qml`](../../../lucid/custom/lucidshot/ShotStageText.qml) and [`ShotTextPickerPanel.qml`](../../../lucid/custom/lucidshot/ShotTextPickerPanel.qml).
- **QML Lazy Unloading & Idle Layer Unmapping** ([`apply.py`](../../../lucid/custom/apply.py)):
  - Synchronous `Loader` + delayed unload timer (1,500 ms) + null-guards on `lucidkeys/Keyboard.qml` (`KeyboardFace`), `lucidswitch/Switcher.qml`, `lucidsession/Session.qml`, `lucidprefs/KeybindSheet.qml`, `lucidnews/WhatsNew.qml` (keeping inline `component Rich:`/`Shot:` at root scope).
  - Delayed 30 s `dataRequested = false` unload timer (`dataUnloadTimer`) in `lucidmoji/Moji.qml`.
  - Idle layer unmapping in `lucidosd/Osd.qml` (`visible: Monitors.surfacesUp && (osdWindow.cardShown || card.opacity > 0.01)`).

## Memory & Layer Comparison (Live `smaps_rollup` & `hyprctl layers`)

| Metric | Wave 10 Baseline (Before) | Wave 11 Settled Idle (After) | Post-7-IPC Exercise (Unloaded) | Wave 11 Delta (Settled) | Cumulative Delta (Pre-Wave-9 -> Wave 11) |
|---|---:|---:|---:|---:|---:|
| `quickshell` main (`PSS` / `RSS`) | 464.09 MB / 574.23 MB | **439.51 MB / 560.74 MB** | 461.63 MB / 586.75 MB | **−24.58 MB PSS** | **−46.25 MB PSS** (from 485.76 MB) |
| Audio watcher (`pactl subscribe` -> `lucid-rs audio-watch`) | 1.47 MB / 7.36 MB | **1.63 MB / 6.80 MB** (`PDEATHSIG`) | 1.63 MB / 6.80 MB | +0.16 MB PSS (−0.56 MB RSS) | `0` `pactl subscribe` left |
| **Total live tree (11 procs)** | **472.65 MB / 621.36 MB** (`PD 384.25`) | **448.11 MB / 607.68 MB** (`PD 374.39`) | **470.30 MB / 634.04 MB** | **−24.54 MB PSS** | **−47.36 MB PSS** (from 495.47 MB) |
| `hyprctl layers` count | 9 (incl. idle `Osd` overlay) | **4** (`Layer level 3` = `[]`) | **4** (`Layer level 3` = `[]`) | **−5 layers** | — |

## Wall-Clock Latency (Median of 5 Runs)

| Operation | Wave 10 Before | Wave 11 After | Wave 11 Speedup | Cumulative vs Original Python/sh |
|---|---:|---:|---:|---:|
| `resolve-icons` (`FairyWren_Dark`, 6 icons) | 126.34 ms | **8.66 ms** | **14.6×** | **~80.8×** (from ~699.75 ms) |
| `envtool-icons` (all 11 icon themes) | 45.89 ms | **13.98 ms** | **3.3×** | **65.6×** (from 916.85 ms) |
| `audio-snapshot` (5× `pactl` + `pw-metadata`) | 38.36 ms | **14.14 ms** | **2.7×** | — |
| `ocr-boxes` (600×140 2-line PNG, `eng+rus`) | 881.62 ms | **505.53 ms** | **1.74×** (−376.09 ms) | Eliminates PIL/numpy/fontTools startup (~1.74× net w/ C++ Tesseract) |

## Verification
- `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (**24/24 unit tests**): **ALL PASSED**.
- `~/.local/bin/lucid-rs`: **8,977,728 bytes** (+163,448 bytes vs Wave 10's 8,814,280 bytes).
- Parity verified: `resolve-icons` exact byte match; `envtool-icons` all 11 themes equal/better; `audio-snapshot` all 6 sections valid; `ocr-boxes` bit-for-bit identical `fullText`, `chars`, `words`, and `lines` vs `ocr_boxes.py` + `ocr.py`; `LUCID_USE_PYTHON=1` fallback verified on `ocr_boxes.py`.
- `apply.py --check`: `All 45 files already patched cleanly.`
- Live `quickshell`: single PID (`84627`), **0** `PPID=1` orphans, **0** QML errors/warnings from any modified file in `qs log`, IPC open -> close -> unload tested cleanly across all 7 overlays (`moji`, `keyboard`, `switcher`, `session`, `keybinds`, `whatsnew`, `snap`).
