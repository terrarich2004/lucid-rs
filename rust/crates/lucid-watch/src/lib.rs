//! Event watchers and audio snapshot helpers for Lucid (`audio-*`, `logind-watch`, `net-watch`, `wall-watch`, `usb-watch`, `icon-theme-watch`, `watch-camera`, `kbd-backlight-watch`, `pinned-windows`).

pub mod audio;
pub mod camera;
pub mod clip_watch;
pub mod icontheme;
pub mod kbd;
pub mod kdeconnect;
pub mod logind;
pub mod net_watch;
pub mod pinned;
pub mod usb;
pub mod wall_watch;

pub use audio::{run_audio_snapshot, run_audio_watch};
pub use camera::{run_camera_holders, run_watch_camera};
pub use clip_watch::run_clip_watch;
pub use icontheme::run_icon_theme_watch;
pub use kbd::run_kbd_backlight_watch;
pub use kdeconnect::run_kdeconnect_bridge;
pub use logind::run_logind_watch;
pub use net_watch::run_net_watch;
pub use pinned::run_pinned_windows;
pub use usb::run_usb_watch;
pub use wall_watch::run_wall_watch;
