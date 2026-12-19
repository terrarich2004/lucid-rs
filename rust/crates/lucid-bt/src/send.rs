//! BlueZ OBEX push file sender (`bt-send`).
//!
//! Runs detached from the shell (NO `die_with_parent()`), matching `bt-send.py`.
//! Avoids calling `Transfer1.Cancel` on active pushes (works around `bluez#323`
//! obexd crash) by removing the OBEX session via `Client1.RemoveSession`.

use crate::dbus_common::{
    NOTIFY, NOTIFY_PATH, NotificationSpec, OBEX, OBEX_PATH, PROPS, close_notification,
    send_notification,
};
use futures_util::StreamExt;
use lucid_core::dbus::{val_i64, val_str, val_str_list};
use lucid_core::{file_uri_to_path, human_size, markup_escape};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::runtime::Builder;
use tokio::signal::unix::{SignalKind, signal};
use zbus::message::Type as MsgType;
use zbus::{Connection, MatchRule, MessageStream, OwnedObjectPath, OwnedVariant, Variant};

const OBEX_CLIENT_IFACE: &str = "org.bluez.obex.Client1";
const OBEX_PUSH_IFACE: &str = "org.bluez.obex.ObjectPush1";
const OBEX_TRANSFER_IFACE: &str = "org.bluez.obex.Transfer1";
const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_CHOOSER_IFACE: &str = "org.freedesktop.portal.FileChooser";
const PORTAL_REQ_IFACE: &str = "org.freedesktop.portal.Request";
const DBUS_DEST: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const DBUS_IFACE: &str = "org.freedesktop.DBus";

const PAINT_MS: u64 = 400;
const CONNECT_TIMEOUT_SECS: u64 = 60;
const ZENITY_TIMEOUT_SECS: u64 = 300;
const TRANSFER_STALL_TIMEOUT_SECS: u64 = 180;
const TRANSFER_TOTAL_TIMEOUT_SECS: u64 = 3600;

fn abs_existing_files(raw: Vec<String>) -> Vec<String> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    let mut out = Vec::new();
    for item in raw {
        let p = Path::new(&item);
        let full = if p.is_absolute() {
            p.to_path_buf()
        } else {
            cwd.join(p)
        };
        if full.is_file() {
            out.push(full.to_string_lossy().into_owned());
        }
    }
    out
}

async fn pick_zenity(title: &str) -> Vec<String> {
    let mut cmd = tokio::process::Command::new("zenity");
    cmd.args([
        "--file-selection",
        "--multiple",
        "--separator=\n",
        &format!("--title={title}"),
    ])
    .stdin(Stdio::null())
    .stderr(Stdio::null())
    .kill_on_drop(true);
    let Ok(Ok(out)) =
        tokio::time::timeout(Duration::from_secs(ZENITY_TIMEOUT_SECS), cmd.output()).await
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .split('\n')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

async fn wait_portal_response<S>(mut stream: S, timeout: Duration) -> Option<Vec<String>>
where
    S: futures_util::Stream<Item = zbus::Result<zbus::Message>> + Unpin,
{
    let res = tokio::time::timeout(timeout, async {
        while let Some(item) = stream.next().await {
            let Ok(msg) = item else {
                break;
            };
            if let Ok((code, results)) = msg
                .body()
                .deserialize::<(u32, HashMap<String, OwnedVariant>)>()
            {
                if code != 0 {
                    return Some(Vec::new());
                }
                let uris = results.get("uris").map(val_str_list).unwrap_or_default();
                let paths = uris.iter().filter_map(|u| file_uri_to_path(u)).collect();
                return Some(paths);
            }
        }
        Some(Vec::new())
    })
    .await;
    match res {
        Ok(paths) => paths,
        Err(_) => {
            eprintln!("bt-send: portal file chooser timed out");
            Some(Vec::new())
        }
    }
}

async fn pick_portal(conn: &Connection, title: &str) -> Option<Vec<String>> {
    let uniq = conn.unique_name()?.as_str();
    let who = uniq.strip_prefix(':').unwrap_or(uniq).replace('.', "_");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() % 1_000_000)
        .unwrap_or(1);
    let token = format!("lucidbt{nanos}");
    let req_path = format!("/org/freedesktop/portal/desktop/request/{who}/{token}");

    let rule = MatchRule::builder()
        .msg_type(MsgType::Signal)
        .sender(PORTAL)
        .interface(PORTAL_REQ_IFACE)
        .member("Response")
        .path(req_path.as_str())
        .build()
        .ok()?;
    let stream = MessageStream::for_match_rule(rule, conn, None).await.ok()?;

    let mut opts: HashMap<&str, Variant<'_>> = HashMap::new();
    opts.insert("handle_token", Variant::from(token.as_str()));
    opts.insert("multiple", Variant::from(true));
    opts.insert("modal", Variant::from(false));

    let call = tokio::time::timeout(
        Duration::from_secs(10),
        conn.call_method(
            Some(PORTAL),
            PORTAL_PATH,
            Some(PORTAL_CHOOSER_IFACE),
            "OpenFile",
            &("", title, opts),
        ),
    )
    .await
    .ok()?
    .ok()?;
    let _req_handle: OwnedObjectPath = call.body().deserialize().ok()?;

    wait_portal_response(stream, Duration::from_secs(ZENITY_TIMEOUT_SECS)).await
}

struct Sender {
    conn: Connection,
    device: String,
    files: Vec<String>,
    index: usize,
    sent: Vec<String>,
    session: String,
    transfer: String,
    size: i64,
    done_bytes: i64,
    status: String,
    cancelled: bool,
    notif: u32,
    last_paint: Option<Instant>,
    painted: Option<(String, String, Option<i32>)>,
}

struct NotifyArgs<'a> {
    summary: &'a str,
    body: &'a str,
    actions: Vec<&'a str>,
    resident: bool,
    value: Option<i32>,
    expire: i32,
    keep: bool,
}

impl Sender {
    async fn notify(&mut self, args: NotifyArgs<'_>) {
        let mut hints: HashMap<&str, Variant<'_>> = HashMap::new();
        hints.insert("urgency", Variant::from(1u8));
        if args.resident {
            hints.insert("resident", Variant::from(true));
        }
        if let Some(v) = args.value {
            hints.insert("value", Variant::from(v));
        }
        let replaces = if args.keep { self.notif } else { 0 };
        let nid = send_notification(
            &self.conn,
            "bt-send",
            NotificationSpec {
                summary: args.summary,
                body: args.body,
                actions: &args.actions,
                hints,
                replace: replaces,
                expire: args.expire,
            },
        )
        .await;
        if nid != 0 && args.keep {
            self.notif = nid;
        }
    }

    async fn notify_final(&mut self, summary: &str, body: &str) {
        self.notify(NotifyArgs {
            summary,
            body,
            actions: Vec::new(),
            resident: false,
            value: None,
            expire: -1,
            keep: false,
        })
        .await;
    }

    async fn close_notif(&mut self) {
        if self.notif == 0 {
            return;
        }
        let nid = self.notif;
        self.notif = 0;
        close_notification(&self.conn, nid).await;
    }

    async fn live(&mut self, summary: &str, body: &str, value: Option<i32>) {
        let key = (summary.to_string(), body.to_string(), value);
        if self.notif != 0 && self.painted.as_ref() == Some(&key) {
            return;
        }
        self.painted = Some(key);
        self.notify(NotifyArgs {
            summary,
            body,
            actions: vec!["cancel", "Cancel"],
            resident: true,
            value,
            expire: 0,
            keep: true,
        })
        .await;
    }

    async fn paint(&mut self, force: bool) {
        let now = Instant::now();
        if !force
            && let Some(prev) = self.last_paint
            && now.duration_since(prev) < Duration::from_millis(PAINT_MS)
        {
            return;
        }
        self.last_paint = Some(now);
        let file_name = Path::new(&self.files[self.index])
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let name = markup_escape(file_name);
        let prefix = if self.files.len() > 1 {
            format!("File {} of {} · ", self.index + 1, self.files.len())
        } else {
            String::new()
        };
        if self.done_bytes == 0 {
            let summary = format!("Waiting for {} to accept", self.device);
            let body = format!("{prefix}{name}");
            self.live(&summary, &body, None).await;
            return;
        }
        let (value, line) = if self.size > 0 {
            let pct = ((i128::from(self.done_bytes) * 100) / i128::from(self.size)).min(100) as i32;
            let line = format!(
                "{} of {}",
                human_size(Some(self.done_bytes)),
                human_size(Some(self.size))
            );
            (Some(pct), line)
        } else {
            (None, human_size(Some(self.done_bytes)))
        };
        let summary = format!("Sending to {}", self.device);
        let body = format!("{prefix}{name} · {line}");
        self.live(&summary, &body, value).await;
    }

    async fn remove_session(&mut self) {
        if self.session.is_empty() {
            return;
        }
        let sess = std::mem::take(&mut self.session);
        if let Ok(obj_path) = zbus::ObjectPath::try_from(sess.as_str()) {
            let _ = tokio::time::timeout(
                Duration::from_secs(3),
                self.conn.call_method(
                    Some(OBEX),
                    OBEX_PATH,
                    Some(OBEX_CLIENT_IFACE),
                    "RemoveSession",
                    &(obj_path,),
                ),
            )
            .await;
        }
    }

    async fn finish(&mut self, failed: Option<&str>) {
        self.close_notif().await;
        let n = self.files.len();
        let dev_esc = markup_escape(&self.device);
        match failed {
            None => {
                let summary = if n == 1 {
                    let b = Path::new(&self.sent[0])
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("");
                    format!("Sent {b}")
                } else {
                    format!("Sent {n} files")
                };
                let body = format!("To {dev_esc}");
                self.notify_final(&summary, &body).await;
            }
            Some(_) if !self.sent.is_empty() => {
                let summary = format!("Sent {} of {n} files", self.sent.len());
                let body = format!("{dev_esc} declined the rest or stopped answering.");
                self.notify_final(&summary, &body).await;
            }
            Some(f) => {
                let b = Path::new(f)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("");
                let summary = format!("Couldn't send {b}");
                let body = format!("{dev_esc} declined it or stopped answering.");
                self.notify_final(&summary, &body).await;
            }
        }
        self.remove_session().await;
    }
}

fn dbus_error_name(err: &zbus::Error) -> &str {
    match err {
        zbus::Error::MethodError(name, _, _) => name.as_str(),
        _ => "",
    }
}

/// Entrypoint for `lucid-rs bt-send`.
pub fn run_bt_send(address: &str, name: &str, files: &[String]) -> i32 {
    let Ok(rt) = Builder::new_current_thread().enable_all().build() else {
        return 1;
    };

    rt.block_on(async move {
        let Ok(conn) = Connection::session().await else {
            return 1;
        };
        let device = if name.is_empty() { address } else { name };

        let picked = if files.is_empty() {
            let title = format!("Send to {device}");
            match pick_portal(&conn, &title).await {
                Some(p) => p,
                None => pick_zenity(&title).await,
            }
        } else {
            files.to_vec()
        };

        let valid_files = abs_existing_files(picked);
        if valid_files.is_empty() {
            return 0;
        }

        let Ok(notif_rule) = MatchRule::builder()
            .msg_type(MsgType::Signal)
            .sender(NOTIFY)
            .interface(NOTIFY)
            .path(NOTIFY_PATH)
            .build()
        else {
            return 1;
        };
        let Ok(obex_rule) = MatchRule::builder()
            .msg_type(MsgType::Signal)
            .sender(DBUS_DEST)
            .interface(DBUS_IFACE)
            .member("NameOwnerChanged")
            .path(DBUS_PATH)
            .arg(0, OBEX)
            .build()
        else {
            return 1;
        };

        let Ok(mut notif_stream) = MessageStream::for_match_rule(notif_rule, &conn, None).await
        else {
            return 1;
        };
        let Ok(mut obex_stream) = MessageStream::for_match_rule(obex_rule, &conn, None).await
        else {
            return 1;
        };

        let mut sender = Sender {
            conn: conn.clone(),
            device: device.to_string(),
            files: valid_files,
            index: 0,
            sent: Vec::new(),
            session: String::new(),
            transfer: String::new(),
            size: -1,
            done_bytes: 0,
            status: String::new(),
            cancelled: false,
            notif: 0,
            last_paint: None,
            painted: None,
        };

        let what = if sender.files.len() == 1 {
            let b = Path::new(&sender.files[0])
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            markup_escape(b)
        } else {
            markup_escape(&format!("{} files", sender.files.len()))
        };
        let summary = format!("Connecting to {}…", sender.device);
        sender.live(&summary, &what, None).await;

        let Ok(mut sigterm) = signal(SignalKind::terminate()) else {
            return 1;
        };
        let Ok(mut sigint) = signal(SignalKind::interrupt()) else {
            return 1;
        };
        let mut sigterm_open = true;
        let mut sigint_open = true;
        let mut notif_open = true;
        let mut obex_open = true;

        let mut sess_opts: HashMap<&str, Variant<'_>> = HashMap::new();
        sess_opts.insert("Target", Variant::from("opp"));
        let sess_args = (address, sess_opts);
        let session_fut = tokio::time::timeout(
            Duration::from_secs(CONNECT_TIMEOUT_SECS),
            conn.call_method(
                Some(OBEX),
                OBEX_PATH,
                Some(OBEX_CLIENT_IFACE),
                "CreateSession",
                &sess_args,
            ),
        );
        tokio::pin!(session_fut);

        let session_path = loop {
            tokio::select! {
                res = sigterm.recv(), if sigterm_open => {
                    match res {
                        Some(()) => {
                            sender.cancelled = true;
                            sender.close_notif().await;
                            return 0;
                        }
                        None => sigterm_open = false,
                    }
                }
                res = sigint.recv(), if sigint_open => {
                    match res {
                        Some(()) => {
                            sender.cancelled = true;
                            sender.close_notif().await;
                            return 0;
                        }
                        None => sigint_open = false,
                    }
                }
                item = notif_stream.next(), if notif_open => {
                    match item {
                        Some(Ok(msg)) => {
                            let hdr = msg.header();
                            let member = hdr.member().map(|m| m.as_str()).unwrap_or("");
                            if member == "ActionInvoked"
                                && let Ok((nid, key)) = msg.body().deserialize::<(u32, String)>()
                                && nid == sender.notif && key == "cancel"
                            {
                                sender.cancelled = true;
                                sender.close_notif().await;
                                return 0;
                            } else if member == "NotificationClosed"
                                && let Ok((nid, _)) = msg.body().deserialize::<(u32, u32)>()
                                && nid == sender.notif
                            {
                                sender.notif = 0;
                                sender.painted = None;
                            }
                        }
                        Some(Err(_)) | None => {
                            notif_open = false;
                        }
                    }
                }
                res = &mut session_fut => {
                    match res {
                        Ok(Ok(reply)) => {
                            let Ok(p) = reply.body().deserialize::<OwnedObjectPath>() else {
                                sender.close_notif().await;
                                return 1;
                            };
                            break p.as_str().to_owned();
                        }
                        Ok(Err(e)) => {
                            let err_name = dbus_error_name(&e);
                            sender.close_notif().await;
                            if matches!(
                                err_name,
                                "org.freedesktop.DBus.Error.ServiceUnknown"
                                    | "org.freedesktop.DBus.Error.NameHasNoOwner"
                            ) {
                                sender
                                    .notify_final(
                                        "Can't send over Bluetooth",
                                        "Sending files needs bluez-obex.",
                                    )
                                    .await;
                            } else {
                                let sum = format!("Couldn't reach {}", sender.device);
                                sender
                                    .notify_final(
                                        &sum,
                                        "Check that its Bluetooth is on and that it is close by.",
                                    )
                                    .await;
                            }
                            return 0;
                        }
                        Err(_) => {
                            sender.close_notif().await;
                            let sum = format!("Couldn't reach {}", sender.device);
                            sender
                                .notify_final(
                                    &sum,
                                    "Check that its Bluetooth is on and that it is close by.",
                                )
                                .await;
                            return 0;
                        }
                    }
                }
            }
        };

        sender.session = session_path;
        if sender.cancelled {
            sender.remove_session().await;
            return 0;
        }

        while sender.index < sender.files.len() {
            let path = sender.files[sender.index].clone();
            sender.size = -1;
            sender.done_bytes = 0;
            sender.status = "queued".to_string();

            let Ok(sess_obj) = zbus::ObjectPath::try_from(sender.session.as_str()) else {
                sender.finish(Some(&path)).await;
                return 0;
            };
            let send_res = tokio::time::timeout(
                Duration::from_secs(10),
                conn.call_method(
                    Some(OBEX),
                    sess_obj,
                    Some(OBEX_PUSH_IFACE),
                    "SendFile",
                    &(path.as_str(),),
                ),
            )
            .await;

            let (tpath, tprops) = match send_res {
                Ok(Ok(reply)) => match reply
                    .body()
                    .deserialize::<(OwnedObjectPath, HashMap<String, OwnedVariant>)>()
                {
                    Ok(v) => v,
                    Err(_) => {
                        sender.finish(Some(&path)).await;
                        return 0;
                    }
                },
                _ => {
                    sender.finish(Some(&path)).await;
                    return 0;
                }
            };
            sender.transfer = tpath.as_str().to_owned();
            if let Some(sz) = tprops.get("Size").and_then(val_i64)
                && sz > 0
            {
                sender.size = sz;
            }

            let Ok(t_rule) = MatchRule::builder()
                .msg_type(MsgType::Signal)
                .sender(OBEX)
                .interface(PROPS)
                .member("PropertiesChanged")
                .path(sender.transfer.as_str())
                .build()
            else {
                sender.finish(Some(&path)).await;
                return 0;
            };
            let Ok(mut t_stream) = MessageStream::for_match_rule(t_rule, &conn, None).await else {
                sender.finish(Some(&path)).await;
                return 0;
            };

            // Read current state in case transfer progressed before signal subscription settled.
            if let Ok(t_obj) = zbus::ObjectPath::try_from(sender.transfer.as_str())
                && let Ok(Ok(all_reply)) = tokio::time::timeout(
                    Duration::from_secs(3),
                    conn.call_method(
                        Some(OBEX),
                        t_obj,
                        Some(PROPS),
                        "GetAll",
                        &(OBEX_TRANSFER_IFACE,),
                    ),
                )
                .await
                && let Ok(props) = all_reply.body().deserialize::<HashMap<String, OwnedVariant>>()
            {
                if let Some(sz) = props.get("Size").and_then(val_i64)
                    && sz > 0
                {
                    sender.size = sz;
                }
                if let Some(done) = props.get("Transferred").and_then(val_i64) {
                    sender.done_bytes = done;
                }
                if let Some(st) = props.get("Status").and_then(val_str) {
                    sender.status = st;
                }
            }

            if sender.status == "complete" {
                sender.transfer.clear();
                sender.sent.push(path);
                sender.index += 1;
                continue;
            } else if sender.status == "error" {
                sender.transfer.clear();
                sender.finish(Some(&path)).await;
                return 0;
            }
            sender.paint(true).await;

            let mut stall_deadline =
                tokio::time::Instant::now() + Duration::from_secs(TRANSFER_STALL_TIMEOUT_SECS);
            let total_deadline =
                tokio::time::Instant::now() + Duration::from_secs(TRANSFER_TOTAL_TIMEOUT_SECS);

            let transfer_ok = loop {
                tokio::select! {
                    res = sigterm.recv(), if sigterm_open => {
                        match res {
                            Some(()) => {
                                sender.cancelled = true;
                                sender.close_notif().await;
                                sender.remove_session().await;
                                return 0;
                            }
                            None => sigterm_open = false,
                        }
                    }
                    res = sigint.recv(), if sigint_open => {
                        match res {
                            Some(()) => {
                                sender.cancelled = true;
                                sender.close_notif().await;
                                sender.remove_session().await;
                                return 0;
                            }
                            None => sigint_open = false,
                        }
                    }
                    item = notif_stream.next(), if notif_open => {
                        match item {
                            Some(Ok(msg)) => {
                                let hdr = msg.header();
                                let member = hdr.member().map(|m| m.as_str()).unwrap_or("");
                                if member == "ActionInvoked"
                                    && let Ok((nid, key)) = msg.body().deserialize::<(u32, String)>()
                                    && nid == sender.notif && key == "cancel"
                                {
                                    sender.cancelled = true;
                                    sender.close_notif().await;
                                    sender.remove_session().await;
                                    return 0;
                                } else if member == "NotificationClosed"
                                    && let Ok((nid, _)) = msg.body().deserialize::<(u32, u32)>()
                                    && nid == sender.notif
                                {
                                    sender.notif = 0;
                                    sender.painted = None;
                                }
                            }
                            Some(Err(_)) | None => {
                                notif_open = false;
                            }
                        }
                    }
                    item = obex_stream.next(), if obex_open => {
                        match item {
                            Some(Ok(msg)) => {
                                if let Ok((_name, _old, new_owner)) = msg.body().deserialize::<(String, String, String)>()
                                    && new_owner.is_empty()
                                {
                                    sender.session.clear();
                                    sender.transfer.clear();
                                    if sender.cancelled {
                                        sender.close_notif().await;
                                    } else {
                                        sender.finish(Some(&path)).await;
                                    }
                                    return 0;
                                }
                            }
                            Some(Err(_)) | None => {
                                obex_open = false;
                            }
                        }
                    }
                    () = tokio::time::sleep_until(stall_deadline) => {
                        eprintln!("bt-send: transfer stalled after {TRANSFER_STALL_TIMEOUT_SECS}s");
                        break false;
                    }
                    () = tokio::time::sleep_until(total_deadline) => {
                        eprintln!("bt-send: transfer timed out after {TRANSFER_TOTAL_TIMEOUT_SECS}s");
                        break false;
                    }
                    item = t_stream.next() => {
                        let Some(Ok(msg)) = item else {
                            break false;
                        };
                        if let Ok((iface, changed, _inv)) = msg.body().deserialize::<(String, HashMap<String, OwnedVariant>, Vec<String>)>()
                            && iface == OBEX_TRANSFER_IFACE
                        {
                            if let Some(sz) = changed.get("Size").and_then(val_i64)
                                && sz > 0
                            {
                                sender.size = sz;
                            }
                            let mut progressed = false;
                            if let Some(done) = changed.get("Transferred").and_then(val_i64) {
                                if done != sender.done_bytes {
                                    progressed = true;
                                }
                                sender.done_bytes = done;
                            }
                            let mut status_changed = false;
                            if let Some(st) = changed.get("Status").and_then(val_str) {
                                if st != sender.status {
                                    progressed = true;
                                }
                                sender.status = st;
                                status_changed = true;
                            }
                            if progressed {
                                stall_deadline = tokio::time::Instant::now()
                                    + Duration::from_secs(TRANSFER_STALL_TIMEOUT_SECS);
                            }
                            if sender.status == "complete" {
                                break true;
                            }
                            if sender.status == "error" {
                                break false;
                            }
                            sender.paint(status_changed).await;
                        }
                    }
                }
            };

            sender.transfer.clear();
            if sender.cancelled {
                sender.close_notif().await;
                sender.remove_session().await;
                return 0;
            }
            if !transfer_ok {
                sender.finish(Some(&path)).await;
                return 0;
            }
            sender.sent.push(path);
            sender.index += 1;
        }

        sender.finish(None).await;
        0
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_and_percent_decode() {
        assert_eq!(
            file_uri_to_path("file:///home/user/a%20b/c%25d.png").as_deref(),
            Some("/home/user/a b/c%d.png")
        );
        assert_eq!(file_uri_to_path("https://example.com"), None);
    }

    #[test]
    fn portal_wait_times_out_cleanly_when_stream_stalls() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let pending = futures_util::stream::pending::<zbus::Result<zbus::Message>>();
            let start = Instant::now();
            let res = wait_portal_response(pending, Duration::from_millis(30)).await;
            assert_eq!(res, Some(Vec::new()));
            assert!(start.elapsed() < Duration::from_secs(1));
        });
    }
}
