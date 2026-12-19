//! System D-Bus logind session Lock/Unlock watcher (`logind-watch`).

use futures_util::StreamExt;
use std::io::{self, ErrorKind, Write};
use tokio::runtime::Builder;
use tokio::signal::unix::{SignalKind, signal};
use zbus::message::Type as MsgType;
use zbus::{Connection, MatchRule, MessageStream, OwnedObjectPath, OwnedVariant};

const LOGIND_DEST: &str = "org.freedesktop.login1";
const LOGIND_PATH: &str = "/org/freedesktop/login1";
const LOGIND_MANAGER_IFACE: &str = "org.freedesktop.login1.Manager";
const LOGIND_SESSION_AUTO: &str = "/org/freedesktop/login1/session/auto";
const LOGIND_SESSION_IFACE: &str = "org.freedesktop.login1.Session";
const PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";

async fn resolve_session_path(conn: &Connection) -> Option<String> {
    let reply = conn
        .call_method(
            Some(LOGIND_DEST),
            LOGIND_SESSION_AUTO,
            Some(PROPS_IFACE),
            "Get",
            &(LOGIND_SESSION_IFACE, "Id"),
        )
        .await
        .ok()?;
    let val: OwnedVariant = reply.body().deserialize().ok()?;
    let id = val.downcast_ref::<&str>().ok()?.to_owned();
    if id.is_empty() {
        return None;
    }

    let reply = conn
        .call_method(
            Some(LOGIND_DEST),
            LOGIND_PATH,
            Some(LOGIND_MANAGER_IFACE),
            "GetSession",
            &(id.as_str(),),
        )
        .await
        .ok()?;
    let path: OwnedObjectPath = reply.body().deserialize().ok()?;
    let path_str = path.as_str().to_owned();
    if path_str.is_empty() {
        None
    } else {
        Some(path_str)
    }
}

fn emit_session_event(session_path: &str, member: &str) -> io::Result<()> {
    let stdout = io::stdout();
    let mut lock = stdout.lock();
    writeln!(lock, "{session_path}: {LOGIND_SESSION_IFACE}.{member} ()")?;
    lock.flush()
}

pub fn run_logind_watch() -> i32 {
    lucid_core::die_with_parent();

    let Ok(rt) = Builder::new_current_thread().enable_all().build() else {
        return 1;
    };

    rt.block_on(async {
        let Ok(conn) = Connection::system().await else {
            return 1;
        };

        let Some(session_path) = resolve_session_path(&conn).await else {
            return 3;
        };

        let Ok(rule) = MatchRule::builder()
            .msg_type(MsgType::Signal)
            .sender(LOGIND_DEST)
            .interface(LOGIND_SESSION_IFACE)
            .path(session_path.as_str())
            .build()
        else {
            return 1;
        };

        let Ok(mut stream) = MessageStream::for_match_rule(rule, &conn, None).await else {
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
                item = stream.next() => {
                    let Some(Ok(msg)) = item else { return 1; };
                    if let Some(member) = msg.header().member().map(|m| m.as_str())
                        && matches!(member, "Lock" | "Unlock")
                        && let Err(e) = emit_session_event(&session_path, member)
                    {
                        return if e.kind() == ErrorKind::BrokenPipe { 0 } else { 1 };
                    }
                }
            }
        }
    })
}
