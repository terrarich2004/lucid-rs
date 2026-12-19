//! Async session D-Bus KDE Connect bridge daemon (`kdeconnect-bridge.py`).

mod actions;
mod dbus;
mod snapshot;

use actions::handle_cmd;
use dbus::{
    DBUS_DEST, DBUS_PATH, SERVICE, call_at_result, call_result, device_path, plugin_iface,
    try_call_at,
};
use futures_util::StreamExt;
use lucid_core::emit_json;
use lucid_core::stdin_ndjson::{
    DEFAULT_MAX_LINE_BYTES, StdinEvent, StdinReaderGuard, spawn_stdin_reader,
};
use serde_json::{Value, json};
use snapshot::build_snapshot;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};
use tokio::runtime::Builder;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;
use zbus::message::Type as MsgType;
use zbus::{Connection, MatchRule, MessageStream};

fn emit(val: &Value) {
    emit_json(val);
}

pub(super) fn emit_error(msg: &str) {
    eprintln!("kdeconnect-bridge: {msg}");
    emit(&json!({ "t": "error", "msg": msg }));
}

fn spawn_bridge_stdin_reader(
    fd: libc::c_int,
    tx: mpsc::UnboundedSender<StdinEvent>,
) -> Option<StdinReaderGuard> {
    spawn_stdin_reader("kdeconnect-stdin", fd, DEFAULT_MAX_LINE_BYTES, move |ev| {
        let _ = tx.send(ev);
    })
}

/// Entrypoint for `lucid-rs kdeconnect-bridge`.
pub fn run_kdeconnect_bridge() -> i32 {
    lucid_core::die_with_parent();

    let Ok(rt) = Builder::new_current_thread().enable_all().build() else {
        return 1;
    };

    rt.block_on(async {
        let conn = match Connection::session().await {
            Ok(c) => c,
            Err(e) => {
                emit_error(&format!("cannot connect to session D-Bus: {e}"));
                return 1;
            }
        };

        let mut present = match call_at_result::<_, bool>(
            &conn,
            DBUS_DEST,
            DBUS_PATH,
            DBUS_DEST,
            "NameHasOwner",
            &(SERVICE,),
        )
        .await
        {
            Ok(v) => v,
            Err(e) => {
                emit_error(&format!("D-Bus NameHasOwner failed: {e}"));
                false
            }
        };
        if !present
            && try_call_at::<_, u32>(
                &conn,
                DBUS_DEST,
                DBUS_PATH,
                DBUS_DEST,
                "StartServiceByName",
                &(SERVICE, 0u32),
            )
            .await
            .is_some()
        {
            present = true;
        }

        let owner_rule = match MatchRule::builder()
            .msg_type(MsgType::Signal)
            .sender(DBUS_DEST)
            .interface(DBUS_DEST)
            .member("NameOwnerChanged")
            .path(DBUS_PATH)
            .arg(0, SERVICE)
            .build()
        {
            Ok(r) => r,
            Err(_) => return 1,
        };
        let kde_rule = match MatchRule::builder()
            .msg_type(MsgType::Signal)
            .sender(SERVICE)
            .build()
        {
            Ok(r) => r,
            Err(_) => return 1,
        };

        let Ok(mut owner_stream) = MessageStream::for_match_rule(owner_rule, &conn, None).await
        else {
            emit_error("failed to subscribe to KDE Connect D-Bus owner changes");
            return 1;
        };
        let Ok(mut kde_stream) = MessageStream::for_match_rule(kde_rule, &conn, None).await else {
            emit_error("failed to subscribe to KDE Connect D-Bus signals");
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

        let (schedule_tx, mut schedule_rx) = mpsc::unbounded_channel::<u64>();
        let (share_tx, mut share_rx) = mpsc::unbounded_channel::<(String, Vec<String>)>();
        let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel::<StdinEvent>();
        let _stdin_guard = spawn_bridge_stdin_reader(libc::STDIN_FILENO, stdin_tx);
        let mut schedule_open = true;
        let mut share_open = true;
        let stdin_open = _stdin_guard.is_some();
        let picking_files = Arc::new(AtomicBool::new(false));
        let mut deadline: Option<tokio::time::Instant> =
            Some(tokio::time::Instant::from_std(Instant::now() + Duration::from_millis(40)));
        let mut last_line: Option<String> = None;

        loop {
            let sleep_fut = async {
                match deadline {
                    Some(d) => tokio::time::sleep_until(d).await,
                    None => std::future::pending::<()>().await,
                }
            };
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
                _ = sleep_fut => {
                    deadline = None;
                    let snap = build_snapshot(&conn, present).await;
                    if let Ok(line) = serde_json::to_string(&snap)
                        && last_line.as_deref() != Some(line.as_str())
                    {
                        last_line = Some(line);
                        emit(&snap);
                    }
                }
                req_ms = schedule_rx.recv(), if schedule_open => {
                    match req_ms {
                        Some(ms) => {
                            deadline = Some(tokio::time::Instant::from_std(
                                Instant::now() + Duration::from_millis(ms),
                            ));
                        }
                        None => schedule_open = false,
                    }
                }
                share_ev = share_rx.recv(), if share_open => {
                    match share_ev {
                        Some((dev_id, uris)) => {
                            let count = uris.len();
                            match call_result::<_, ()>(
                                &conn,
                                &format!("{}/share", device_path(&dev_id)),
                                &plugin_iface("share"),
                                "shareUrls",
                                &(uris,),
                            )
                            .await
                            {
                                Ok(()) => emit(&json!({ "t": "sent", "id": dev_id, "count": count })),
                                Err(e) => emit_error(&format!("sharefiles: {e}")),
                            }
                        }
                        None => share_open = false,
                    }
                }
                item = owner_stream.next() => {
                    match item {
                        Some(Ok(msg)) => {
                            if let Ok((_, _, new_owner)) = msg.body().deserialize::<(String, String, String)>() {
                                present = !new_owner.is_empty();
                                deadline = Some(tokio::time::Instant::from_std(
                                    Instant::now() + Duration::from_millis(60),
                                ));
                            }
                        }
                        Some(Err(e)) => {
                            emit_error(&format!("D-Bus owner stream error: {e}"));
                            return 1;
                        }
                        None => return 1,
                    }
                }
                item = kde_stream.next() => {
                    match item {
                        Some(Ok(_)) => {
                            deadline = Some(tokio::time::Instant::from_std(
                                Instant::now() + Duration::from_millis(180),
                            ));
                        }
                        Some(Err(e)) => {
                            emit_error(&format!("D-Bus signal stream error: {e}"));
                            return 1;
                        }
                        None => return 1,
                    }
                }
                ev = stdin_rx.recv(), if stdin_open => {
                    match ev {
                        Some(StdinEvent::Line(trimmed)) => {
                            match serde_json::from_str::<Value>(&trimmed) {
                                Ok(msg) => {
                                    handle_cmd(&conn, &msg, &schedule_tx, &share_tx, &picking_files).await;
                                }
                                Err(e) => {
                                    eprintln!("kdeconnect-bridge: invalid JSON command: {e}");
                                }
                            }
                        }
                        Some(StdinEvent::Eof) | None => return 0,
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::actions::{PickFilesGuard, spawn_pick_files_with};
    use super::dbus::extract_node_children;
    use super::*;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::sync::atomic::Ordering;

    #[test]
    fn extracts_introspect_direct_children_only() {
        let xml = r#"<node><node name="battery"/><node name="sftp" /><node name="a/b"/></node>"#;
        assert_eq!(extract_node_children(xml), vec!["battery", "sftp"]);
    }

    #[test]
    fn pick_files_guard_blocks_reentrancy_and_resets_on_drop() {
        let picking = Arc::new(AtomicBool::new(false));
        assert!(
            picking
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        );
        let guard = PickFilesGuard(Arc::clone(&picking));
        assert!(
            picking
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
        );
        drop(guard);
        assert!(!picking.load(Ordering::SeqCst));
    }

    #[test]
    fn spawn_pick_files_timeout_kills_hung_child_and_releases_guard() {
        let rt = Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let picking = Arc::new(AtomicBool::new(false));
            let (share_tx, _share_rx) = mpsc::unbounded_channel();
            let mut cmd = tokio::process::Command::new("sleep");
            cmd.arg("10");

            let start = Instant::now();
            assert!(spawn_pick_files_with(
                "dev1".to_owned(),
                cmd,
                Duration::from_millis(40),
                share_tx,
                &picking,
            ));
            assert!(picking.load(Ordering::SeqCst));

            // Wait until guard is released after timeout kills child.
            while picking.load(Ordering::SeqCst) {
                assert!(start.elapsed() < Duration::from_secs(2));
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(!picking.load(Ordering::SeqCst));
        });
    }

    #[test]
    fn stdin_reader_shuts_down_without_eof_and_runtime_drop_does_not_hang() {
        let mut fds = [-1i32; 2];
        // SAFETY: `fds` is a valid 2-element stack array.
        assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
        let rfd = fds[0];
        // SAFETY: `fds[1]` is a newly opened pipe write fd owned here.
        let _keep_write_open = unsafe { OwnedFd::from_raw_fd(fds[1]) };

        let rt = Builder::new_current_thread().enable_all().build().unwrap();

        let start = Instant::now();
        rt.block_on(async move {
            let (tx, mut rx) = mpsc::unbounded_channel::<StdinEvent>();
            let _guard = spawn_bridge_stdin_reader(rfd, tx).expect("spawn stdin reader");
            let msg = b"{\"c\":\"refresh\"}\n";
            // SAFETY: `_keep_write_open` is valid and open.
            let wn = unsafe {
                libc::write(
                    _keep_write_open.as_raw_fd(),
                    msg.as_ptr().cast::<libc::c_void>(),
                    msg.len(),
                )
            };
            assert_eq!(wn, msg.len() as isize);
            let evt = tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .expect("received stdin line quickly")
                .expect("channel open");
            assert!(matches!(evt, StdinEvent::Line(ref s) if s == "{\"c\":\"refresh\"}"));
        });
        drop(rt);
        // SAFETY: `rfd` is owned here and closed once after reader thread joined.
        unsafe { libc::close(rfd) };
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
