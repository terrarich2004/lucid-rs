//! Native XDG Portal / Zenity / Kdialog file chooser matching `pickfile.py` 1:1.

use futures_util::StreamExt;
use lucid_core::{file_uri_to_path, home_dir, which_exe};
use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;
use tokio::runtime::Builder;
use tokio::signal::unix::{SignalKind, signal};
use zbus::message::Type as MsgType;
use zbus::{Connection, MatchRule, MessageStream, OwnedObjectPath, OwnedVariant, Variant};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_CHOOSER_IFACE: &str = "org.freedesktop.portal.FileChooser";
const PORTAL_REQ_IFACE: &str = "org.freedesktop.portal.Request";
const DBUS_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
struct PickArgs {
    save: bool,
    directory: bool,
    multiple: bool,
    title: String,
    filter: String,
    file: String,
}

impl Default for PickArgs {
    fn default() -> Self {
        Self {
            save: false,
            directory: false,
            multiple: false,
            title: "Choose a file".to_owned(),
            filter: String::new(),
            file: String::new(),
        }
    }
}

fn mime_globs(mime: &str) -> Vec<String> {
    match mime {
        "image/jpeg" => vec![
            "*.jpg".to_owned(),
            "*.jpeg".to_owned(),
            "*.JPG".to_owned(),
            "*.JPEG".to_owned(),
        ],
        "image/png" => vec!["*.png".to_owned(), "*.PNG".to_owned()],
        "image/webp" => vec!["*.webp".to_owned(), "*.WEBP".to_owned()],
        other => vec![format!("*.{}", other.rsplit('/').next().unwrap_or(other))],
    }
}

/// `'Images=image/png,*.jpg'` -> `(label, [(kind, pat)])` where kind=1 for MIME, 0 for glob.
pub fn parse_filter(spec: &str) -> Option<(String, Vec<(u32, String)>)> {
    if spec.is_empty() {
        return None;
    }
    let (label, pats) = match spec.split_once('=') {
        Some((l, p)) => (l, p),
        None => (spec, ""),
    };
    let rules: Vec<(u32, String)> = pats
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| (u32::from(p.contains('/')), p.to_owned()))
        .collect();
    let clean_label = label.trim();
    let final_label = if clean_label.is_empty() {
        "Files".to_owned()
    } else {
        clean_label.to_owned()
    };
    Some((final_label, rules))
}

fn parse_args(argv: &[String]) -> Result<Option<PickArgs>, i32> {
    let mut args = PickArgs::default();
    let mut i = 0usize;
    while i < argv.len() {
        let a = &argv[i];
        match a.as_str() {
            "-h" | "--help" => {
                println!(
                    "usage: pickfile.py [-h] [--save] [--directory] [--multiple] [--title TITLE] [--filter FILTER] [--file FILE]\n\noptions:\n  -h, --help       show this help message and exit\n  --save\n  --directory\n  --multiple\n  --title TITLE\n  --filter FILTER\n  --file FILE"
                );
                return Ok(None);
            }
            "--save" => args.save = true,
            "--directory" => args.directory = true,
            "--multiple" => args.multiple = true,
            "--title" => {
                let Some(v) = argv.get(i + 1) else {
                    eprintln!(
                        "usage: pickfile.py [--save | --directory | --multiple] [--title T] [--filter \"Label=pat,pat\"] [--file PATH]"
                    );
                    return Err(2);
                };
                args.title = v.clone();
                i += 1;
            }
            "--filter" => {
                let Some(v) = argv.get(i + 1) else {
                    eprintln!(
                        "usage: pickfile.py [--save | --directory | --multiple] [--title T] [--filter \"Label=pat,pat\"] [--file PATH]"
                    );
                    return Err(2);
                };
                args.filter = v.clone();
                i += 1;
            }
            "--file" => {
                let Some(v) = argv.get(i + 1) else {
                    eprintln!(
                        "usage: pickfile.py [--save | --directory | --multiple] [--title T] [--filter \"Label=pat,pat\"] [--file PATH]"
                    );
                    return Err(2);
                };
                args.file = v.clone();
                i += 1;
            }
            other => {
                if let Some(v) = other.strip_prefix("--title=") {
                    args.title = v.to_owned();
                } else if let Some(v) = other.strip_prefix("--filter=") {
                    args.filter = v.to_owned();
                } else if let Some(v) = other.strip_prefix("--file=") {
                    args.file = v.to_owned();
                } else {
                    eprintln!("pickfile.py: error: unrecognized arguments: {other}");
                    return Err(2);
                }
            }
        }
        i += 1;
    }
    Ok(Some(args))
}

fn abs_path_str(raw: &str) -> String {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_string_lossy().into_owned()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| home_dir())
            .join(p)
            .to_string_lossy()
            .into_owned()
    }
}

fn nul_bytes(s: &str) -> Vec<u8> {
    let mut b = s.as_bytes().to_vec();
    b.push(0);
    b
}

async fn close_portal(conn: &Connection, handle: &str) {
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        conn.call_method(Some(PORTAL), handle, Some(PORTAL_REQ_IFACE), "Close", &()),
    )
    .await;
}

async fn portal_pick(args: &PickArgs) -> Result<Vec<String>, String> {
    let conn = Connection::session().await.map_err(|e| e.to_string())?;
    let uniq = conn
        .unique_name()
        .ok_or_else(|| "missing D-Bus unique name".to_owned())?
        .as_str()
        .to_owned();
    let who = uniq.strip_prefix(':').unwrap_or(&uniq).replace('.', "_");
    let token = format!("lucidpick{}", std::process::id());
    let expected = format!("{PORTAL_PATH}/request/{who}/{token}");

    let rule = MatchRule::builder()
        .msg_type(MsgType::Signal)
        .sender(PORTAL)
        .interface(PORTAL_REQ_IFACE)
        .member("Response")
        .build()
        .map_err(|e| e.to_string())?;
    let mut stream = MessageStream::for_match_rule(rule, &conn, None)
        .await
        .map_err(|e| e.to_string())?;

    let mut handle_str = expected;

    let mut opts: HashMap<&str, Variant<'_>> = HashMap::new();
    opts.insert("handle_token", Variant::from(token.as_str()));

    let flt = parse_filter(&args.filter);
    if let Some((ref label, ref rules)) = flt {
        let single_filter: (String, Vec<(u32, String)>) = (label.clone(), rules.clone());
        let list_filters = vec![single_filter.clone()];
        opts.insert("filters", Variant::from(list_filters));
        opts.insert("current_filter", Variant::from(single_filter));
    }
    if args.save && !args.file.is_empty() {
        let abs = abs_path_str(&args.file);
        let p = Path::new(&abs);
        let folder = p
            .parent()
            .map(|d| d.to_string_lossy().into_owned())
            .unwrap_or_else(|| "/".to_owned());
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        opts.insert("current_name", Variant::from(name));
        opts.insert("current_folder", Variant::from(nul_bytes(&folder)));
    }
    if args.multiple && !args.save {
        opts.insert("multiple", Variant::from(true));
    }
    if args.directory {
        opts.insert("directory", Variant::from(true));
        if !args.file.is_empty() {
            let abs = abs_path_str(&args.file);
            opts.insert("current_folder", Variant::from(nul_bytes(&abs)));
        }
    }

    let method = if args.save { "SaveFile" } else { "OpenFile" };
    let reply = tokio::time::timeout(
        DBUS_TIMEOUT,
        conn.call_method(
            Some(PORTAL),
            PORTAL_PATH,
            Some(PORTAL_CHOOSER_IFACE),
            method,
            &("", args.title.as_str(), opts),
        ),
    )
    .await
    .map_err(|_| "portal call timed out".to_owned())?
    .map_err(|e| lucid_core::dbus::strip_dbus_error_msg(&e))?;

    let actual_handle: OwnedObjectPath = reply.body().deserialize().map_err(|e| e.to_string())?;
    let actual_str = actual_handle.as_str().to_owned();
    if actual_str != handle_str {
        handle_str = actual_str;
    }

    let mut sigterm = signal(SignalKind::terminate()).ok();
    let mut sigint = signal(SignalKind::interrupt()).ok();
    let mut sighup = signal(SignalKind::hangup()).ok();

    loop {
        tokio::select! {
            msg_opt = stream.next() => {
                let Some(Ok(msg)) = msg_opt else {
                    return Ok(Vec::new());
                };
                if msg.header().path().map(|p| p.as_str()) != Some(handle_str.as_str()) {
                    continue;
                }
                if let Ok((code, results)) = msg
                    .body()
                    .deserialize::<(u32, HashMap<String, OwnedVariant>)>()
                {
                    if code != 0 {
                        return Ok(Vec::new());
                    }
                    let uris = results
                        .get("uris")
                        .map(lucid_core::dbus::val_str_list)
                        .unwrap_or_default();
                    let mut paths: Vec<String> = uris
                        .iter()
                        .filter_map(|u| file_uri_to_path(u))
                        .collect();
                    if !args.multiple && paths.len() > 1 {
                        paths.truncate(1);
                    }
                    return Ok(paths);
                }
            }
            _ = async {
                if let Some(ref mut s) = sigterm { s.recv().await; } else { std::future::pending::<()>().await; }
            } => {
                close_portal(&conn, &handle_str).await;
                return Ok(Vec::new());
            }
            _ = async {
                if let Some(ref mut s) = sigint { s.recv().await; } else { std::future::pending::<()>().await; }
            } => {
                close_portal(&conn, &handle_str).await;
                return Ok(Vec::new());
            }
            _ = async {
                if let Some(ref mut s) = sighup { s.recv().await; } else { std::future::pending::<()>().await; }
            } => {
                close_portal(&conn, &handle_str).await;
                return Ok(Vec::new());
            }
        }
    }
}

fn build_zenity_cmd(args: &PickArgs) -> Vec<String> {
    let mut cmd = vec![
        "zenity".to_owned(),
        "--file-selection".to_owned(),
        format!("--title={}", args.title),
    ];
    if args.directory {
        cmd.push("--directory".to_owned());
        if !args.file.is_empty() {
            cmd.push(format!("--filename={}/", args.file.trim_end_matches('/')));
        }
    }
    if args.save {
        cmd.push("--save".to_owned());
        if !args.file.is_empty() {
            cmd.push(format!("--filename={}", args.file));
        }
    } else if args.multiple {
        cmd.push("--multiple".to_owned());
        cmd.push("--separator=\n".to_owned());
    }
    if let Some((label, rules)) = parse_filter(&args.filter) {
        let mut globs = Vec::new();
        for (kind, pat) in rules {
            if kind == 1 {
                globs.extend(mime_globs(&pat));
            } else {
                globs.push(pat);
            }
        }
        if !globs.is_empty() {
            cmd.push(format!("--file-filter={label} | {}", globs.join(" ")));
        }
    }
    cmd
}

fn build_kdialog_cmd(args: &PickArgs) -> Vec<String> {
    let start = if args.file.is_empty() {
        home_dir().to_string_lossy().into_owned()
    } else {
        args.file.clone()
    };
    let mode = if args.directory {
        "--getexistingdirectory"
    } else if args.save {
        "--getsavefilename"
    } else {
        "--getopenfilename"
    };
    let mut cmd = vec![
        "kdialog".to_owned(),
        "--title".to_owned(),
        args.title.clone(),
    ];
    if args.multiple && !args.save {
        cmd.push("--multiple".to_owned());
        cmd.push("--separate-output".to_owned());
    }
    cmd.push(mode.to_owned());
    cmd.push(start);
    if let Some((_, rules)) = parse_filter(&args.filter) {
        let pats: Vec<&str> = rules.iter().map(|(_, p)| p.as_str()).collect();
        cmd.push(pats.join(" "));
    }
    cmd
}

#[derive(Debug)]
struct ChooserOutcome {
    code: Option<i32>,
    stdout: String,
}

fn run_fallback_choosers<F>(args: &PickArgs, mut exec: F) -> Option<(i32, String)>
where
    F: FnMut(&str, &[String]) -> Option<ChooserOutcome>,
{
    for (name, cmd) in [
        ("zenity", build_zenity_cmd(args)),
        ("kdialog", build_kdialog_cmd(args)),
    ] {
        if let Some(out) = exec(name, &cmd) {
            if out.code == Some(0) {
                return Some((0, out.stdout.trim().to_owned()));
            }
            if out.code == Some(1) {
                return Some((0, String::new()));
            }
        }
    }
    None
}

/// Entrypoint for `lucid-rs pickfile ...`.
pub fn run_pickfile(argv: &[String]) -> i32 {
    let args = match parse_args(argv) {
        Ok(Some(a)) => a,
        Ok(None) => return 0,
        Err(code) => return code,
    };

    let portal_res = match Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt.block_on(portal_pick(&args)),
        Err(e) => Err(e.to_string()),
    };

    let why = match portal_res {
        Ok(paths) => {
            for p in paths {
                println!("{p}");
            }
            return 0;
        }
        Err(e) => e,
    };

    if let Some((code, path)) = run_fallback_choosers(&args, |name, cmd| {
        if !which_exe(name) {
            return None;
        }
        let out = Command::new(&cmd[0])
            .args(&cmd[1..])
            .stderr(Stdio::null())
            .output()
            .ok()?;
        Some(ChooserOutcome {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        })
    }) {
        if !path.is_empty() {
            println!("{path}");
        }
        return code;
    }

    eprintln!(
        "pickfile: no file chooser is available: the xdg portal did not answer ({why}) and neither zenity nor kdialog is installed"
    );
    if which_exe("notify-send") {
        let _ = Command::new("notify-send")
            .args([
                "-a",
                "Lucid Settings",
                "-i",
                "dialog-error",
                "Could not open a file chooser",
                "Install xdg-desktop-portal-gtk or zenity.",
            ])
            .stderr(Stdio::null())
            .status();
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_filter_matches_python() {
        assert_eq!(parse_filter(""), None);
        assert_eq!(
            parse_filter("Images=image/jpeg,*.png"),
            Some((
                "Images".to_owned(),
                vec![(1, "image/jpeg".to_owned()), (0, "*.png".to_owned())]
            ))
        );
        assert_eq!(
            parse_filter("=*.txt"),
            Some(("Files".to_owned(), vec![(0, "*.txt".to_owned())]))
        );
    }

    #[test]
    fn builds_zenity_and_kdialog_commands_accurately() {
        let args = PickArgs {
            save: false,
            directory: false,
            multiple: true,
            title: "Add wallpaper".to_owned(),
            filter: "Images=image/jpeg,image/png".to_owned(),
            file: String::new(),
        };
        let z = build_zenity_cmd(&args);
        assert!(z.contains(&"--multiple".to_owned()));
        assert!(
            z.iter()
                .any(|s| s.starts_with("--file-filter=Images | *.jpg"))
        );

        let k = build_kdialog_cmd(&PickArgs {
            directory: true,
            file: "/tmp/walls".to_owned(),
            ..PickArgs::default()
        });
        assert!(k.contains(&"--getexistingdirectory".to_owned()));
        assert!(k.contains(&"/tmp/walls".to_owned()));
    }

    #[test]
    fn fallback_continues_on_non_cancel_error_and_stops_on_cancel() {
        let args = PickArgs::default();

        // Non-cancel failure (255) on zenity continues to kdialog.
        let mut called = Vec::new();
        let res = run_fallback_choosers(&args, |name, _| {
            called.push(name.to_owned());
            if name == "zenity" {
                Some(ChooserOutcome {
                    code: Some(255),
                    stdout: String::new(),
                })
            } else {
                Some(ChooserOutcome {
                    code: Some(0),
                    stdout: "/tmp/picked.png\n".to_owned(),
                })
            }
        });
        assert_eq!(called, vec!["zenity", "kdialog"]);
        assert_eq!(res, Some((0, "/tmp/picked.png".to_owned())));

        // User cancel (1) on zenity returns 0 immediately without invoking kdialog.
        let mut called_cancel = Vec::new();
        let res_cancel = run_fallback_choosers(&args, |name, _| {
            called_cancel.push(name.to_owned());
            Some(ChooserOutcome {
                code: Some(1),
                stdout: String::new(),
            })
        });
        assert_eq!(called_cancel, vec!["zenity"]);
        assert_eq!(res_cancel, Some((0, String::new())));

        // Both failing with 255 returns None.
        let res_fail = run_fallback_choosers(&args, |_, _| {
            Some(ChooserOutcome {
                code: Some(255),
                stdout: String::new(),
            })
        });
        assert_eq!(res_fail, None);
    }
}
