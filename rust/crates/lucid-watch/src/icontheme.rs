//! Session D-Bus icon theme watcher (`icon-theme-watch`).
//!
//! Prints the current `org.gnome.desktop.interface` `icon-theme` immediately,
//! then prints each subsequent change as a single line until parent exit.

use futures_util::StreamExt;
use std::io::{self, ErrorKind, Write};
use std::process::Stdio;
use std::time::Duration;
use tokio::runtime::Builder;
use tokio::signal::unix::{SignalKind, signal};
use zbus::message::Type as MsgType;
use zbus::{Connection, MatchRule, MessageStream, OwnedVariant, Variant};

const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_SETTINGS_IFACE: &str = "org.freedesktop.portal.Settings";
const DCONF_PATH: &str = "/ca/desrt/dconf/Writer/user";
const DCONF_IFACE: &str = "ca.desrt.dconf.Writer";
const GSET_NS: &str = "org.gnome.desktop.interface";
const GSET_KEY: &str = "icon-theme";
const DCONF_TARGET_KEY: &str = "/org/gnome/desktop/interface/icon-theme";
const CMD_TIMEOUT: Duration = Duration::from_secs(2);

fn unwrap_str(v: &Variant<'_>) -> Option<String> {
    let mut cur = v;
    while let Variant::Variant(inner) = cur {
        cur = inner;
    }
    match cur {
        Variant::Str(s) => Some(s.as_str().to_string()),
        _ => None,
    }
}

fn clean_theme_name(raw: &str) -> String {
    let mut s = raw.trim();
    if let Some(rest) = s.strip_prefix("icon-theme:") {
        s = rest.trim_start();
    }
    if let Some(rest) = s.strip_prefix('\'') {
        s = rest;
    }
    if let Some(rest) = s.strip_suffix('\'') {
        s = rest;
    }
    s.trim().to_string()
}

async fn gsettings_get_theme() -> Option<String> {
    let mut cmd = tokio::process::Command::new("gsettings");
    cmd.args(["get", GSET_NS, GSET_KEY])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(CMD_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let clean = clean_theme_name(&String::from_utf8_lossy(&out.stdout));
    if clean.is_empty() { None } else { Some(clean) }
}

async fn read_portal_theme(conn: &Connection) -> Option<String> {
    let reply = tokio::time::timeout(
        CMD_TIMEOUT,
        conn.call_method(
            Some(PORTAL_DEST),
            PORTAL_PATH,
            Some(PORTAL_SETTINGS_IFACE),
            "Read",
            &(GSET_NS, GSET_KEY),
        ),
    )
    .await
    .ok()?
    .ok()?;
    let val: OwnedVariant = reply.body().deserialize().ok()?;
    let raw = unwrap_str(&val)?;
    let clean = clean_theme_name(&raw);
    if clean.is_empty() { None } else { Some(clean) }
}

async fn read_current_theme(conn: &Connection) -> Option<String> {
    if let Some(t) = read_portal_theme(conn).await {
        return Some(t);
    }
    gsettings_get_theme().await
}

fn dconf_path_touches_target(path: &str) -> bool {
    path == DCONF_TARGET_KEY || (path.ends_with('/') && DCONF_TARGET_KEY.starts_with(path))
}

pub(crate) fn dconf_notify_touches_icon_theme(prefix: &str, changes: &[String]) -> bool {
    if prefix.is_empty() {
        return false;
    }
    if changes.is_empty() {
        return dconf_path_touches_target(prefix)
            || DCONF_TARGET_KEY
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('/'));
    }
    changes.iter().any(|c| {
        let full = if c.is_empty() {
            prefix.to_owned()
        } else if prefix.ends_with('/') {
            format!("{prefix}{}", c.trim_start_matches('/'))
        } else {
            format!("{prefix}/{}", c.trim_start_matches('/'))
        };
        dconf_path_touches_target(&full)
    })
}

fn emit_line(theme: &str) -> io::Result<()> {
    let stdout = io::stdout();
    let mut lock = stdout.lock();
    writeln!(lock, "{theme}")?;
    lock.flush()
}

/// Entrypoint for `lucid-rs icon-theme-watch`.
pub fn run_icon_theme_watch() -> i32 {
    lucid_core::die_with_parent();

    let Ok(rt) = Builder::new_current_thread().enable_all().build() else {
        return 1;
    };

    rt.block_on(async {
        let Ok(conn) = Connection::session().await else {
            return 1;
        };

        let Some(mut last_theme) = read_current_theme(&conn).await else {
            return 1;
        };
        if let Err(e) = emit_line(&last_theme) {
            return if e.kind() == ErrorKind::BrokenPipe { 0 } else { 1 };
        }

        let Ok(portal_rule) = MatchRule::builder()
            .msg_type(MsgType::Signal)
            .interface(PORTAL_SETTINGS_IFACE)
            .member("SettingChanged")
            .build()
        else {
            return 1;
        };
        let Ok(dconf_rule) = MatchRule::builder()
            .msg_type(MsgType::Signal)
            .interface(DCONF_IFACE)
            .path(DCONF_PATH)
            .member("Notify")
            .build()
        else {
            return 1;
        };

        let Ok(mut portal_stream) = MessageStream::for_match_rule(portal_rule, &conn, None).await
        else {
            return 1;
        };
        let Ok(mut dconf_stream) = MessageStream::for_match_rule(dconf_rule, &conn, None).await
        else {
            return 1;
        };

        let Ok(mut sigterm) = signal(SignalKind::terminate()) else {
            return 1;
        };
        let Ok(mut sigint) = signal(SignalKind::interrupt()) else {
            return 1;
        };
        let mut sigterm_open = true;
        let mut sigint_open = true;

        loop {
            tokio::select! {
                res = sigterm.recv(), if sigterm_open => {
                    match res {
                        Some(()) => return 0,
                        None => sigterm_open = false,
                    }
                }
                res = sigint.recv(), if sigint_open => {
                    match res {
                        Some(()) => return 0,
                        None => sigint_open = false,
                    }
                }
                item = portal_stream.next() => {
                    let Some(Ok(msg)) = item else { return 1; };
                    if let Ok((ns, key, val)) = msg.body().deserialize::<(String, String, OwnedVariant)>()
                        && ns == GSET_NS
                        && key == GSET_KEY
                        && let Some(raw) = unwrap_str(&val)
                    {
                        let next = clean_theme_name(&raw);
                        if !next.is_empty() && next != last_theme {
                            last_theme = next.clone();
                            if let Err(e) = emit_line(&next) {
                                return if e.kind() == ErrorKind::BrokenPipe { 0 } else { 1 };
                            }
                        }
                    }
                }
                item = dconf_stream.next() => {
                    let Some(Ok(msg)) = item else { return 1; };
                    if let Ok((prefix, changes, _tag)) = msg.body().deserialize::<(String, Vec<String>, String)>()
                        && dconf_notify_touches_icon_theme(&prefix, &changes)
                        && let Some(next) = read_current_theme(&conn).await
                        && next != last_theme
                    {
                        last_theme = next.clone();
                        if let Err(e) = emit_line(&next) {
                            return if e.kind() == ErrorKind::BrokenPipe { 0 } else { 1 };
                        }
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_lines() {
        assert_eq!(clean_theme_name("'FairyWren_Dark'\n"), "FairyWren_Dark");
        assert_eq!(
            clean_theme_name("  icon-theme: 'Papirus-Dark' "),
            "Papirus-Dark"
        );
    }

    #[test]
    fn dconf_prefix_matching_handles_parents_and_siblings() {
        assert!(dconf_notify_touches_icon_theme(
            "/org/gnome/desktop/interface/",
            &["icon-theme".to_owned()]
        ));
        assert!(dconf_notify_touches_icon_theme(
            "/org/gnome/desktop/interface/icon-theme",
            &[String::new()]
        ));
        assert!(dconf_notify_touches_icon_theme(
            "/org/gnome/desktop/",
            &["interface/".to_owned()]
        ));
        assert!(dconf_notify_touches_icon_theme(
            "/org/gnome/",
            &[String::new()]
        ));
        assert!(dconf_notify_touches_icon_theme("/", &[]));
        assert!(!dconf_notify_touches_icon_theme(
            "/org/gnome/desktop/interface/",
            &["gtk-theme".to_owned()]
        ));
        assert!(!dconf_notify_touches_icon_theme(
            "/org/gnome/desktop/interface-extra/",
            &["icon-theme".to_owned()]
        ));
        assert!(!dconf_notify_touches_icon_theme(
            "/org/gnome/desktop/",
            &["background/picture-uri".to_owned()]
        ));
    }
}
