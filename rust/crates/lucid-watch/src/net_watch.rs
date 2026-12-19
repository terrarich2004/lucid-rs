//! System D-Bus NetworkManager event watcher (`net-watch`) replacing `nmcli monitor`.

use futures_util::StreamExt;
use std::collections::HashMap;
use std::io::{self, ErrorKind, Write};
use tokio::runtime::Builder;
use tokio::signal::unix::{SignalKind, signal};
use zbus::message::Type as MsgType;
use zbus::{Connection, MatchRule, Message, MessageStream, OwnedVariant};

const NM_DEST: &str = "org.freedesktop.NetworkManager";
const DBUS_DEST: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";
const AP_IFACE: &str = "org.freedesktop.NetworkManager.AccessPoint";

fn should_emit(msg: &Message) -> bool {
    let hdr = msg.header();
    if hdr.interface().map(|i| i.as_str()) == Some(PROPS_IFACE)
        && hdr.member().map(|m| m.as_str()) == Some("PropertiesChanged")
        && let Ok((iface, _changed, _invalidated)) =
            msg.body()
                .deserialize::<(String, HashMap<String, OwnedVariant>, Vec<String>)>()
        && iface == AP_IFACE
    {
        return false;
    }
    true
}

fn emit_change() -> io::Result<()> {
    let stdout = io::stdout();
    let mut lock = stdout.lock();
    lock.write_all(b"change\n")?;
    lock.flush()
}

pub fn run_net_watch() -> i32 {
    lucid_core::die_with_parent();

    let Ok(rt) = Builder::new_current_thread().enable_all().build() else {
        return 1;
    };

    rt.block_on(async {
        let Ok(conn) = Connection::system().await else {
            return 1;
        };

        let Ok(nm_rule) = MatchRule::builder()
            .msg_type(MsgType::Signal)
            .sender(NM_DEST)
            .build()
        else {
            return 1;
        };
        let Ok(owner_rule) = MatchRule::builder()
            .msg_type(MsgType::Signal)
            .sender(DBUS_DEST)
            .interface(DBUS_DEST)
            .member("NameOwnerChanged")
            .path(DBUS_PATH)
            .arg(0, NM_DEST)
            .build()
        else {
            return 1;
        };

        let Ok(mut nm_stream) = MessageStream::for_match_rule(nm_rule, &conn, None).await else {
            return 1;
        };
        let Ok(mut owner_stream) = MessageStream::for_match_rule(owner_rule, &conn, None).await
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
                item = nm_stream.next() => {
                    let Some(Ok(msg)) = item else { return 1; };
                    if should_emit(&msg)
                        && let Err(e) = emit_change()
                    {
                        return if e.kind() == ErrorKind::BrokenPipe { 0 } else { 1 };
                    }
                }
                item = owner_stream.next() => {
                    let Some(Ok(_msg)) = item else { return 1; };
                    if let Err(e) = emit_change() {
                        return if e.kind() == ErrorKind::BrokenPipe { 0 } else { 1 };
                    }
                }
            }
        }
    })
}
