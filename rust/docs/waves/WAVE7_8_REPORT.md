# Lucid Rust Migration — Wave 7 & 8 Report

## Wave 7 — `ShotTextPicker` IPC-Split `LazyLoader`
- Split user-custom [`ShotTextPicker.qml`](../../../lucid/custom/lucidshot/ShotTextPicker.qml) into:
  - [`ShotTextPicker.qml`](../../../lucid/custom/lucidshot/ShotTextPicker.qml): lightweight `Scope` keeping `IpcHandler { target: "shottext" }`, `open`, `engine`, `notify(...)`, `openFromFrame`, `openFromFile`, `openFromResult`, `close()`, `pendingOp` queue, and a `600 ms` `unloadTimer` around `LazyLoader { id: panelLoader; active: false }`.
  - [`ShotTextPickerPanel.qml`](../../../lucid/custom/lucidshot/ShotTextPickerPanel.qml): full 1,126-line OCR `PanelWindow`, deferred until OCR text selection is opened and automatically unloaded 600 ms after close.
- Registered `lucidshot/ShotTextPickerPanel.qml` in `CUSTOM_FILES` inside [`apply.py`](../../../lucid/custom/apply.py).
- **Intentionally skipped:** upstream `Keyboard.qml` and `WhatsNew.qml`, whose `PanelWindow` roots live inside [`shell.qml`](../../../quickshell/shell.qml) `Instantiator` (`screen` bindings, `mask`/`BackgroundEffect`/`Updates` coupling) and belong upstream.

## Wave 8 — Native D-Bus Event Watchers (`net-watch`, `logind-watch`)
- **`lucid-rs net-watch`** ([`watch.rs`](../../crates/lucid-netinfo/src/watch.rs)):
  - Single-threaded Tokio + `zbus 6.6` system D-Bus signal stream for `org.freedesktop.NetworkManager` + `NameOwnerChanged` (filtering `AccessPoint.PropertiesChanged` RSSI noise), replacing `/usr/bin/nmcli monitor` inside [`Net.qml`](../../../quickshell/Net.qml) via incremental `patch_net` in [`apply.py`](../../../lucid/custom/apply.py).
  - Arms `PR_SET_PDEATHSIG(SIGTERM)` via `lucid_common::die_with_parent()` and falls back to `nmcli monitor` on error or `LUCID_USE_PYTHON=1`.
- **`lucid-rs logind-watch`** ([`logind.rs`](../../crates/lucid-osd/src/logind.rs)):
  - Resolves current logind session path via D-Bus (`org.freedesktop.login1`) and streams `Lock`/`Unlock` signals directly without spawning `sh -c`, two `busctl` calls, or `gdbus monitor`, replacing `logindWatch` in [`Lockscreen.qml`](../../../quickshell/Lockscreen.qml) via `patch_lockscreen`.
  - Preserves exit `3` semantics (no active session) and automatic fallback on startup error / `LUCID_USE_PYTHON=1`.

## Live Shell & Daemon Measurements
- Single `quickshell` instance (`PID 36882`, Vulkan RHI): **475.85 MB PSS / 585.10 MB RSS** (post-startup, 0 QML errors in `qs log`, `shottext` IPC registered, 0 `PPID=1` orphans).
- Total live tree (**11 processes** including Qt UI, Rust daemons, and remaining OS monitors): **485.51 MB PSS / 638.14 MB RSS**.
- Individual daemon footprints (`smaps_rollup`):
  - `lucid-rs logind-watch`: **0.98 MB PSS / 4.91 MB RSS** (`0.33 MB Anon`) — eliminates `sh` + `2× busctl` + `gdbus monitor`.
  - `lucid-rs net-watch`: **1.16 MB PSS / 5.09 MB RSS** (`0.38 MB Anon`) — down from `2.8 MB PSS / 12.5 MB RSS` (`nmcli monitor` baseline, `3.75 MB PSS` pre-Wave-8).
  - `lucid-rs bt-agent`: **1.26 MB PSS / 5.46 MB RSS** (down from `18.5 MB PSS / 34.8 MB RSS` Python).
  - `lucid-rs bt-receive`: **1.24 MB PSS / 5.42 MB RSS** (down from `20.1 MB PSS / 36.7 MB RSS` Python).
  - `lucid-rs watch-camera`: **0.88 MB PSS / 4.31 MB RSS** (replaces `inotifywait` + adds `/dev` hotplug + `PDEATHSIG`).
- `~/.local/bin/lucid-rs`: release LTO binary, **8,089 KB**.
- `apply.py --check`: `All 34 files already patched cleanly.`
