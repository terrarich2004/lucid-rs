# Lucid Rust Migration — Wave 1 Report

## Backup & Safety
- Full verified snapshot: `~/.local/share/lucid-rust-backup-20261211-085323` (`lucid-rust-backup-latest`)
- Restore script (`restore.sh --dry-run` verified): moves modified dirs aside and restores `~/.config/quickshell`, `~/.config/lucid`, `~/.config/hypr`, `~/.local/state/lucid`, removing `~/.local/bin/lucid-rs`.
- All QML integrations live exclusively in `~/.config/lucid/custom/apply.py` with `LUCID_USE_PYTHON=1` and automatic runtime fallback (`rustFallback`) to original Python/shell helpers.
- All Rust daemons arm `PR_SET_PDEATHSIG(SIGTERM)` at startup via `lucid_common::die_with_parent()`.

## `rust-anything` Verification Summary
- `staging/netinfo/rust/netinfo-pure-rs`: `rust-anything gate` **PASSED** (196/196 coverage 100%, 2188/2188 recorded, 243 fresh + 518 perturbed held-out).
- `staging/netinfo` CLI `rust-anything app replay`: **3/3 passed** (default, `--conn`, `--secret`).
- `staging/bt-helpers/rust/bt-helpers-rs`: `rust-anything gate` **PASSED** (49/50 lines 98%, 1435/1435 recorded, 227 fresh + 311 perturbed held-out; caught an `i64` overflow edge case in `format_progress_line` and fixed with `i128`).
- `staging/osd-helpers/rust/osd-helpers-rs`: `rust-anything gate` **PASSED** (35/36 lines 97%, 209/209 recorded, 34 fresh held-out).
- Workspace checks (`cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` — 5 tests): **ALL PASSED**.

## Before vs After (Measured)

| Component / Metric | Baseline (Python / bash) | Wave 1 (`lucid-rs`) | Delta |
|---|---:|---:|---|
| `bt-agent` memory (PSS / RSS) | 18.5 MB / 34.8 MB | **1.2 MB / 4.4 MB** | **−17.3 MB PSS (−93.5%)** |
| `bt-receive` memory (PSS / RSS) | 20.1 MB / 36.7 MB | **1.3 MB / 4.5 MB** | **−18.8 MB PSS (−93.5%)** |
| `watch-camera` (replaces `inotifywait`) | 0.4 MB / 2.6 MB (+ 1 leaked orphan) | **0.6 MB / 3.2 MB** (+ `/dev` hotplug + PDEATHSIG) | 0 orphans |
| `netinfo` median latency (7 runs) | 86.78 ms | **7.44 ms** (0 `nmcli` spawns) | **11.7× faster** |
| Leaked `PPID=1` monitor orphans | **8 processes** | **0 processes** | **−8 orphans** |
| Running `quickshell` instances | 1 (+ crash-reload hazard fixed in `apply.py`) | **1** (`PID 966`, 465.8 MB PSS) | Clean single instance |

## Binary
- `~/.local/bin/lucid-rs`: 2.7 MB (`release` LTO thin, stripped, `panic = "abort"`).
