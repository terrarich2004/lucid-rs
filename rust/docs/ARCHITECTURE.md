# Lucid Shell Rust Workspace Architecture

## Design Principles

1. **Focused domain crates (`crates/*`)**: Each crate owns one subsystem and pulls only the dependencies that subsystem requires (e.g., `lucid-sys` has zero async/D-Bus/image crates; `lucid-palette` has zero async/image crates).
2. **Thin binary entrypoints (`apps/*`)**: `apps/lucid-rs` (`~/.local/bin/lucid-rs`) exposes 65 subcommands (64 public + 1 hidden worker) consumed by Quickshell QML, shell scripts, `systemd --user`, and `custom/apply.py`. Future heavyweight daemons (`lucid-lumen`, `lucid-lens`, `lucid-desktop`) can live as dedicated binaries under `apps/` while sharing `crates/*`.
3. **Host-tuned release profile**: `.cargo/config.toml` enables `target-cpu=native` + `mold`; workspace `[profile.release]` uses `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = true` (system allocator — `mimalloc` regressed short-lived CLI startup in benchmarks).

## Crate Map

| Crate | Modules | Key Dependencies | Responsibility |
|---|---|---|---|
| `lucid-core` | `lib`, `dbus` (opt) | `libc`, `serde`, `serde_json`, `zbus` (opt) | `die_with_parent`, `open_term_signalfd`, JSONL emit, path/URI/percent-decode/atomic-write/markup/bytes helpers, `strip_ansi`, `explain_matugen_error`, D-Bus variant helpers |
| `lucid-sys` | `syspoll` | `libc` | Fast `/proc` and `/sys` telemetry snapshot (`sys-poll`) |
| `lucid-xdg` | `apps`, `calfeeds`, `cursor`, `envtool`, `github`, `misc`, `nautilus`, `parsers`, `pickfile`, `resolve_icons`, `startup`, `steam`, `templates`, `users` | `lucid-core`, `futures-util`, `image`, `inotify`, `jiff`, `libc`, `rayon`, `serde`, `serde_json`, `tokio`, `zbus` | XDG app scan/watch, `icon-theme.cache` `mmap` icon lookup, `.ics` feeds, GitHub contributions, portal/zenity/kdialog `pickfile`, Nautilus defaults, and full `startuptool`/`envtool-apply`/`usertool`/`templates` CLIs |
| `lucid-media` | `lib`, `lens_thumbs`, `shot`, `wall` | `lucid-core`, `fast_image_resize`, `image`, `png`, `rayon`, `serde`, `serde_json`, `libc` | Wallpaper thumbnails/worker, SIMD screen-fit caching (`wall-fit`, `wall-avg-hex`, `desktop-luma`), Lens thumbnails (`lens-thumbs`), LucidShot capture/crop/rounding |
| `lucid-ocr` | `ocr`, `ocr_boxes` | `lucid-core`, `lucid-media`, `fast_image_resize`, `image`, `rayon`, `serde_json` | Parallel BT.709 grayscale, AVX2-friendly separable unsharp mask, PGM/PNG OCR prep, Tesseract/ZBar box pipeline |
| `lucid-palette` | `lib`, `cli`, `color`, `render`, `themes`, `palette_edit`, `scheme_gallery`, `add_theme`, `cosmic_theme` | `lucid-core`, `rayon`, `serde_json` | Material 3 palette generation, light/dark inversion, pywal conversion, POSIX shell env export, parallel Matugen renderer, `palette-edit`, `scheme-gallery`, `add-theme`, `cosmic-theme` |
| `lucid-watch` | `audio`, `camera`, `clip_watch`, `icontheme`, `kbd`, `kdeconnect`, `logind`, `net_watch`, `pinned`, `usb`, `wall_watch` | `lucid-core`, `futures-util`, `inotify`, `libc`, `serde`, `serde_json`, `tokio`, `wayland-client`, `wayland-protocols-wlr`, `zbus` | Long-lived watchers with `PDEATHSIG` (`clip-watch`, etc.), parallel `audio-snapshot`, and `kdeconnect-bridge` JSONL D-Bus daemon |
| `lucid-bt` | `agent`, `bt_state`, `dbus_common`, `receive`, `send` | `lucid-core` (`dbus`), `futures-util`, `libc`, `serde`, `serde_json`, `tokio`, `zbus` | BlueZ pairing agent, OBEX send/receive, BT snapshot/watcher |
| `lucid-net` | `lib` | `lucid-core` (`dbus`), `qrcode`, `serde`, `serde_json`, `tokio`, `zbus` | NetworkManager inspection, profile details, Wi-Fi QR payload |
| `lucid-storage` | `classify`, `scan`, `volumes` | `blake2`, `libc`, `rayon`, `serde`, `serde_json` | Parallel disk analyzer + volume/drive probe |
| `apps/lucid-rs` | `main` | `clap`, all `crates/*` | Unified multi-call binary (`~/.local/bin/lucid-rs`, 65 subcommands) |

## Wave Reports

Historical migration reports (`BASELINE.md`, `WAVE1_REPORT.md` .. `WAVE11_REPORT.md`, [`WAVE17_21_REPORT.md`](waves/WAVE17_21_REPORT.md)) live under [`docs/waves/`](waves/).
