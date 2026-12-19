# Lucid Rust Migration — Wave 9 & Wave 10 Report

## Backup & Rollback
- Pre-Wave-9 snapshot: `~/.local/share/lucid-rust-backup-pre-wave9-20261211-155649` (`restore.sh --dry-run` verified, `SHA256SUMS` OK, `backup.tar.zst` 12,265,954 bytes).
- Pre-Wave-1 snapshot preserved untouched at `~/.local/share/lucid-rust-backup-20261211-085323`.
- All 10 QML integrations live inside [`apply.py`](../../../lucid/custom/apply.py) with `LUCID_USE_PYTHON=1` and automatic runtime fallback to original Python/bash/ImageMagick tools.

## `rust-anything` Verification Summary
- **`staging/wave9-helpers/rust/wave9-helpers-rs`**: `rust-anything gate` **PASSED**
  - Coverage: 127/128 lines (**99%**)
  - Recorded cases: **2,957/2,957** match
  - Fuzz (`rust-anything fuzz`): **1,861/1,861** fresh cases match
  - Held-out: **280 fresh + 662 perturbed** match
- **`staging/shot-helpers/rust/shot-helpers-rs`**: `rust-anything gate` **PASSED**
  - Coverage: 92/93 lines (**98%**)
  - Recorded cases: **1,102/1,102** match
  - Fuzz (`rust-anything fuzz`): **925/925** fresh cases match
  - Held-out: **233 fresh + 200 perturbed** match

## Wave 9 & Wave 10 Components Implemented
- **`crates/lucid-tools`:**
  - `lucid-rs resolve-icons` ([`resolve_icons.rs`](../../crates/lucid-tools/src/resolve_icons.rs)) -> [`IconTheme.qml`](../../../quickshell/luciddocks/IconTheme.qml)
  - `lucid-rs envtool-probe`, `lucid-rs envtool-icons` ([`envtool.rs`](../../crates/lucid-tools/src/envtool.rs)) -> [`Env.qml`](../../../quickshell/Env.qml)
  - `lucid-rs cursortheme-probe`, `lucid-rs cursorshadow-probe` ([`cursor.rs`](../../crates/lucid-tools/src/cursor.rs)) -> [`Pointer.qml`](../../../quickshell/Pointer.qml), [`Env.qml`](../../../quickshell/Env.qml)
  - `lucid-rs i18n-list`, `lucid-rs user-themes-list`, `lucid-rs keymap` ([`misc.rs`](../../crates/lucid-tools/src/misc.rs)) -> [`I18n.qml`](../../../quickshell/I18n.qml), [`Prefs.qml`](../../../quickshell/Prefs.qml), [`Keyboard.qml`](../../../quickshell/lucidkeys/Keyboard.qml)
- **`crates/lucid-osd`:**
  - `lucid-rs usb-watch` ([`usb.rs`](../../crates/lucid-osd/src/usb.rs), `AF_NETLINK` `NETLINK_KOBJECT_UEVENT` group 2 + `PDEATHSIG`) -> [`ToastEvents.qml`](../../../quickshell/lucidosd/ToastEvents.qml)
  - `lucid-rs icon-theme-watch` ([`icontheme.rs`](../../crates/lucid-osd/src/icontheme.rs), session `zbus` Portal + dconf + `PDEATHSIG`) -> [`IconTheme.qml`](../../../quickshell/luciddocks/IconTheme.qml)
- **`crates/lucid-bt`:**
  - `lucid-rs bt-send` ([`send.rs`](../../crates/lucid-bt/src/send.rs), detached OBEX sender with Portal FileChooser + progress notifications + `bluez#323` session-drop cancel) -> [`Bt.qml`](../../../quickshell/Bt.qml)
- **`crates/lucid-thumbs` & LucidShot QML:**
  - `lucid-rs shot-dims`, `shot-cut`, `shot-adopt`, `shot-live` ([`shot.rs`](../../crates/lucid-thumbs/src/shot.rs)) + `WxH+X+Y` geometry support in [`ocr.rs`](../../crates/lucid-thumbs/src/ocr.rs) -> [`ShotEngine.qml`](../../../quickshell/lucidshot/ShotEngine.qml) & [`ShotOverlay.qml`](../../../quickshell/lucidshot/ShotOverlay.qml)
  - Synchronous `Loader` (`stageLoader`) + `stageUnloadTimer` (1,500 ms) wrapping `ShotStage` in [`ShotOverlay.qml`](../../../quickshell/lucidshot/ShotOverlay.qml)

## Memory Comparison (Live `smaps_rollup`)

| Process | Before (PSS / RSS) | After (PSS / RSS) | Delta PSS |
|---|---:|---:|---:|
| `quickshell` (main, Vulkan) | 485.76 MB / 586.08 MB | **461.25 MB / 571.29 MB** | **−24.51 MB** |
| `udevadm monitor` -> `lucid-rs usb-watch` | 1.22 MB / 6.65 MB | **0.70 MB / 4.47 MB** | **−0.52 MB** |
| `gsettings monitor` -> `lucid-rs icon-theme-watch` | 1.06 MB / 9.47 MB | **0.85 MB / 5.12 MB** | **−0.21 MB** |
| **Total live tree (11 procs)** | **495.47 MB / 639.42 MB** | **469.79 MB / 618.41 MB** | **−25.68 MB** |

## Wall-Clock Latency (Median of 5 Runs)

| Operation | Before (Python / sh / magick) | After (`lucid-rs`) | Speedup |
|---|---:|---:|---:|
| `resolve-icons` (`FairyWren_Dark`, 4 icons) | 699.75 ms | **124.02 ms** | **5.6×** |
| `envtool-probe` | 90.60 ms | **3.63 ms** | **25.0×** |
| `envtool-icons` | 916.85 ms | **46.14 ms** | **19.9×** |
| `cursortheme-probe` | 61.30 ms | **1.51 ms** | **40.6×** |
| `cursorshadow-probe` | 49.38 ms | **1.88 ms** | **26.3×** |
| `keymap` | 37.47 ms | **3.68 ms** | **10.2×** |
| `i18n-list` | 45.27 ms | **8.14 ms** | **5.6×** |
| `user-themes-list` | 30.23 ms | **1.93 ms** | **15.7×** |
| `shot-cut` (1920×1080 -> 800×600 plain) | 205.39 ms | **44.93 ms** | **4.6×** |
| `shot-cut` (rounded `r=14`) | 285.02 ms | **47.13 ms** | **6.0×** |
| `shot-adopt` (1080p BMP -> PNG) | 273.00 ms | **36.42 ms** | **7.5×** |
| `shot-dims` (1080p PNG dimensions) | 87.97 ms | **1.33 ms** | **66.1×** |
| `ocr-prep` (crop + 3× Lanczos3 + unsharp + autocontrast + inv) | 1074.43 ms | **119.57 ms** | **9.0×** |

## Verification
- `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (20/20 unit tests): **ALL PASSED**.
- `~/.local/bin/lucid-rs`: **8,814,280 bytes** (+531,368 bytes vs Wave 8).
- `apply.py --check`: `All 40 files already patched cleanly.`
- Live `quickshell` (`PID 54621`): single instance running, **0** `PPID=1` orphaned monitors, **0** QML errors in `qs log`, `qs ipc call snap status` / `snap open` / `snap close` + delayed unload verified cleanly, `LUCID_USE_PYTHON=1` fallback verified.
