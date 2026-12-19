//! Unified multi-call helper binary for Lucid Shell.

use std::fmt::Write as _;

const VERSION: &str = env!("CARGO_PKG_VERSION");

const TOP_HELP: &str = "\
Native Rust helpers for Lucid Shell

Usage: lucid-rs <COMMAND> [ARGS...]

Commands:
  bt-agent              BlueZ default pairing agent (DisplayYesNo)
  bt-receive            BlueZ OBEX push file receiver agent
  netinfo               NetworkManager state, profile details, and Wi-Fi share QR helper
  pinned-windows        Watch pinned Hyprland window geometry and emit compact JSON lines
  kbd-backlight-watch   Watch sysfs keyboard backlight hardware changes
  watch-camera          Watch `/dev/video*` open/close and `/dev` hotplug events
  storage               Read-only storage inspector (`volumes`, `scan`)
  wallpaper-thumbs      List wallpapers and spawn background SIMD thumbnailer
  wallpaper-mode        Classify wallpaper image as light or dark using cached Rec.709 luma
  app-palette           Apply Theme.qml light-mode surface tinting for app/matugen palettes
  gen-light-palette     Generate `quickshell-light.json` from a theme's `quickshell.json`
  gen-pywal-palette     Convert pywal's 16-color output into a 36-role Lucid M3 palette
  palette-env           Emit POSIX shell variable assignments for all 24 palette roles
  wall-fit              Scale and cache screen-fitted wallpaper copies in parallel
  wall-avg-hex          Compute darkened 6-digit average mood hex for wallpaper transitions
  ocr-prep              Fast native crop + grayscale + 3x SIMD Lanczos3 + PNG output for OCR
  steam-library         Read installed Steam games and play history as JSON
  startuptool-list      List XDG autostart entries and systemd target state as JSON
  templates-list        List Matugen templates and bundled app catalog as JSON
  usertool-probe        Probe AccountsService + NSS human user accounts as JSON
  net-watch             Watch system NetworkManager D-Bus signals
  logind-watch          Watch system logind session Lock/Unlock signals
  usb-watch             Watch udev USB device hotplug events via kernel netlink
  icon-theme-watch      Watch desktop icon-theme changes via Portal/dconf D-Bus
  bt-send               Send files over Bluetooth OBEX object push
  resolve-icons         Resolve XDG icon names across inherited icon themes in parallel
  envtool-probe         Probe installed themes, styles, fonts, and desktop targets as JSON
  envtool-icons         Resolve preview folder icons for installed icon themes in parallel
  cursortheme-probe     Probe `lucid-cursors` theme status and stamp JSON
  cursorshadow-probe    Probe shadowless XCursor rebuild capability across cursor themes
  i18n-list             List shipped and user i18n translation catalogues as JSON
  user-themes-list      List user-imported themes in `~/.config/lucid/themes/*/meta.json` as JSON
  keymap                Compile XKB keymap layouts via `libxkbcommon.so.0` as JSON
  shot-dims             Read image pixel dimensions (`<w> <h>`) without full decode
  shot-cut              Crop, optionally round corners, save PNG, and copy to clipboard
  shot-adopt            Convert grabbed temporary image to fast PNG and copy to clipboard
  shot-live             Capture live window/region/screen via `grim` and copy to clipboard
  audio-watch           Watch PipeWire/PulseAudio events via `libpulse.so.0`
  audio-snapshot        Collect PulseAudio + WirePlumber metadata snapshot in parallel
  ocr-boxes             Full native OCR character/word/line box pipeline
  bt-snapshot           Snapshot BlueZ adapter, OBEX push targets, rfkill, and PipeWire BT cards
  bt-watch              Watch BlueZ D-Bus, `/dev/rfkill`, and PipeWire card events
  app-scan              Scan XDG `.desktop` applications into launcher rows
  app-watch             Watch XDG application directories via inotify
  wall-watch            Watch wallpaper directory and applied wallpaper via inotify
  sys-poll              Single-process `/proc` and `/sys` telemetry sampler
  camera-holders        List process names holding `/dev/video*` file descriptors
  render-templates      Render Matugen templates in parallel
  merge-scheme          Overlay palette hex colors onto a Matugen scheme JSON
  clip-watch            Watch Wayland clipboard changes and feed `cliphist store`
  lens-thumbs           Generate Freedesktop PNG thumbnails for Lucid Lens
  pickfile              Desktop file chooser dialog via XDG Portal / zenity / kdialog
  nautilus-defaults     Enforce Nautilus folder-opening MIME, FileManager1, and portal defaults
  desktop-luma          Compute cropped CIE L* wallpaper brightness grid for DesktopIcons
  calfeeds              Fetch and expand subscribed .ics calendar feeds
  github-contributions  Fetch and parse a GitHub user's contribution calendar
  palette-edit          Edit, save, and export M3 palettes
  scheme-gallery        Download and index tinted-theming schemes
  add-theme             Import a scheme repo, folder, or file as a Lucid theme
  cosmic-theme          Write COSMIC desktop theme RON files from colours.json
  sync-starship         Repaint the active Starship palette table from matugen.json
  templates             Manage Matugen templates in config.toml
  startuptool           Inspect and toggle XDG autostart entries or Hyprland startup lines
  envtool-apply         Apply desktop cursor, icon, GTK, Qt, and Hyprland environment settings
  usertool              Manage user accounts, avatars, faces, and avatar history
  kdeconnect-bridge     Long-lived KDE Connect JSONL D-Bus bridge daemon

Options:
  -h, --help     Print help
  -V, --version  Print version
";

#[derive(Debug, PartialEq, Eq)]
enum StorageCommands {
    Volumes,
    Scan {
        path: String,
        out: String,
        hint: Option<u64>,
    },
}

#[derive(Debug, PartialEq, Eq)]
enum Commands<'a> {
    BtAgent,
    BtReceive,
    Netinfo {
        conn: Option<String>,
        secret: Option<String>,
    },
    PinnedWindows,
    KbdBacklightWatch {
        device_dir: String,
    },
    WatchCamera,
    Storage {
        sub: StorageCommands,
    },
    WallpaperThumbs {
        args: &'a [String],
    },
    WallpaperMode {
        args: &'a [String],
    },
    WallpaperThumbsWorker,
    AppPalette {
        args: &'a [String],
    },
    GenLightPalette {
        args: &'a [String],
    },
    GenPywalPalette {
        args: &'a [String],
    },
    PaletteEnv {
        args: &'a [String],
    },
    WallFit {
        args: &'a [String],
    },
    WallAvgHex {
        args: &'a [String],
    },
    OcrPrep {
        args: &'a [String],
    },
    SteamLibrary,
    StartuptoolList,
    TemplatesList,
    UsertoolProbe,
    NetWatch,
    LogindWatch,
    UsbWatch,
    IconThemeWatch,
    BtSend {
        address: String,
        name: String,
        files: Vec<String>,
    },
    ResolveIcons {
        args: &'a [String],
    },
    EnvtoolProbe,
    EnvtoolIcons {
        args: &'a [String],
    },
    CursorthemeProbe,
    CursorshadowProbe {
        args: &'a [String],
    },
    I18nList {
        args: &'a [String],
    },
    UserThemesList,
    Keymap {
        args: &'a [String],
    },
    ShotDims {
        args: &'a [String],
    },
    ShotCut {
        args: &'a [String],
    },
    ShotAdopt {
        args: &'a [String],
    },
    ShotLive {
        args: &'a [String],
    },
    AudioWatch,
    AudioSnapshot,
    OcrBoxes {
        args: &'a [String],
    },
    BtSnapshot,
    BtWatch,
    AppScan,
    AppWatch,
    WallWatch {
        args: &'a [String],
    },
    SysPoll {
        args: &'a [String],
    },
    CameraHolders,
    RenderTemplates {
        args: &'a [String],
    },
    MergeScheme {
        args: &'a [String],
    },
    ClipWatch,
    LensThumbs {
        args: &'a [String],
    },
    Pickfile {
        args: &'a [String],
    },
    NautilusDefaults {
        args: &'a [String],
    },
    DesktopLuma {
        args: &'a [String],
    },
    Calfeeds {
        args: &'a [String],
    },
    GithubContributions {
        args: &'a [String],
    },
    PaletteEdit {
        args: &'a [String],
    },
    SchemeGallery {
        args: &'a [String],
    },
    AddTheme {
        args: &'a [String],
    },
    CosmicTheme {
        args: &'a [String],
    },
    SyncStarship {
        args: &'a [String],
    },
    Templates {
        args: &'a [String],
    },
    Startuptool {
        args: &'a [String],
    },
    EnvtoolApply {
        args: &'a [String],
    },
    Usertool {
        args: &'a [String],
    },
    KdeconnectBridge,
}

#[derive(Debug, PartialEq, Eq)]
enum ParseOutcome<'a> {
    Command(Commands<'a>),
    Exit {
        code: i32,
        stdout: String,
        stderr: String,
    },
}

fn help_exit(text: impl Into<String>) -> ParseOutcome<'static> {
    ParseOutcome::Exit {
        code: 0,
        stdout: text.into(),
        stderr: String::new(),
    }
}

fn err_exit(msg: impl Into<String>) -> ParseOutcome<'static> {
    let mut stderr = msg.into();
    if !stderr.ends_with('\n') {
        stderr.push('\n');
    }
    ParseOutcome::Exit {
        code: 2,
        stdout: String::new(),
        stderr,
    }
}

fn parse_unit<'a>(cmd_name: &str, rest: &[String], cmd: Commands<'a>) -> ParseOutcome<'a> {
    if rest.len() == 1 && matches!(rest[0].as_str(), "-h" | "--help") {
        return help_exit(format!("Usage: lucid-rs {cmd_name}\n"));
    }
    if let Some(extra) = rest.first() {
        return err_exit(format!(
            "error: unexpected argument '{extra}' for '{cmd_name}'\nUsage: lucid-rs {cmd_name}"
        ));
    }
    ParseOutcome::Command(cmd)
}

fn take_flag_value(
    flag: &str,
    inline: Option<&str>,
    rest: &[String],
    idx: &mut usize,
) -> Result<String, ParseOutcome<'static>> {
    if let Some(val) = inline {
        return Ok(val.to_owned());
    }
    *idx += 1;
    let Some(val) = rest.get(*idx) else {
        return Err(err_exit(format!("error: option '{flag}' requires a value")));
    };
    Ok(val.clone())
}

fn parse_netinfo(rest: &[String]) -> ParseOutcome<'static> {
    const USAGE: &str = "Usage: lucid-rs netinfo [--conn <CONN>] [--secret <SECRET>]\n";
    let mut conn: Option<String> = None;
    let mut secret: Option<String> = None;
    let mut end_of_opts = false;
    let mut i = 0usize;
    while i < rest.len() {
        let arg = rest[i].as_str();
        if !end_of_opts {
            if arg == "--" {
                end_of_opts = true;
                i += 1;
                continue;
            }
            if matches!(arg, "-h" | "--help") {
                return help_exit(USAGE);
            }
            if arg == "--conn" || arg.starts_with("--conn=") {
                let inline = arg.strip_prefix("--conn=");
                match take_flag_value("--conn", inline, rest, &mut i) {
                    Ok(v) => conn = Some(v),
                    Err(e) => return e,
                }
                i += 1;
                continue;
            }
            if arg == "--secret" || arg.starts_with("--secret=") {
                let inline = arg.strip_prefix("--secret=");
                match take_flag_value("--secret", inline, rest, &mut i) {
                    Ok(v) => secret = Some(v),
                    Err(e) => return e,
                }
                i += 1;
                continue;
            }
            if arg.starts_with('-') && arg != "-" {
                return err_exit(format!(
                    "error: unknown option '{arg}' for 'netinfo'\n{USAGE}"
                ));
            }
        }
        return err_exit(format!(
            "error: unexpected argument '{arg}' for 'netinfo'\n{USAGE}"
        ));
    }
    ParseOutcome::Command(Commands::Netinfo { conn, secret })
}

fn parse_kbd_backlight_watch(rest: &[String]) -> ParseOutcome<'static> {
    const USAGE: &str = "Usage: lucid-rs kbd-backlight-watch <DEVICE_DIR>\n";
    let mut pos: Option<String> = None;
    let mut end_of_opts = false;
    for arg in rest {
        if !end_of_opts {
            if arg == "--" {
                end_of_opts = true;
                continue;
            }
            if matches!(arg.as_str(), "-h" | "--help") {
                return help_exit(USAGE);
            }
            if arg.starts_with('-') && arg != "-" {
                return err_exit(format!(
                    "error: unknown option '{arg}' for 'kbd-backlight-watch'\n{USAGE}"
                ));
            }
        }
        if pos.is_some() {
            return err_exit(format!(
                "error: unexpected argument '{arg}' for 'kbd-backlight-watch'\n{USAGE}"
            ));
        }
        pos = Some(arg.clone());
    }
    let Some(device_dir) = pos else {
        return err_exit(format!(
            "error: missing required argument '<DEVICE_DIR>'\n{USAGE}"
        ));
    };
    ParseOutcome::Command(Commands::KbdBacklightWatch { device_dir })
}

fn parse_storage(rest: &[String]) -> ParseOutcome<'static> {
    const USAGE: &str = "Usage: lucid-rs storage <COMMAND>\n\nCommands:\n  volumes  Print mounted volumes and physical drives JSON\n  scan     Scan filesystem tree and write JSON report atomically\n";
    const SCAN_USAGE: &str = "Usage: lucid-rs storage scan <PATH> <OUT> [HINT]\n";

    let Some(first) = rest.first() else {
        return err_exit(format!("error: missing storage subcommand\n{USAGE}"));
    };
    if matches!(first.as_str(), "-h" | "--help") {
        return help_exit(USAGE);
    }
    match first.as_str() {
        "volumes" => {
            let sub_rest = &rest[1..];
            if sub_rest.len() == 1 && matches!(sub_rest[0].as_str(), "-h" | "--help") {
                return help_exit("Usage: lucid-rs storage volumes\n");
            }
            if let Some(extra) = sub_rest.first() {
                return err_exit(format!(
                    "error: unexpected argument '{extra}' for 'storage volumes'"
                ));
            }
            ParseOutcome::Command(Commands::Storage {
                sub: StorageCommands::Volumes,
            })
        }
        "scan" => {
            let mut positionals = Vec::new();
            let mut end_of_opts = false;
            for arg in &rest[1..] {
                if !end_of_opts {
                    if arg == "--" {
                        end_of_opts = true;
                        continue;
                    }
                    if matches!(arg.as_str(), "-h" | "--help") {
                        return help_exit(SCAN_USAGE);
                    }
                    if arg.starts_with('-') && arg != "-" {
                        return err_exit(format!(
                            "error: unknown option '{arg}' for 'storage scan'\n{SCAN_USAGE}"
                        ));
                    }
                }
                positionals.push(arg.clone());
            }
            if positionals.len() < 2 || positionals.len() > 3 {
                return err_exit(format!("error: expected <PATH> <OUT> [HINT]\n{SCAN_USAGE}"));
            }
            let path = positionals.remove(0);
            let out = positionals.remove(0);
            let hint = if let Some(h) = positionals.into_iter().next() {
                match h.parse::<u64>() {
                    Ok(v) => Some(v),
                    Err(_) => {
                        return err_exit(format!(
                            "error: invalid value '{h}' for '[HINT]': expected unsigned integer\n{SCAN_USAGE}"
                        ));
                    }
                }
            } else {
                None
            };
            ParseOutcome::Command(Commands::Storage {
                sub: StorageCommands::Scan { path, out, hint },
            })
        }
        other => err_exit(format!("error: unrecognized subcommand '{other}'\n{USAGE}")),
    }
}

fn parse_bt_send(rest: &[String]) -> ParseOutcome<'static> {
    const USAGE: &str =
        "Usage: lucid-rs bt-send --address <ADDRESS> [--name <NAME>] [--] [FILES...]\n";
    let mut address: Option<String> = None;
    let mut name = String::new();
    let mut files = Vec::new();
    let mut end_of_opts = false;
    let mut i = 0usize;
    while i < rest.len() {
        let arg = rest[i].as_str();
        if !end_of_opts {
            if arg == "--" {
                end_of_opts = true;
                i += 1;
                continue;
            }
            if matches!(arg, "-h" | "--help") {
                return help_exit(USAGE);
            }
            if arg == "--address" || arg.starts_with("--address=") {
                let inline = arg.strip_prefix("--address=");
                match take_flag_value("--address", inline, rest, &mut i) {
                    Ok(v) => address = Some(v),
                    Err(e) => return e,
                }
                i += 1;
                continue;
            }
            if arg == "--name" || arg.starts_with("--name=") {
                let inline = arg.strip_prefix("--name=");
                match take_flag_value("--name", inline, rest, &mut i) {
                    Ok(v) => name = v,
                    Err(e) => return e,
                }
                i += 1;
                continue;
            }
            if arg.starts_with('-') && arg != "-" {
                return err_exit(format!(
                    "error: unknown option '{arg}' for 'bt-send'\n{USAGE}"
                ));
            }
        }
        files.push(rest[i].clone());
        i += 1;
    }
    let Some(address) = address else {
        return err_exit(format!(
            "error: missing required option '--address'\n{USAGE}"
        ));
    };
    ParseOutcome::Command(Commands::BtSend {
        address,
        name,
        files,
    })
}

fn parse_argv<'a>(argv: &'a [String]) -> ParseOutcome<'a> {
    let Some(sub) = argv.get(1) else {
        return err_exit(TOP_HELP);
    };
    let rest = &argv[2..];
    match sub.as_str() {
        "-h" | "--help" | "help" => help_exit(TOP_HELP),
        "-V" | "--version" => help_exit(format!("lucid-rs {VERSION}\n")),
        "bt-agent" => parse_unit("bt-agent", rest, Commands::BtAgent),
        "bt-receive" => parse_unit("bt-receive", rest, Commands::BtReceive),
        "netinfo" => parse_netinfo(rest),
        "pinned-windows" => parse_unit("pinned-windows", rest, Commands::PinnedWindows),
        "kbd-backlight-watch" => parse_kbd_backlight_watch(rest),
        "watch-camera" => parse_unit("watch-camera", rest, Commands::WatchCamera),
        "storage" => parse_storage(rest),
        "wallpaper-thumbs" => ParseOutcome::Command(Commands::WallpaperThumbs { args: rest }),
        "wallpaper-mode" => ParseOutcome::Command(Commands::WallpaperMode { args: rest }),
        "wallpaper-thumbs-worker" => parse_unit(
            "wallpaper-thumbs-worker",
            rest,
            Commands::WallpaperThumbsWorker,
        ),
        "app-palette" => ParseOutcome::Command(Commands::AppPalette { args: rest }),
        "gen-light-palette" => ParseOutcome::Command(Commands::GenLightPalette { args: rest }),
        "gen-pywal-palette" => ParseOutcome::Command(Commands::GenPywalPalette { args: rest }),
        "palette-env" => ParseOutcome::Command(Commands::PaletteEnv { args: rest }),
        "wall-fit" => ParseOutcome::Command(Commands::WallFit { args: rest }),
        "wall-avg-hex" => ParseOutcome::Command(Commands::WallAvgHex { args: rest }),
        "ocr-prep" => ParseOutcome::Command(Commands::OcrPrep { args: rest }),
        "steam-library" => parse_unit("steam-library", rest, Commands::SteamLibrary),
        "startuptool-list" => parse_unit("startuptool-list", rest, Commands::StartuptoolList),
        "templates-list" => parse_unit("templates-list", rest, Commands::TemplatesList),
        "usertool-probe" => parse_unit("usertool-probe", rest, Commands::UsertoolProbe),
        "net-watch" => parse_unit("net-watch", rest, Commands::NetWatch),
        "logind-watch" => parse_unit("logind-watch", rest, Commands::LogindWatch),
        "usb-watch" => parse_unit("usb-watch", rest, Commands::UsbWatch),
        "icon-theme-watch" => parse_unit("icon-theme-watch", rest, Commands::IconThemeWatch),
        "bt-send" => parse_bt_send(rest),
        "resolve-icons" => ParseOutcome::Command(Commands::ResolveIcons { args: rest }),
        "envtool-probe" => parse_unit("envtool-probe", rest, Commands::EnvtoolProbe),
        "envtool-icons" => ParseOutcome::Command(Commands::EnvtoolIcons { args: rest }),
        "cursortheme-probe" => parse_unit("cursortheme-probe", rest, Commands::CursorthemeProbe),
        "cursorshadow-probe" => ParseOutcome::Command(Commands::CursorshadowProbe { args: rest }),
        "i18n-list" => ParseOutcome::Command(Commands::I18nList { args: rest }),
        "user-themes-list" => parse_unit("user-themes-list", rest, Commands::UserThemesList),
        "keymap" => ParseOutcome::Command(Commands::Keymap { args: rest }),
        "shot-dims" => ParseOutcome::Command(Commands::ShotDims { args: rest }),
        "shot-cut" => ParseOutcome::Command(Commands::ShotCut { args: rest }),
        "shot-adopt" => ParseOutcome::Command(Commands::ShotAdopt { args: rest }),
        "shot-live" => ParseOutcome::Command(Commands::ShotLive { args: rest }),
        "audio-watch" => parse_unit("audio-watch", rest, Commands::AudioWatch),
        "audio-snapshot" => parse_unit("audio-snapshot", rest, Commands::AudioSnapshot),
        "ocr-boxes" => ParseOutcome::Command(Commands::OcrBoxes { args: rest }),
        "bt-snapshot" => parse_unit("bt-snapshot", rest, Commands::BtSnapshot),
        "bt-watch" => parse_unit("bt-watch", rest, Commands::BtWatch),
        "app-scan" => parse_unit("app-scan", rest, Commands::AppScan),
        "app-watch" => parse_unit("app-watch", rest, Commands::AppWatch),
        "wall-watch" => ParseOutcome::Command(Commands::WallWatch { args: rest }),
        "sys-poll" => ParseOutcome::Command(Commands::SysPoll { args: rest }),
        "camera-holders" => parse_unit("camera-holders", rest, Commands::CameraHolders),
        "render-templates" => ParseOutcome::Command(Commands::RenderTemplates { args: rest }),
        "merge-scheme" => ParseOutcome::Command(Commands::MergeScheme { args: rest }),
        "clip-watch" => parse_unit("clip-watch", rest, Commands::ClipWatch),
        "lens-thumbs" => ParseOutcome::Command(Commands::LensThumbs { args: rest }),
        "pickfile" => ParseOutcome::Command(Commands::Pickfile { args: rest }),
        "nautilus-defaults" => ParseOutcome::Command(Commands::NautilusDefaults { args: rest }),
        "desktop-luma" => ParseOutcome::Command(Commands::DesktopLuma { args: rest }),
        "calfeeds" => ParseOutcome::Command(Commands::Calfeeds { args: rest }),
        "github-contributions" => {
            ParseOutcome::Command(Commands::GithubContributions { args: rest })
        }
        "palette-edit" => ParseOutcome::Command(Commands::PaletteEdit { args: rest }),
        "scheme-gallery" => ParseOutcome::Command(Commands::SchemeGallery { args: rest }),
        "add-theme" => ParseOutcome::Command(Commands::AddTheme { args: rest }),
        "cosmic-theme" => ParseOutcome::Command(Commands::CosmicTheme { args: rest }),
        "sync-starship" => ParseOutcome::Command(Commands::SyncStarship { args: rest }),
        "templates" => ParseOutcome::Command(Commands::Templates { args: rest }),
        "startuptool" => ParseOutcome::Command(Commands::Startuptool { args: rest }),
        "envtool-apply" => ParseOutcome::Command(Commands::EnvtoolApply { args: rest }),
        "usertool" => ParseOutcome::Command(Commands::Usertool { args: rest }),
        "kdeconnect-bridge" => parse_unit("kdeconnect-bridge", rest, Commands::KdeconnectBridge),
        other => {
            let mut msg = String::new();
            let _ = writeln!(msg, "error: unrecognized subcommand '{other}'");
            let _ = write!(
                msg,
                "Usage: lucid-rs <COMMAND> [ARGS...]\nTry 'lucid-rs --help' for more information."
            );
            err_exit(msg)
        }
    }
}

fn dispatch(cmd: Commands<'_>) -> i32 {
    match cmd {
        Commands::BtAgent => lucid_bt::agent::run_agent(),
        Commands::BtReceive => lucid_bt::receive::run_receive(),
        Commands::Netinfo { conn, secret } => lucid_net::run(conn.as_deref(), secret.as_deref()),
        Commands::PinnedWindows => lucid_watch::run_pinned_windows(),
        Commands::KbdBacklightWatch { device_dir } => {
            lucid_watch::run_kbd_backlight_watch(&device_dir)
        }
        Commands::WatchCamera => lucid_watch::run_watch_camera(),
        Commands::Storage { sub } => match sub {
            StorageCommands::Volumes => lucid_storage::run_volumes(),
            StorageCommands::Scan { path, out, hint } => lucid_storage::run_scan(&path, &out, hint),
        },
        Commands::WallpaperThumbs { args } => lucid_media::run_list(args),
        Commands::WallpaperMode { args } => lucid_media::run_wallpaper_mode(args),
        Commands::WallpaperThumbsWorker => lucid_media::run_worker(),
        Commands::AppPalette { args } => lucid_palette::cli::run_app_palette(args),
        Commands::GenLightPalette { args } => lucid_palette::cli::run_gen_light_palette(args),
        Commands::GenPywalPalette { args } => lucid_palette::cli::run_gen_pywal_palette(args),
        Commands::PaletteEnv { args } => lucid_palette::cli::run_palette_env(args),
        Commands::WallFit { args } => lucid_media::wall::run_wall_fit(args),
        Commands::WallAvgHex { args } => lucid_media::wall::run_wall_avg_hex(args),
        Commands::OcrPrep { args } => lucid_ocr::ocr::run_ocr_prep(args),
        Commands::SteamLibrary => lucid_xdg::steam::run_steam_library(),
        Commands::StartuptoolList => lucid_xdg::startup::run_startuptool_list(),
        Commands::TemplatesList => lucid_xdg::templates::run_templates_list(),
        Commands::UsertoolProbe => lucid_xdg::users::run_usertool_probe(),
        Commands::NetWatch => lucid_watch::run_net_watch(),
        Commands::LogindWatch => lucid_watch::run_logind_watch(),
        Commands::UsbWatch => lucid_watch::run_usb_watch(),
        Commands::IconThemeWatch => lucid_watch::run_icon_theme_watch(),
        Commands::BtSend {
            address,
            name,
            files,
        } => lucid_bt::send::run_bt_send(&address, &name, &files),
        Commands::ResolveIcons { args } => lucid_xdg::resolve_icons::run_resolve_icons(args),
        Commands::EnvtoolProbe => lucid_xdg::envtool::run_envtool_probe(),
        Commands::EnvtoolIcons { args } => lucid_xdg::envtool::run_envtool_icons(args),
        Commands::CursorthemeProbe => lucid_xdg::cursor::run_cursortheme_probe(),
        Commands::CursorshadowProbe { args } => lucid_xdg::cursor::run_cursorshadow_probe(args),
        Commands::I18nList { args } => lucid_xdg::misc::run_i18n_list(args),
        Commands::UserThemesList => lucid_xdg::misc::run_user_themes_list(),
        Commands::Keymap { args } => lucid_xdg::misc::run_keymap(args),
        Commands::ShotDims { args } => lucid_media::shot::run_shot_dims(args),
        Commands::ShotCut { args } => lucid_media::shot::run_shot_cut(args),
        Commands::ShotAdopt { args } => lucid_media::shot::run_shot_adopt(args),
        Commands::ShotLive { args } => lucid_media::shot::run_shot_live(args),
        Commands::AudioWatch => lucid_watch::run_audio_watch(),
        Commands::AudioSnapshot => lucid_watch::run_audio_snapshot(),
        Commands::OcrBoxes { args } => lucid_ocr::ocr_boxes::run_ocr_boxes(args),
        Commands::BtSnapshot => lucid_bt::bt_state::run_bt_snapshot(),
        Commands::BtWatch => lucid_bt::bt_state::run_bt_watch(),
        Commands::AppScan => lucid_xdg::apps::run_app_scan(),
        Commands::AppWatch => lucid_xdg::apps::run_app_watch(),
        Commands::WallWatch { args } => lucid_watch::run_wall_watch(args),
        Commands::SysPoll { args } => lucid_sys::run_sys_poll(args),
        Commands::CameraHolders => lucid_watch::run_camera_holders(),
        Commands::RenderTemplates { args } => lucid_palette::render::run_render_templates(args),
        Commands::MergeScheme { args } => lucid_palette::cli::run_merge_scheme(args),
        Commands::ClipWatch => lucid_watch::run_clip_watch(),
        Commands::LensThumbs { args } => lucid_media::lens_thumbs::run_lens_thumbs(args),
        Commands::Pickfile { args } => lucid_xdg::pickfile::run_pickfile(args),
        Commands::NautilusDefaults { args } => lucid_xdg::nautilus::run_nautilus_defaults(args),
        Commands::DesktopLuma { args } => lucid_media::wall::run_desktop_luma(args),
        Commands::Calfeeds { args } => lucid_xdg::calfeeds::run_calfeeds(args),
        Commands::GithubContributions { args } => lucid_xdg::github::run_github_contributions(args),
        Commands::PaletteEdit { args } => lucid_palette::palette_edit::run_palette_edit(args),
        Commands::SchemeGallery { args } => lucid_palette::scheme_gallery::run_scheme_gallery(args),
        Commands::AddTheme { args } => lucid_palette::add_theme::run_add_theme(args),
        Commands::CosmicTheme { args } => lucid_palette::cosmic_theme::run_cosmic_theme(args),
        Commands::SyncStarship { args } => lucid_palette::run_sync_starship(args),
        Commands::Templates { args } => lucid_xdg::templates::run_templates(args),
        Commands::Startuptool { args } => lucid_xdg::startup::run_startuptool(args),
        Commands::EnvtoolApply { args } => lucid_xdg::envtool::run_envtool_apply(args),
        Commands::Usertool { args } => lucid_xdg::users::run_usertool(args),
        Commands::KdeconnectBridge => lucid_watch::run_kdeconnect_bridge(),
    }
}

fn main() {
    let argv: Vec<String> = std::env::args().collect();
    let code = match parse_argv(&argv) {
        ParseOutcome::Command(cmd) => dispatch(cmd),
        ParseOutcome::Exit {
            code,
            stdout,
            stderr,
        } => {
            if !stdout.is_empty() {
                print!("{stdout}");
            }
            if !stderr.is_empty() {
                eprint!("{stderr}");
            }
            code
        }
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sv(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| (*s).to_owned()).collect()
    }

    macro_rules! assert_cmd {
        ([$($arg:expr),+ $(,)?], $expected:expr) => {{
            let argv = sv(&[$($arg),+]);
            assert_eq!(parse_argv(&argv), ParseOutcome::Command($expected));
        }};
    }

    macro_rules! assert_exit_code {
        ([$($arg:expr),+ $(,)?], $code:expr) => {{
            let argv = sv(&[$($arg),+]);
            assert!(matches!(
                parse_argv(&argv),
                ParseOutcome::Exit { code: $code, .. }
            ));
        }};
    }

    #[test]
    fn cli_contract_parses_core_subcommands() {
        assert_cmd!(
            ["lucid-rs", "storage", "volumes"],
            Commands::Storage {
                sub: StorageCommands::Volumes
            }
        );
        assert_cmd!(
            ["lucid-rs", "storage", "scan", "/tmp", "/tmp/out.json"],
            Commands::Storage {
                sub: StorageCommands::Scan {
                    path: "/tmp".into(),
                    out: "/tmp/out.json".into(),
                    hint: None,
                }
            }
        );
        assert_cmd!(
            ["lucid-rs", "storage", "scan", "/tmp", "/tmp/out.json", "42"],
            Commands::Storage {
                sub: StorageCommands::Scan {
                    path: "/tmp".into(),
                    out: "/tmp/out.json".into(),
                    hint: Some(42),
                }
            }
        );
        assert_cmd!(
            ["lucid-rs", "netinfo", "--conn", "uuid-1"],
            Commands::Netinfo {
                conn: Some("uuid-1".into()),
                secret: None,
            }
        );
        assert_cmd!(
            ["lucid-rs", "netinfo", "--conn=uuid-2", "--secret=my-ssid"],
            Commands::Netinfo {
                conn: Some("uuid-2".into()),
                secret: Some("my-ssid".into()),
            }
        );
        assert_cmd!(
            [
                "lucid-rs",
                "bt-send",
                "--address",
                "AA:BB:CC:DD:EE:FF",
                "/tmp/a.txt"
            ],
            Commands::BtSend {
                address: "AA:BB:CC:DD:EE:FF".into(),
                name: String::new(),
                files: vec!["/tmp/a.txt".into()],
            }
        );
        assert_cmd!(
            [
                "lucid-rs",
                "bt-send",
                "--address=AA:BB:CC:DD:EE:FF",
                "--name=Phone",
                "--",
                "-h",
                "--weird-file.txt",
            ],
            Commands::BtSend {
                address: "AA:BB:CC:DD:EE:FF".into(),
                name: "Phone".into(),
                files: vec!["-h".into(), "--weird-file.txt".into()],
            }
        );
        assert_cmd!(
            ["lucid-rs", "kbd-backlight-watch", "/sys/class/leds/kbd"],
            Commands::KbdBacklightWatch {
                device_dir: "/sys/class/leds/kbd".into(),
            }
        );
        assert_cmd!(
            ["lucid-rs", "app-palette", "--scheme", "colours.json"],
            Commands::AppPalette {
                args: &sv(&["--scheme", "colours.json"]),
            }
        );
        assert_cmd!(
            ["lucid-rs", "wallpaper-mode", "/tmp/wall.png"],
            Commands::WallpaperMode {
                args: &sv(&["/tmp/wall.png"]),
            }
        );
        assert_cmd!(["lucid-rs", "audio-snapshot"], Commands::AudioSnapshot);
        assert_cmd!(
            ["lucid-rs", "ocr-boxes", "--lang", "eng", "shot.png"],
            Commands::OcrBoxes {
                args: &sv(&["--lang", "eng", "shot.png"]),
            }
        );
        assert_cmd!(["lucid-rs", "bt-snapshot"], Commands::BtSnapshot);
        assert_cmd!(["lucid-rs", "bt-watch"], Commands::BtWatch);
        assert_cmd!(["lucid-rs", "app-scan"], Commands::AppScan);
        assert_cmd!(["lucid-rs", "app-watch"], Commands::AppWatch);
        assert_cmd!(
            ["lucid-rs", "wall-watch", "/tmp/walls", "/tmp/walls/a.jpg"],
            Commands::WallWatch {
                args: &sv(&["/tmp/walls", "/tmp/walls/a.jpg"]),
            }
        );
        assert_cmd!(
            ["lucid-rs", "sys-poll", "--nvidia"],
            Commands::SysPoll {
                args: &sv(&["--nvidia"]),
            }
        );
        assert_cmd!(["lucid-rs", "camera-holders"], Commands::CameraHolders);
        assert_cmd!(
            ["lucid-rs", "render-templates", "--again"],
            Commands::RenderTemplates {
                args: &sv(&["--again"]),
            }
        );
        assert_cmd!(
            [
                "lucid-rs",
                "merge-scheme",
                "scheme.json",
                "palette.json",
                "dark",
                ""
            ],
            Commands::MergeScheme {
                args: &sv(&["scheme.json", "palette.json", "dark", ""]),
            }
        );
        assert_cmd!(["lucid-rs", "clip-watch"], Commands::ClipWatch);
        assert_cmd!(
            ["lucid-rs", "lens-thumbs", "--worker"],
            Commands::LensThumbs {
                args: &sv(&["--worker"]),
            }
        );
        assert_cmd!(
            ["lucid-rs", "pickfile", "--title", "Open"],
            Commands::Pickfile {
                args: &sv(&["--title", "Open"]),
            }
        );
        assert_cmd!(
            ["lucid-rs", "nautilus-defaults", "--check"],
            Commands::NautilusDefaults {
                args: &sv(&["--check"]),
            }
        );
        assert_cmd!(
            ["lucid-rs", "desktop-luma", "wall.png", "1920", "1080"],
            Commands::DesktopLuma {
                args: &sv(&["wall.png", "1920", "1080"]),
            }
        );
        assert_cmd!(
            ["lucid-rs", "calfeeds", "--test"],
            Commands::Calfeeds {
                args: &sv(&["--test"]),
            }
        );
        assert_cmd!(
            ["lucid-rs", "github-contributions", "octocat"],
            Commands::GithubContributions {
                args: &sv(&["octocat"]),
            }
        );
        assert_cmd!(
            ["lucid-rs", "palette-edit", "build", "#111111"],
            Commands::PaletteEdit {
                args: &sv(&["build", "#111111"]),
            }
        );
        assert_cmd!(
            ["lucid-rs", "scheme-gallery", "status"],
            Commands::SchemeGallery {
                args: &sv(&["status"]),
            }
        );
        assert_cmd!(
            ["lucid-rs", "add-theme", "--list", "/tmp/x"],
            Commands::AddTheme {
                args: &sv(&["--list", "/tmp/x"]),
            }
        );
        assert_cmd!(
            ["lucid-rs", "cosmic-theme", "/tmp/c.json"],
            Commands::CosmicTheme {
                args: &sv(&["/tmp/c.json"]),
            }
        );
        assert_cmd!(
            ["lucid-rs", "sync-starship"],
            Commands::SyncStarship { args: &[] }
        );
        assert_cmd!(
            [
                "lucid-rs",
                "sync-starship",
                "/tmp/matugen.json",
                "--no-signal"
            ],
            Commands::SyncStarship {
                args: &sv(&["/tmp/matugen.json", "--no-signal"]),
            }
        );
        assert_cmd!(
            ["lucid-rs", "templates", "list"],
            Commands::Templates {
                args: &sv(&["list"]),
            }
        );
        assert_cmd!(
            ["lucid-rs", "startuptool", "config"],
            Commands::Startuptool {
                args: &sv(&["config"]),
            }
        );
        assert_cmd!(
            ["lucid-rs", "envtool-apply", "{}"],
            Commands::EnvtoolApply { args: &sv(&["{}"]) }
        );
        assert_cmd!(
            ["lucid-rs", "usertool", "faces"],
            Commands::Usertool {
                args: &sv(&["faces"]),
            }
        );
        assert_cmd!(
            ["lucid-rs", "kdeconnect-bridge"],
            Commands::KdeconnectBridge
        );
        assert_cmd!(
            ["lucid-rs", "wallpaper-thumbs-worker"],
            Commands::WallpaperThumbsWorker
        );
    }

    #[test]
    fn cli_help_and_error_exit_codes() {
        assert_exit_code!(["lucid-rs", "--help"], 0);
        assert_exit_code!(["lucid-rs", "-h"], 0);
        assert_exit_code!(["lucid-rs", "netinfo", "--help"], 0);
        assert_exit_code!(["lucid-rs", "storage", "-h"], 0);
        assert_exit_code!(["lucid-rs", "bt-send", "-h"], 0);
        assert_exit_code!(["lucid-rs", "audio-snapshot", "--help"], 0);
        // Forwarded args commands pass -h/--help straight through
        assert_cmd!(
            ["lucid-rs", "resolve-icons", "--help"],
            Commands::ResolveIcons {
                args: &sv(&["--help"]),
            }
        );
        assert_cmd!(
            ["lucid-rs", "templates", "-h"],
            Commands::Templates { args: &sv(&["-h"]) }
        );
        assert_cmd!(
            ["lucid-rs", "wallpaper-mode", "--help"],
            Commands::WallpaperMode {
                args: &sv(&["--help"]),
            }
        );
        assert_cmd!(
            ["lucid-rs", "sync-starship", "--help"],
            Commands::SyncStarship {
                args: &sv(&["--help"]),
            }
        );
        // Invalid args and unknown subcommands exit with code 2
        assert_exit_code!(["lucid-rs"], 2);
        assert_exit_code!(["lucid-rs", "nonexistent"], 2);
        assert_exit_code!(["lucid-rs", "netinfo", "--bogus"], 2);
        assert_exit_code!(["lucid-rs", "netinfo", "--conn"], 2);
        assert_exit_code!(["lucid-rs", "bt-send"], 2);
        assert_exit_code!(
            ["lucid-rs", "storage", "scan", "/tmp", "/out", "notanint"],
            2
        );
        assert_exit_code!(["lucid-rs", "kbd-backlight-watch"], 2);
        assert_exit_code!(["lucid-rs", "audio-snapshot", "extra"], 2);
    }
}
