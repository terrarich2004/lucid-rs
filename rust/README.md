# Lucid Shell Rust Helpers (`lucid-rs`)

Modular native Rust workspace powering performance-critical daemons, probes, and image/OCR/palette pipelines for Lucid Shell (Quickshell + Hyprland).

## Workspace Layout

- `crates/lucid-core` — Shared primitives (`die_with_parent`, `open_term_signalfd`, JSON emit, path/markup/bytes helpers, optional `zbus` helpers)
- `crates/lucid-sys` — Zero-bloat `/proc` & `/sys` telemetry sampler (`sys-poll`)
- `crates/lucid-xdg` — XDG desktop scanner/watcher, `icon-theme.cache` `mmap` icon resolver, appearance/cursor/user/Steam/template probes
- `crates/lucid-media` — Wallpaper thumbnailer, SIMD screen-fit caching (`wall-fit`, `wall-avg-hex`), Lucid Lens thumbnails (`lens-thumbs`), LucidShot capture/crop/rounding
- `crates/lucid-ocr` — Parallel grayscale/unsharp OCR prep & native Tesseract/ZBar character/word/line box pipeline
- `crates/lucid-palette` — Material 3 palette generator, light/dark surface tinting, pywal conversion, shell env emitter, parallel Matugen renderer (`render-templates`, `merge-scheme`)
- `crates/lucid-watch` — Long-lived hardware/D-Bus/inotify/Wayland watchers (`clip-watch`, etc.) + parallel `audio-snapshot`
- `crates/lucid-bt` — BlueZ pairing agent, OBEX send/receive, BT state snapshot & watcher
- `crates/lucid-net` — NetworkManager profile/QR helper (`netinfo`)
- `crates/lucid-storage` — Read-only volume inspector & parallel disk analyzer
- `apps/lucid-rs` — Unified CLI dispatcher (`~/.local/bin/lucid-rs`)
- `benches/bench.sh` — `hyperfine` / Python latency & live `smaps_rollup` suite
- `docs/` — Architecture overview ([`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md)) and wave reports (`docs/waves/`)

## Development & Installation

```bash
make check    # cargo fmt --all -- --check, clippy -D warnings, cargo test --workspace
make build    # release build (target-cpu=native, mold, fat LTO)
make install  # atomic release install to ~/.local/bin/lucid-rs
make bench    # latency + live memory benchmark
```
