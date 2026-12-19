# Lucid Rust Migration — Waves 17–21 Report

## Scope & Ported Components

Waves 17–21 ported the remaining high-ROI non-Rust helpers in Lucid Shell and the Node.js `clangd-mcp-server` into native Rust inside `~/.config/lucid/rust`, keeping all original Python/Node scripts untouched on disk as fallbacks (`LUCID_USE_PYTHON=1`).

1. **Standalone MCP + CLI Server (`apps/clangd-mcp-rs`)**
   - Binary: [`~/.local/bin/clangd-mcp-rs`](~/.local/bin/clangd-mcp-rs) (`1,122,048` bytes), symlinked at `~/.local/bin/clangd-mcp-server -> ~/.local/bin/clangd-mcp-rs`.
   - Implements all 12 MCP tools (`find_definition`, `find_references`, `get_hover`, `workspace_symbol_search`, `find_implementations`, `get_document_symbols`, `get_diagnostics`, `get_call_hierarchy`, `get_type_hierarchy`, `find_declaration`, `get_context`, `get_status`), `cli <subcmd>` one-shot mode, Content-Length JSON-RPC `clangd` LSP client, file tracker, and crash-restart watchdog (`v0.1.2`).
2. **14 New Subcommands in [`apps/lucid-rs/src/main.rs`](../../apps/lucid-rs/src/main.rs)** (bringing `lucid-rs` to **65 subcommands**: 64 public + 1 hidden worker)
   - [`lucid_xdg::pickfile`](../../crates/lucid-xdg/src/pickfile.rs): `pickfile` (XDG Portal / `zenity` / `kdialog` file & directory picker).
   - [`lucid_xdg::nautilus`](../../crates/lucid-xdg/src/nautilus.rs): `nautilus-defaults` + systemd unit [`nautilus-defaults.service`](~/.config/systemd/user/nautilus-defaults.service).
   - [`lucid_media::wall`](../../crates/lucid-media/src/wall.rs): `desktop-luma` (5,184-cell cropped CIE L* wallpaper luminance grid).
   - [`lucid_xdg::calfeeds`](../../crates/lucid-xdg/src/calfeeds.rs): `calfeeds` (iCalendar fetch/expand/recurrence cache).
   - [`lucid_xdg::github`](../../crates/lucid-xdg/src/github.rs): `github-contributions` (HTTPS contribution calendar fetch + stale-cache fallback).
   - [`lucid_palette`](../../crates/lucid-palette/src/lib.rs): `palette-edit`, `scheme-gallery`, `add-theme`, `cosmic-theme` (`themes.rs`, `palette_edit.rs`, `scheme_gallery.rs`, `add_theme.rs`, `cosmic_theme.rs`).
   - [`lucid_xdg::templates`](../../crates/lucid-xdg/src/templates.rs): `templates` (`list|set|add|remove|try`, preserving `config.toml.lucid-backup` and `setup-zen.sh`).
   - [`lucid_xdg::startup`](../../crates/lucid-xdg/src/startup.rs): `startuptool` (`list|set|config|take`).
   - [`lucid_xdg::envtool`](../../crates/lucid-xdg/src/envtool.rs): `envtool-apply` (cursor/icon/GTK2-4/gsettings/qt5ct/qt6ct/Hyprland `env.lua` + `flock` cursor guard).
   - [`lucid_xdg::users`](../../crates/lucid-xdg/src/users.rs): `usertool` (`probe|faces|history|history-clear|set|create|delete`).
   - [`lucid_watch::kdeconnect`](../../crates/lucid-watch/src/kdeconnect.rs): `kdeconnect-bridge` (async D-Bus JSONL daemon).
   - Shared helpers extracted into [`lucid_core`](../../crates/lucid-core/src/lib.rs) (`percent_decode`, `file_uri_to_path`, `atomic_write_text`, `strip_ansi`, `explain_matugen_error`).

## Build, Install & Live Wiring

- **PGO Release Build**: `make -C ~/.config/lucid/rust pgo-build` built [`~/.local/bin/lucid-rs`](~/.local/bin/lucid-rs) (`7,557,192` bytes, stripped, `target-cpu=native`, fat LTO, `mold`, atomic `.new && mv -f` install).
- **QML & Matugen Patching**: [`~/.config/lucid/custom/apply.py`](../../../lucid/custom/apply.py) updated across all 16 target QML files + `~/.config/matugen/config.toml` (`cosmic-theme` hook), each honoring `LUCID_USE_PYTHON=1` and automatic Python fallback on non-cancel error.
- **Verification of live wiring**:
  - `python3 ~/.config/lucid/custom/apply.py --check` -> `All 62 files already patched cleanly.` (`exit 0`).
  - `systemctl --user status nautilus-defaults.service` -> `Main PID: 266421 (code=exited, status=0/SUCCESS)`, `Mem peak: 2M`, `CPU: 6ms` (triggered by `nautilus-defaults.path`).
  - Live `quickshell` (`PID 300985`) running with 12 live `lucid-rs` watcher processes.

## Verification

### 1. Workspace Check (`make check`)
- `cargo fmt --all -- --check`: **passed**
- `cargo clippy --workspace --all-targets -- -D warnings`: **passed**
- `cargo test --workspace`: **69/69 unit tests passed** (0 failed, 0 ignored; 0 doc-tests):
  - `clangd-mcp-rs`: 9
  - `lucid-bt`: 3
  - `lucid-core`: 4
  - `lucid-media`: 7
  - `lucid-net`: 1
  - `lucid-ocr`: 4
  - `lucid-palette`: 6
  - `lucid-rs`: 1
  - `lucid-storage`: 4
  - `lucid-sys`: 1
  - `lucid-watch`: 11
  - `lucid-xdg`: 18

### 2. Smoke Checks (Release Binaries)
- **`clangd-mcp-server` stdio MCP**: `initialize` (`2024-11-05`), `notifications/initialized`, `tools/list` -> `rc=0`, returned `serverInfo` `v0.1.2` and all 12 tools. (Note: `clangd` is not installed in `PATH` on this host, so `clangd-mcp-server cli status` without `CLANGD_PATH` exits `1` with `Failed to spawn clangd: No such file or directory (os error 2)`.)
- **`kdeconnect-bridge`**: vs `kdeconnect-bridge.py` with 0.8s session-bus settle before stdin EOF -> both exited `0` with empty stderr and identical JSON state (`{"t":"state","running":false,"devices":[],"selfId":"","selfName":"","backends":[],"requests":[]}`).

### 3. `rust-anything app replay` (Installed Release Binaries)

| Suite | Passed / Total | Notes |
|---|---:|---|
| `clangd-mcp` | 18 / 18 | Mock `clangd` CLI subcommands |
| `clangd-mcp-status` | 1 / 1 | `cli status` |
| `pickfile` | 6 / 6 | Portal error, `zenity`, `kdialog`, bad flags |
| `nautilus` | 5 / 5 | `--check` and isolated INI updates |
| `desktop-luma` | 1 / 3 | Strict JSON diff: `missing_wall` passes; `wall-1080p` (`3399/5184` exact, `mean_diff=0.372`, `max_diff=4`) & `wall-ultrawide` (`3208/5184` exact, `mean_diff=0.433`, `max_diff=4`) differ only by GdkPixbuf vs `fast_image_resize` bilinear rounding |
| `calfeeds` | 7 / 7 | `--test`, recurrence, `file://`, HTTP error handling |
| `github-contributions` | 5 / 5 | Validation, error codes, stale cache fallback |
| `palette-edit` | 10 / 10 | `build`, `save`, `export`, invalid hex/mode/role |
| `cosmic-theme` | 3 / 3 | RON theme file emission (dark/light/no-args) |
| `scheme-gallery` | 3 / 3 | `status` and error cases |
| `add-theme` | 7 / 7 | `--list`, Base16/Lucid/Harvest/variant imports, error paths |
| `templates` | 12 / 12 | `list`, `set`, `add`, `remove`, live `matugen` `try` |
| `startuptool` | 9 / 9 | `list`, `config`, `set`, `take` |
| `envtool` | 0 / 4 | Recorded `.toml` fixtures in `staging/ra-verify/envtool` mistakenly targeted `bin.name = "usertool"` instead of `envtool.py apply`. **Direct head-to-head parity test of `envtool.py apply` vs `lucid-rs envtool-apply` across all 4 `inputs.jsonl` cases passed 4/4** (exit codes, JSON stdout, and generated config files identical). |
| `usertool` | 9 / 9 | **Strictly non-mutating scope only** (`probe`, `faces`, `history`, `history-clear`, validation errors; `set`/`create`/`delete` not run against real OS accounts) |
| **Total (`staging/ra-verify`)** | **96 / 102** | 13/15 suites at 100%; remaining 2 explained above |

## Benchmarks (`hyperfine 2.0.0`, `--shell=none --warmup 3 --runs 10`)

Measured against installed release binaries in isolated temp directories (so host configs were untouched):

| Benchmark | Original Mean ± σ | Rust Mean ± σ | Speedup | Orig Peak RSS | Rust Peak RSS |
|---|---:|---:|---:|---:|---:|
| `usertool faces` | 138.27 ± 9.32 ms | 1.81 ± 0.38 ms | **76.6×** | 34.34 MiB | 4.57 MiB |
| `nautilus-defaults --check` | 49.99 ± 0.76 ms | 1.51 ± 0.25 ms | **33.2×** | 17.18 MiB | 4.83 MiB |
| `scheme-gallery status` | 52.31 ± 0.86 ms | 1.57 ± 0.35 ms | **33.2×** | 21.54 MiB | 4.74 MiB |
| `templates list` | 58.78 ± 1.73 ms | 1.82 ± 0.32 ms | **32.3×** | 22.97 MiB | 5.11 MiB |
| `calfeeds (file .ics)` | 78.96 ± 0.81 ms | 2.45 ± 0.49 ms | **32.2×** | 25.80 MiB | 5.46 MiB |
| `usertool probe` | 140.20 ± 1.88 ms | 4.54 ± 0.42 ms | **30.8×** | 35.69 MiB | 6.70 MiB |
| `calfeeds --test` | 110.32 ± 0.93 ms | 3.91 ± 0.49 ms | **28.2×** | 26.92 MiB | 5.42 MiB |
| `add-theme --list` | 50.14 ± 1.25 ms | 1.78 ± 0.35 ms | **28.2×** | 17.47 MiB | 5.48 MiB |
| `palette-edit build dark` | 20.64 ± 0.98 ms | 1.60 ± 0.40 ms | **12.9×** | 12.12 MiB | 5.08 MiB |
| `cosmic-theme` | 26.54 ± 1.04 ms | 2.56 ± 0.40 ms | **10.4×** | 12.62 MiB | 5.51 MiB |
| `startuptool list` | 35.29 ± 0.66 ms | 3.39 ± 0.49 ms | **10.4×** | 14.86 MiB | 5.30 MiB |
| `desktop-luma (1920x1080)` | 230.31 ± 2.49 ms | 24.55 ± 0.68 ms | **9.4×** | 48.69 MiB | 11.73 MiB |
| `pickfile (zenity)` | 117.45 ± 2.62 ms | 12.79 ± 0.64 ms | **9.2×** | 31.62 MiB | 9.42 MiB |
| `startuptool config` | 38.56 ± 1.27 ms | 5.15 ± 0.74 ms | **7.5×** | 14.79 MiB | 5.16 MiB |
| `clangd-mcp cli status` (with `mock_clangd.py`) | 2779.87 ± 4.93 ms | 630.32 ± 0.94 ms | **4.4×** | 69.51 MiB | 11.61 MiB |
| `envtool-apply` | 145.73 ± 8.55 ms | 77.61 ± 5.57 ms | **1.9×** | 19.90 MiB | 7.81 MiB |
| `github-contributions (cached)` *(stale mtime -> live HTTPS)* | 1234.35 ± 1510.85 ms | 1203.86 ± 1536.54 ms | **1.0×** | 26.56 MiB | 15.24 MiB |

Honest context:
- Where work is pure local parsing/GTK/image startup, Rust eliminates Python/Node interpreter and library init (`7.5×`–`76.6×` faster, ~3×–7.5× lower peak RSS).
- `envtool-apply` is `1.9×` because external `gsettings`/subprocess calls dominate wall time.
- `github-contributions (cached)` expired the fixture cache TTL and performed live HTTPS fetches against `github.com`, so wall time was network-bound (`~1.2 s` each, large variance); peak RSS still dropped from `26.56 MiB` to `15.24 MiB`.
- `clangd-mcp cli status` ran against Python `mock_clangd.py` (without `clangd` installed on host); real-world `clangd` query latency is bounded by `clangd` itself once warmed up, while the MCP bridge startup/RSS is sharply lower.

## Live Memory (`/proc/<pid>/smaps_rollup`)

- **MCP server**:
  - Live Node.js `clangd-mcp-server` session (`PID 227550`, long-lived IDE session): `Rss=45,708 kB`, `Pss=35,535 kB`, `Private_Dirty=3,812 kB`, `Private_Clean=29,944 kB`, `SwapPss=17,340 kB`.
  - Fresh Rust `clangd-mcp-rs` (`PID 310650`, measured via stdio right after `initialize` + `tools/list`, without a live `clangd` backend): `Rss=3,408 kB`, `Pss=1,337 kB` (**~26.6× smaller PSS**), `Private_Dirty=396 kB`, `Private_Clean=920 kB`, `SwapPss=0 kB`.
- **Live shell & watchers**:
  - `quickshell` (`PID 300985`): `Rss=409,008 kB`, `Pss=297,240 kB`, `Private_Dirty=253,720 kB`, `Private_Clean=20,568 kB`, `SwapPss=0 kB`.
  - All **12** live `lucid-rs` watchers (`logind-watch`, `bt-watch`, `icon-theme-watch`, `audio-watch`, `watch-camera`, `usb-watch`, `app-watch`, `net-watch`, `bt-agent`, `bt-receive`, `clip-watch`, `wall-watch`): **combined `Rss=67,364 kB`, combined `Pss=10,632 kB`** (individual PSS `599–1,617 kB`, private dirty `376–840 kB`).

## Intentionally Skipped Components

- `lucidupdate/updater.py` — interactive PTY / `termios` / `sudo` self-upgrader; risk of breaking OS updates with zero CPU/latency payoff.
- `/usr/bin/wsdd` — root-owned system daemon; out of user-space shell scope and minimal footprint/ROI.
- `cursortheme.py` Cairo rendering — tight coupling to `pycairo`/`rsvg`/X11 cursor bitmap APIs; only probe helpers belong in `lucid-rs`.
- `lumend.py`, `lensd.py`, `printd.py`, `testpage.py` — heavy stateful/C++/external-service daemons or print helpers (`lumend`/`lensd` already call Rust `lens-thumbs` / `ocr` helpers; full daemon rewrite is out of safe scope).
- Shell wrappers, `paccache`, `mkinitcpio`, `zram-idle-recompress` — OS/packaging hooks where process latency is completely bounded by `pacman`, compression, or kernel I/O.
- `de-build`, `de-shader` — build/shader orchestrators strictly bottlenecked by `clang++`, `mold`, `dxc`, and `spirv-val`.
- `custom/apply.py` — idempotent QML patcher run occasionally by hand/updates; Python clarity is preferable to compiling patch strings.
- Arch Linux system services — distro-managed units outside safe custom userland scope.
