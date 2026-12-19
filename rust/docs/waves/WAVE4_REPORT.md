# Lucid Rust Migration — Wave 4 Report

## Step 4.1 — Safe Zero-IPC `LazyLoader` Overlays (`shell.qml`)
Wrapped the 3 safe zero-IPC heavy overlays in [`shell.qml`](../../../quickshell/shell.qml) via `patch_shell` in [`apply.py`](../../../lucid/custom/apply.py), with delayed unload timers (`editUnloadTimer` 800 ms, `updateSheetUnloadTimer` 500 ms, `polkitUnloadTimer` 500 ms) and clean `polkitMod.item` screen binding:
- `EditLayer` (~2,013L across 9 files) -> `LazyLoader { id: editLayerLoader }`
- `UpdateSheet` (~1,274L across 3 files) -> `LazyLoader { id: updateSheetMod }`
- `Auth` (~882L across 3 files) -> `LazyLoader { id: polkitMod }`

Intentionally **not** wrapped in `LazyLoader`:
- `LockStyleWindow` (104L): already lazy-loads `LockStyleEditor` internally (`Loader { active: win.visible }`) and relies on `Connections { onEditorOpenChanged: opening.start() }` and `closing.onFinished: LockStyle.endDraft()`.
- `AodWindow` + `AodFace` (75L + 177L): `Component.onCompleted` cuts `face.k = 1` directly if `Aod.dozing`, bypassing the smooth 1,100 ms `dozeAnim` fade-to-dark.
- `bar` (361 refs + shared IPC), `Lock` (`WlSessionLock` already lazy-instantiates lock surfaces), and IPC overlays (`Moji`, `Keyboard`, `KeybindSheet`, `WhatsNew`, `Session`, `Switcher`, `ShotTextPicker`).

| State (`quickshell`) | PSS | RSS | Anonymous | `[anon/heap]` | `[gpu/shm/memfd]` | `[Qt6 libs/qml]` | `[mesa/gpu/llvm]` |
|---|---:|---:|---:|---:|---:|---:|---:|
| Pre-Wave-4 (`PID 10637`, Vulkan) | 480.10 MB | 587.46 MB | 393.23 MB | 347.2 MB | 47.2 MB | 31.0 MB | 19.5 MB |
| Post-LazyLoader (`PID 20685`, Vulkan) | 475.75 MB | 582.56 MB | 387.59 MB | 343.9 MB | 44.7 MB | 31.7 MB | 20.2 MB |
| Restored Vulkan (`PID 22225`) | **472.69 MB** | **579.07 MB** | **385.22 MB** | — | — | — | — |

## Step 4.2 — Reversible RHI A/B Measurement (`QSG_RHI_BACKEND=opengl` vs `vulkan` on AMD `0x1002`)
Measured a detached single `quickshell` instance running under `QSG_RHI_BACKEND=opengl LUCID_RHI_BACKEND=opengl` (`PID 21330`, `qs ipc show` rc=0, 0 QML/EGL errors) and immediately restored the user's Vulkan session via `apply.py --reload`:

| RHI Backend | PSS | RSS | Anonymous | `[anon/heap]` | `[gpu/shm/memfd]` | `[mesa/gpu/llvm]` |
|---|---:|---:|---:|---:|---:|---:|
| **Vulkan (`LUCID_RHI_BACKEND=vulkan`)** | **475.75 MB** | **582.56 MB** | **387.59 MB** | **343.9 MB** | 44.7 MB | **20.2 MB** |
| **OpenGL (`QSG_RHI_BACKEND=opengl`)** | 570.84 MB | 700.60 MB | 468.52 MB | 424.5 MB | 35.4 MB | 44.2 MB |
| **Delta (`opengl - vulkan`)** | **+95.09 MB** | **+118.04 MB** | **+80.93 MB** | **+80.6 MB** | −9.3 MB | **+24.0 MB** |

**Conclusion:** On AMD Mesa (`RADV` / `ACO` vs `radeonsi` OpenGL + LLVM/GL heap), Vulkan uses **~95 MB less PSS** than OpenGL. [`hypr-user.lua`](~/.config/hypr/hypr-user.lua#L22) (`hl.env("LUCID_RHI_BACKEND", "vulkan")`) was intentionally kept **unchanged**.
