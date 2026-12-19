# Lucid & `lucid-rs`

Source code for **Lucid Shell** (Quickshell + Hyprland), its configuration/theming scripts (`lucid/`), and the native Rust helper workspace (`rust/` / `lucid-rs`).

## Layout

- `rust/` — Native Rust workspace (`lucid-rs`): daemons, system/XDG/network/Bluetooth/storage probes, OCR pipeline, wallpaper thumbnailing, and Material 3 palette/template tooling. See [`rust/README.md`](rust/README.md) and [`rust/docs/ARCHITECTURE.md`](rust/docs/ARCHITECTURE.md).
- `lucid/` — Shell helper scripts, themes, Zen browser tweaks, and custom QML patcher (`lucid/custom/apply.py`).
- `quickshell/` — Lucid Shell QML modules, shaders, icons, translations, and assets.

## Privacy & Excluded Files

This repository is a sanitized public source snapshot. The following local files are intentionally excluded (and listed in `.gitignore`):

- Personal preferences and location/weather settings (`prefs.json`, `wallpaper.json`, etc.)
- Runtime UI state (`state.json`, `usage.json`, `pinned.json`, `widgets.json`, `config.json`, etc.)
- Local backups (`backups/`, `*.bak`), build artifacts (`target/`), Python bytecode (`__pycache__/`), editor settings (`.vscode/`), and test replay staging data (`staging/`)
- Unrelated local utility `apps/clangd-mcp-rs`

## Build & Install (`lucid-rs`)

```bash
cd rust
make check    # cargo fmt --all -- --check, clippy -D warnings, cargo test --workspace
make build    # release-fast build
make install  # install release binary to ~/.local/bin/lucid-rs
```

To use locally, place `lucid/` at `~/.config/lucid` (with `rust/` at `~/.config/lucid/rust` if building in-place) and `quickshell/` at `~/.config/quickshell`.
