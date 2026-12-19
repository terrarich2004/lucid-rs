//! BlueZ OBEX push file receiver agent (`bt-receive`).

mod batch;
mod transfer;

use crate::dbus_common::{NOTIFY, NOTIFY_PATH, OBEX};
use batch::Receiver;
use futures_util::{Stream, StreamExt};
use lucid_core::die_with_parent;
use lucid_core::stdin_ndjson::{
    DEFAULT_MAX_LINE_BYTES, StdinEvent, StdinReaderGuard, spawn_stdin_reader,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use tokio::sync::{mpsc, oneshot};
use transfer::{ObexAgentIface, ObexError};
use zbus::message::Type as MsgType;
use zbus::{Connection, MatchRule, Message, MessageStream, OwnedVariant};

pub(super) const AGENT_PATH: &str = "/org/lucid/obex/agent";
pub(super) const STAGE_DIR: &str = "lucid-bluetooth";
pub(super) const BATCH_GRACE_MS: u64 = 2500;
pub(super) const PAINT_MS: u64 = 400;

#[derive(Deserialize)]
struct StdinCmd {
    cmd: Option<String>,
    folder: Option<String>,
    #[serde(rename = "autoPaired")]
    auto_paired: Option<bool>,
    file: Option<String>,
}

enum Evt {
    AuthorizePush {
        sender: String,
        transfer: String,
        reply: oneshot::Sender<Result<String, ObexError>>,
    },
    AgentCancel,
    AgentRelease,
    ObexAppeared(String),
    ObexVanished,
    RegisterDone(Result<(), (String, String)>),
    RetryTimer,
    ActionInvoked(u32, String),
    NotificationClosed(u32, u32),
    TransferProps {
        session: String,
        transfer: String,
        changed: HashMap<String, OwnedVariant>,
    },
    FinishTimer {
        session: String,
        seq: u64,
    },
    DropTimer {
        session: String,
        seq: u64,
    },
    StdinCommand(StdinCmd),
    StreamError(String),
    Shutdown,
}

fn spawn_receive_stdin_reader(
    fd: libc::c_int,
    tx: mpsc::UnboundedSender<Evt>,
) -> Option<StdinReaderGuard> {
    spawn_stdin_reader(
        "bt-receive-stdin",
        fd,
        DEFAULT_MAX_LINE_BYTES,
        move |ev| match ev {
            StdinEvent::Line(trimmed) => {
                if let Ok(cmd) = serde_json::from_str::<StdinCmd>(&trimmed) {
                    let _ = tx.send(Evt::StdinCommand(cmd));
                }
            }
            StdinEvent::Eof => {
                let _ = tx.send(Evt::Shutdown);
            }
        },
    )
}

async fn forward_action_stream<S>(mut stream: S, tx: mpsc::UnboundedSender<Evt>)
where
    S: Stream<Item = zbus::Result<Message>> + Unpin,
{
    while let Some(item) = stream.next().await {
        match item {
            Ok(msg) => {
                if let Ok((nid, key)) = msg.body().deserialize::<(u32, String)>() {
                    let _ = tx.send(Evt::ActionInvoked(nid, key));
                }
            }
            Err(e) => {
                let _ = tx.send(Evt::StreamError(format!(
                    "notification action stream error: {e}"
                )));
                return;
            }
        }
    }
    let _ = tx.send(Evt::Shutdown);
}

async fn forward_closed_stream<S>(mut stream: S, tx: mpsc::UnboundedSender<Evt>)
where
    S: Stream<Item = zbus::Result<Message>> + Unpin,
{
    while let Some(item) = stream.next().await {
        match item {
            Ok(msg) => {
                if let Ok((nid, reason)) = msg.body().deserialize::<(u32, u32)>() {
                    let _ = tx.send(Evt::NotificationClosed(nid, reason));
                }
            }
            Err(e) => {
                let _ = tx.send(Evt::StreamError(format!(
                    "notification close stream error: {e}"
                )));
                return;
            }
        }
    }
    let _ = tx.send(Evt::Shutdown);
}

async fn forward_name_stream<S>(mut stream: S, tx: mpsc::UnboundedSender<Evt>)
where
    S: Stream<Item = zbus::Result<Message>> + Unpin,
{
    while let Some(item) = stream.next().await {
        match item {
            Ok(msg) => {
                if let Ok((name, _old, new_owner)) =
                    msg.body().deserialize::<(String, String, String)>()
                    && name == OBEX
                {
                    if new_owner.is_empty() {
                        let _ = tx.send(Evt::ObexVanished);
                    } else {
                        let _ = tx.send(Evt::ObexAppeared(new_owner));
                    }
                }
            }
            Err(e) => {
                let _ = tx.send(Evt::StreamError(format!("obex owner stream error: {e}")));
                return;
            }
        }
    }
    let _ = tx.send(Evt::Shutdown);
}

async fn run_async() -> i32 {
    let Ok(bus) = Connection::session().await else {
        return 1;
    };
    let sysbus = Connection::system().await.ok();

    let (tx, mut rx) = mpsc::unbounded_channel::<Evt>();
    let iface = ObexAgentIface { tx: tx.clone() };
    if bus.object_server().at(AGENT_PATH, iface).await.is_err() {
        return 1;
    }

    let action_rule = MatchRule::builder()
        .msg_type(MsgType::Signal)
        .sender(NOTIFY)
        .interface(NOTIFY)
        .member("ActionInvoked")
        .path(NOTIFY_PATH)
        .build();
    let closed_rule = MatchRule::builder()
        .msg_type(MsgType::Signal)
        .sender(NOTIFY)
        .interface(NOTIFY)
        .member("NotificationClosed")
        .path(NOTIFY_PATH)
        .build();
    let name_rule = MatchRule::builder()
        .msg_type(MsgType::Signal)
        .sender("org.freedesktop.DBus")
        .interface("org.freedesktop.DBus")
        .member("NameOwnerChanged")
        .path("/org/freedesktop/DBus")
        .arg(0, OBEX)
        .build();

    let (Ok(action_rule), Ok(closed_rule), Ok(name_rule)) = (action_rule, closed_rule, name_rule)
    else {
        return 1;
    };

    let (Ok(action_stream), Ok(closed_stream), Ok(name_stream)) = (
        MessageStream::for_match_rule(action_rule, &bus, None).await,
        MessageStream::for_match_rule(closed_rule, &bus, None).await,
        MessageStream::for_match_rule(name_rule, &bus, None).await,
    ) else {
        return 1;
    };

    // Spawn notification & obex watcher forwarders
    tokio::spawn(forward_action_stream(action_stream, tx.clone()));
    tokio::spawn(forward_closed_stream(closed_stream, tx.clone()));
    tokio::spawn(forward_name_stream(name_stream, tx.clone()));

    // Spawn bounded poll-based stdin NDJSON reader (avoids tokio::io::stdin() Runtime::drop hang)
    let _stdin_guard = spawn_receive_stdin_reader(libc::STDIN_FILENO, tx.clone());

    // Spawn signal listeners
    let tx_sig = tx.clone();
    tokio::spawn(async move {
        let mut st = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        let mut si = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok();
        tokio::select! {
            _ = async { if let Some(ref mut s) = st { s.recv().await; } else { std::future::pending::<()>().await; } } => {}
            _ = async { if let Some(ref mut s) = si { s.recv().await; } else { std::future::pending::<()>().await; } } => {}
        }
        let _ = tx_sig.send(Evt::Shutdown);
    });

    let mut receiver = Receiver::new(bus.clone(), sysbus, tx);

    // Initial org.bluez.obex owner probe
    match bus
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "GetNameOwner",
            &(OBEX,),
        )
        .await
    {
        Ok(msg) => {
            if let Ok(owner) = msg.body().deserialize::<String>()
                && !owner.is_empty()
            {
                receiver.on_obex_appeared(owner);
            } else {
                receiver.on_obex_vanished().await;
            }
        }
        Err(_) => {
            receiver.on_obex_vanished().await;
        }
    }

    while let Some(evt) = rx.recv().await {
        match evt {
            Evt::AuthorizePush {
                sender,
                transfer,
                reply,
            } => {
                receiver.handle_authorize(sender, transfer, reply).await;
            }
            Evt::AgentCancel => receiver.on_agent_cancel().await,
            Evt::AgentRelease => {
                receiver.registered.store(false, Ordering::Relaxed);
                receiver.report("taken", "");
            }
            Evt::ObexAppeared(owner) => receiver.on_obex_appeared(owner),
            Evt::ObexVanished => receiver.on_obex_vanished().await,
            Evt::RegisterDone(res) => receiver.handle_register_done(res),
            Evt::RetryTimer => receiver.start_register(),
            Evt::ActionInvoked(nid, key) => receiver.on_action(nid, &key).await,
            Evt::NotificationClosed(nid, reason) => receiver.on_closed(nid, reason).await,
            Evt::TransferProps {
                session,
                transfer,
                changed,
            } => {
                receiver
                    .on_transfer_props(&session, &transfer, changed)
                    .await;
            }
            Evt::FinishTimer { session, seq } => {
                if receiver
                    .batches
                    .get(&session)
                    .is_some_and(|b| b.finish_seq == seq)
                {
                    receiver.finish(&session).await;
                }
            }
            Evt::DropTimer { session, seq } => {
                if receiver
                    .batches
                    .get(&session)
                    .is_some_and(|b| b.drop_seq == seq && b.transfer.is_none())
                {
                    receiver.prune_notif_for_session(&session);
                    receiver.batches.remove(&session);
                }
            }
            Evt::StdinCommand(cmd) => match cmd.cmd.as_deref() {
                Some("config") => {
                    receiver.folder = cmd.folder.unwrap_or_default();
                    receiver.auto_paired = cmd.auto_paired.unwrap_or(false);
                }
                Some("show") => {
                    if let Some(f) = cmd.file
                        && !f.is_empty()
                    {
                        receiver.show_in_folder(&[f]).await;
                    }
                }
                Some("quit") => {
                    receiver.shutdown().await;
                    return 0;
                }
                _ => {}
            },
            Evt::StreamError(msg) => {
                eprintln!("bt-receive: {msg}");
                receiver.report("error", &msg);
                receiver.shutdown().await;
                return 1;
            }
            Evt::Shutdown => {
                receiver.shutdown().await;
                return 0;
            }
        }
    }
    0
}

/// Entrypoint for `lucid-rs bt-receive`.
pub fn run_receive() -> i32 {
    die_with_parent();
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return 1;
    };
    rt.block_on(run_async())
}

#[cfg(test)]
mod tests {
    use super::batch::Batch;
    use super::transfer::{
        TMP_COPY_SEQ, calc_progress_pct, copy_atomic_and_remove, is_authorized_obex_sender,
        next_stage_dir,
    };
    use super::*;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::time::{Duration, Instant};

    #[test]
    fn obex_owner_fails_closed() {
        assert!(!is_authorized_obex_sender("", ":1.42"));
        assert!(!is_authorized_obex_sender("", ""));
        assert!(!is_authorized_obex_sender(":1.10", ":1.11"));
        assert!(!is_authorized_obex_sender(":1.10", ""));
        assert!(is_authorized_obex_sender(":1.10", ":1.10"));
    }

    #[test]
    fn progress_pct_uses_i128_without_overflow() {
        // Large sizes near i64::MAX must not overflow i64 * 100.
        let size = i64::MAX - 1;
        let half = size / 2;
        assert_eq!(calc_progress_pct(half, size), Some(50));
        assert_eq!(calc_progress_pct(i64::MAX / 2, i64::MAX), Some(49));
        assert_eq!(calc_progress_pct(i64::MAX, i64::MAX), Some(100));
        assert_eq!(calc_progress_pct(0, i64::MAX), Some(0));
        assert_eq!(calc_progress_pct(100, -1), None);
        assert_eq!(calc_progress_pct(100, 0), None);
    }

    #[test]
    fn stage_dir_uses_monotonic_counter() {
        let d1 = next_stage_dir("/tmp/stage", 123, 1);
        let d2 = next_stage_dir("/tmp/stage", 123, 2);
        assert_ne!(d1, d2);
        assert!(d1.ends_with("-123-1"));
        assert!(d2.ends_with("-123-2"));
    }

    #[test]
    fn atomic_copy_and_batch_drop_cleanup() {
        let tmp = std::env::temp_dir().join(format!(
            "lucid-bt-recv-test-{}-{}",
            std::process::id(),
            TMP_COPY_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let stage_dir = tmp.join("stage-1");
        let dest_dir = tmp.join("dest");
        std::fs::create_dir_all(&stage_dir).unwrap();
        std::fs::create_dir_all(&dest_dir).unwrap();

        let src = stage_dir.join("hello.txt");
        let dst = dest_dir.join("hello.txt");
        std::fs::write(&src, b"payload-123").unwrap();
        copy_atomic_and_remove(&src, &dst).unwrap();
        assert!(!src.exists());
        assert_eq!(std::fs::read(&dst).unwrap(), b"payload-123");

        // Verify Batch::drop cleans up leftover staging file and directory.
        let orphan = stage_dir.join("orphan.bin");
        std::fs::write(&orphan, b"leftover").unwrap();
        {
            let mut b = Batch::new("Phone".to_owned(), false);
            b.stage = orphan.to_string_lossy().into_owned();
        }
        assert!(!orphan.exists());
        assert!(!stage_dir.exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn stdin_reader_shuts_down_without_eof_and_runtime_drop_does_not_hang() {
        let mut fds = [-1i32; 2];
        // SAFETY: `fds` is a valid 2-element stack array.
        assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
        let rfd = fds[0];
        // SAFETY: `fds[1]` is a newly opened pipe write fd owned here.
        let _keep_write_open = unsafe { OwnedFd::from_raw_fd(fds[1]) };

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let start = Instant::now();
        rt.block_on(async move {
            let (tx, mut rx) = mpsc::unbounded_channel::<Evt>();
            let _guard = spawn_receive_stdin_reader(rfd, tx).expect("spawn stdin reader");
            // Write one command, keep pipe open (no EOF), then drop guard & runtime.
            let msg = b"{\"cmd\":\"config\",\"folder\":\"/tmp\",\"autoPaired\":true}\n";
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
                .expect("received command quickly")
                .expect("channel open");
            assert!(matches!(evt, Evt::StdinCommand(_)));
        });
        drop(rt);
        // SAFETY: `rfd` is owned here and closed once after reader thread joined.
        unsafe { libc::close(rfd) };
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn stdin_reader_drops_oversized_line_and_continues() {
        let mut fds = [-1i32; 2];
        // SAFETY: `fds` is a valid 2-element stack array.
        assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
        let rfd = fds[0];
        let wfd = fds[1];

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        rt.block_on(async move {
            let (tx, mut rx) = mpsc::unbounded_channel::<Evt>();
            let _guard = spawn_receive_stdin_reader(rfd, tx).expect("spawn stdin reader");

            let writer = std::thread::spawn(move || {
                // Write a >1 MiB line, then a valid command, then close write end.
                let chunk = vec![b'a'; 65_536];
                for _ in 0..17 {
                    let mut written = 0;
                    while written < chunk.len() {
                        // SAFETY: `wfd` is open and `chunk` is valid.
                        let n = unsafe {
                            libc::write(
                                wfd,
                                chunk[written..].as_ptr().cast::<libc::c_void>(),
                                chunk.len() - written,
                            )
                        };
                        assert!(n > 0);
                        written += n as usize;
                    }
                }
                let tail = b"\n{\"cmd\":\"quit\"}\n";
                // SAFETY: `wfd` is open and `tail` is valid.
                let n =
                    unsafe { libc::write(wfd, tail.as_ptr().cast::<libc::c_void>(), tail.len()) };
                assert_eq!(n, tail.len() as isize);
                // SAFETY: `wfd` is closed once here.
                unsafe { libc::close(wfd) };
            });

            let first = tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .expect("command arrives promptly")
                .expect("channel open");
            assert!(matches!(
                first,
                Evt::StdinCommand(StdinCmd { cmd: Some(ref c), .. }) if c == "quit"
            ));
            let second = tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .expect("eof arrives promptly")
                .expect("channel open");
            assert!(matches!(second, Evt::Shutdown));
            writer.join().unwrap();
        });
        // SAFETY: `rfd` is closed after guard drop joins reader thread.
        unsafe { libc::close(rfd) };
    }

    #[test]
    fn forwarded_streams_send_shutdown_on_close_and_error_on_err() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        rt.block_on(async {
            // Closed streams send Evt::Shutdown (never silent exit leaving rx hung)
            for case in 0..3 {
                let (tx, mut rx) = mpsc::unbounded_channel::<Evt>();
                let empty = futures_util::stream::empty::<zbus::Result<Message>>();
                match case {
                    0 => tokio::spawn(forward_action_stream(empty, tx)),
                    1 => tokio::spawn(forward_closed_stream(empty, tx)),
                    _ => tokio::spawn(forward_name_stream(empty, tx)),
                };
                let evt = tokio::time::timeout(Duration::from_secs(1), rx.recv())
                    .await
                    .expect("closed stream must wake receiver")
                    .expect("channel open");
                assert!(matches!(evt, Evt::Shutdown));
            }

            // Errored streams send Evt::StreamError
            for case in 0..3 {
                let (tx, mut rx) = mpsc::unbounded_channel::<Evt>();
                let err_stream = futures_util::stream::iter([Err(zbus::Error::Failure(
                    "stream broken".to_owned(),
                ))]);
                match case {
                    0 => tokio::spawn(forward_action_stream(err_stream, tx)),
                    1 => tokio::spawn(forward_closed_stream(err_stream, tx)),
                    _ => tokio::spawn(forward_name_stream(err_stream, tx)),
                };
                let evt = tokio::time::timeout(Duration::from_secs(1), rx.recv())
                    .await
                    .expect("errored stream must wake receiver")
                    .expect("channel open");
                assert!(matches!(evt, Evt::StreamError(_)));
            }
        });
    }
}
