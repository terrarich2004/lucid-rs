use super::dbus::{
    DAEMON_IFACE, DAEMON_PATH, DEVICE_IFACE, PROPS_IFACE, call_number, call_result,
    call_str_number, device_path, plugin_iface, set_number, set_prop,
};
use super::emit_error;
use lucid_core::{home_dir, path_to_file_uri};
use serde_json::Value;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;
use zbus::{Connection, Variant as ZValue};

const PICK_FILES_TIMEOUT: Duration = Duration::from_secs(300);

pub(super) struct PickFilesGuard(pub(super) Arc<AtomicBool>);

impl Drop for PickFilesGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

async fn run_picker_cmd_with_timeout(
    cmd: &mut tokio::process::Command,
    timeout: Duration,
) -> Result<std::process::Output, String> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("file chooser failed to start: {e}"))?;

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let res = tokio::time::timeout(timeout, async {
        let mut stdout_buf = Vec::new();
        let mut stderr_buf = Vec::new();
        let out_fut = async {
            if let Some(ref mut p) = stdout_pipe {
                let _ = p.read_to_end(&mut stdout_buf).await;
            }
        };
        let err_fut = async {
            if let Some(ref mut p) = stderr_pipe {
                let _ = p.read_to_end(&mut stderr_buf).await;
            }
        };
        let ((), (), status_res) = tokio::join!(out_fut, err_fut, child.wait());
        let status = status_res.map_err(|e| format!("file chooser wait failed: {e}"))?;
        Ok::<_, String>(std::process::Output {
            status,
            stdout: stdout_buf,
            stderr: stderr_buf,
        })
    })
    .await;

    match res {
        Ok(inner) => inner,
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err("file chooser timed out".to_owned())
        }
    }
}

pub(super) fn spawn_pick_files_with(
    dev_id: String,
    mut cmd: tokio::process::Command,
    timeout: Duration,
    share_tx: mpsc::UnboundedSender<(String, Vec<String>)>,
    picking: &Arc<AtomicBool>,
) -> bool {
    if picking
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return false;
    }
    let picking_clone = Arc::clone(picking);
    tokio::spawn(async move {
        let _guard = PickFilesGuard(picking_clone);
        let res = match run_picker_cmd_with_timeout(&mut cmd, timeout).await {
            Ok(r) => r,
            Err(msg) => {
                emit_error(&msg);
                return;
            }
        };
        if !res.status.success() {
            // Exit code 1 indicates user cancelled the dialog.
            if res.status.code() != Some(1) {
                let stderr = String::from_utf8_lossy(&res.stderr).trim().to_owned();
                if stderr.is_empty() {
                    emit_error(&format!("file chooser failed ({})", res.status));
                } else {
                    emit_error(&format!("file chooser failed: {stderr}"));
                }
            }
            return;
        }
        let uris: Vec<String> = String::from_utf8_lossy(&res.stdout)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(|p| {
                if p.starts_with("file://") {
                    p.to_owned()
                } else {
                    path_to_file_uri(p)
                }
            })
            .collect();
        if !uris.is_empty() {
            let _ = share_tx.send((dev_id, uris));
        }
    });
    true
}

fn spawn_pick_files(
    dev_id: String,
    title: String,
    share_tx: mpsc::UnboundedSender<(String, Vec<String>)>,
    picking: &Arc<AtomicBool>,
) -> bool {
    let rust_bin = home_dir().join(".local/bin/lucid-rs");
    let py_pick = home_dir().join(".config/quickshell/lucidprefs/pickfile.py");
    let cmd = if lucid_core::is_executable_file(&rust_bin) {
        let mut c = tokio::process::Command::new(&rust_bin);
        c.args(["pickfile", "--multiple", "--title", &title]);
        c
    } else {
        let mut c = tokio::process::Command::new("python3");
        c.arg(&py_pick).args(["--multiple", "--title", &title]);
        c
    };
    spawn_pick_files_with(dev_id, cmd, PICK_FILES_TIMEOUT, share_tx, picking)
}

fn is_valid_dev_id(dev_id: &str) -> bool {
    !dev_id.is_empty() && !dev_id.contains('/') && !dev_id.contains("..")
}

fn report_cmd_err(cmd: &str, res: Result<(), String>) {
    if let Err(err) = res {
        emit_error(&format!("{cmd}: {err}"));
    }
}

pub(super) async fn handle_cmd(
    conn: &Connection,
    msg: &Value,
    schedule_tx: &mpsc::UnboundedSender<u64>,
    share_tx: &mpsc::UnboundedSender<(String, Vec<String>)>,
    picking_files: &Arc<AtomicBool>,
) {
    let c = msg.get("c").and_then(|v| v.as_str()).unwrap_or("");
    let dev_id = msg.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let str_arg = |k: &str| msg.get(k).and_then(|v| v.as_str()).unwrap_or("").to_owned();
    let i64_arg = |k: &str, d: i64| msg.get(k).and_then(|v| v.as_i64()).unwrap_or(d);
    let bool_arg = |k: &str, d: bool| msg.get(k).and_then(|v| v.as_bool()).unwrap_or(d);

    match c {
        "refresh" => {
            let _ = schedule_tx.send(10);
            return;
        }
        "rescan" => {
            report_cmd_err(
                c,
                call_result::<_, ()>(conn, DAEMON_PATH, DAEMON_IFACE, "forceOnNetworkChange", &())
                    .await,
            );
            let _ = schedule_tx.send(700);
            return;
        }
        "setname" => {
            report_cmd_err(
                c,
                call_result::<_, ()>(
                    conn,
                    DAEMON_PATH,
                    DAEMON_IFACE,
                    "setAnnouncedName",
                    &(str_arg("name"),),
                )
                .await,
            );
            let _ = schedule_tx.send(300);
            return;
        }
        "backend" => {
            report_cmd_err(
                c,
                call_result::<_, ()>(
                    conn,
                    DAEMON_PATH,
                    DAEMON_IFACE,
                    "setLinkProviderState",
                    &(str_arg("name"), bool_arg("v", true)),
                )
                .await,
            );
            let _ = schedule_tx.send(400);
            return;
        }
        _ => {}
    }

    if !is_valid_dev_id(dev_id) {
        if !c.is_empty() {
            emit_error(&format!("{c}: missing or invalid device id"));
        }
        return;
    }
    let base = device_path(dev_id);

    match c {
        "pair" => {
            report_cmd_err(
                c,
                call_result::<_, ()>(conn, &base, DEVICE_IFACE, "requestPairing", &()).await,
            );
        }
        "unpair" => {
            report_cmd_err(
                c,
                call_result::<_, ()>(conn, &base, DEVICE_IFACE, "unpair", &()).await,
            );
        }
        "accept" => {
            report_cmd_err(
                c,
                call_result::<_, ()>(conn, &base, DEVICE_IFACE, "acceptPairing", &()).await,
            );
        }
        "cancel" => {
            report_cmd_err(
                c,
                call_result::<_, ()>(conn, &base, DEVICE_IFACE, "cancelPairing", &()).await,
            );
        }
        "ring" => {
            report_cmd_err(
                c,
                call_result::<_, ()>(
                    conn,
                    &format!("{base}/findmyphone"),
                    &plugin_iface("findmyphone"),
                    "ring",
                    &(),
                )
                .await,
            );
        }
        "ping" => {
            let text = str_arg("text");
            let p = format!("{base}/ping");
            let iface = plugin_iface("ping");
            let res = if text.is_empty() {
                call_result::<_, ()>(conn, &p, &iface, "sendPing", &()).await
            } else {
                call_result::<_, ()>(conn, &p, &iface, "sendPing", &(text,)).await
            };
            report_cmd_err(c, res);
        }
        "clipboard" => {
            report_cmd_err(
                c,
                call_result::<_, ()>(
                    conn,
                    &format!("{base}/clipboard"),
                    &plugin_iface("clipboard"),
                    "sendClipboard",
                    &(),
                )
                .await,
            );
        }
        "sharetext" => {
            report_cmd_err(
                c,
                call_result::<_, ()>(
                    conn,
                    &format!("{base}/share"),
                    &plugin_iface("share"),
                    "shareText",
                    &(str_arg("text"),),
                )
                .await,
            );
        }
        "shareurl" => {
            report_cmd_err(
                c,
                call_result::<_, ()>(
                    conn,
                    &format!("{base}/share"),
                    &plugin_iface("share"),
                    "shareUrl",
                    &(str_arg("url"),),
                )
                .await,
            );
        }
        "lock" => {
            report_cmd_err(
                c,
                set_prop(
                    conn,
                    &format!("{base}/lockdevice"),
                    &plugin_iface("lockdevice"),
                    "isLocked",
                    ZValue::Bool(bool_arg("v", true)),
                )
                .await,
            );
        }
        "mount" => {
            report_cmd_err(
                c,
                call_result::<_, ()>(
                    conn,
                    &format!("{base}/sftp"),
                    &plugin_iface("sftp"),
                    "mount",
                    &(),
                )
                .await,
            );
            let _ = schedule_tx.send(1500);
        }
        "unmount" => {
            report_cmd_err(
                c,
                call_result::<_, ()>(
                    conn,
                    &format!("{base}/sftp"),
                    &plugin_iface("sftp"),
                    "unmount",
                    &(),
                )
                .await,
            );
            let _ = schedule_tx.send(700);
        }
        "browse" => {
            report_cmd_err(
                c,
                call_result::<_, ()>(
                    conn,
                    &format!("{base}/sftp"),
                    &plugin_iface("sftp"),
                    "startBrowsing",
                    &(),
                )
                .await,
            );
        }
        "plugin" => {
            report_cmd_err(
                c,
                call_result::<_, ()>(
                    conn,
                    &base,
                    DEVICE_IFACE,
                    "setPluginEnabled",
                    &(str_arg("name"), bool_arg("v", true)),
                )
                .await,
            );
            let _ = schedule_tx.send(400);
        }
        "runcmd" => {
            report_cmd_err(
                c,
                call_result::<_, ()>(
                    conn,
                    &format!("{base}/remotecommands"),
                    &plugin_iface("remotecommands"),
                    "triggerCommand",
                    &(str_arg("key"),),
                )
                .await,
            );
        }
        "sms" => {
            report_cmd_err(
                c,
                call_result::<_, ()>(
                    conn,
                    &format!("{base}/sms"),
                    &plugin_iface("sms"),
                    "launchApp",
                    &(),
                )
                .await,
            );
        }
        "pickfiles" => {
            let title = msg
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("Send to your device")
                .to_owned();
            let _ = spawn_pick_files(dev_id.to_owned(), title, share_tx.clone(), picking_files);
        }
        "sharefiles" => {
            let uris: Vec<String> = msg
                .get("uris")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(ToOwned::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            report_cmd_err(
                c,
                call_result::<_, ()>(
                    conn,
                    &format!("{base}/share"),
                    &plugin_iface("share"),
                    "shareUrls",
                    &(uris,),
                )
                .await,
            );
        }
        "opendest" => {
            report_cmd_err(
                c,
                call_result::<_, ()>(
                    conn,
                    &format!("{base}/share"),
                    &plugin_iface("share"),
                    "openDestinationFolder",
                    &(),
                )
                .await,
            );
        }
        "mpris" => {
            let mp = format!("{base}/mprisremote");
            let iface = plugin_iface("mprisremote");
            let act = str_arg("action");
            let res = match act.as_str() {
                "player" => {
                    call_result::<_, ()>(
                        conn,
                        &mp,
                        PROPS_IFACE,
                        "Set",
                        &(iface.as_str(), "player", ZValue::from(str_arg("name"))),
                    )
                    .await
                }
                "volume" => set_number(conn, &mp, &iface, "volume", i64_arg("v", 0)).await,
                "position" => set_number(conn, &mp, &iface, "position", i64_arg("v", 0)).await,
                "seek" => call_number(conn, &mp, &iface, "seek", i64_arg("v", 0)).await,
                "refresh" => {
                    call_result::<_, ()>(conn, &mp, &iface, "requestPlayerList", &()).await
                }
                _ => call_result::<_, ()>(conn, &mp, &iface, "sendAction", &(act,)).await,
            };
            report_cmd_err(c, res);
            let _ = schedule_tx.send(500);
        }
        "sinkvolume" => {
            report_cmd_err(
                c,
                call_str_number(
                    conn,
                    &format!("{base}/remotesystemvolume"),
                    &plugin_iface("remotesystemvolume"),
                    "sendVolume",
                    &str_arg("name"),
                    i64_arg("v", 0),
                )
                .await,
            );
            let _ = schedule_tx.send(500);
        }
        "sinkmute" => {
            report_cmd_err(
                c,
                call_result::<_, ()>(
                    conn,
                    &format!("{base}/remotesystemvolume"),
                    &plugin_iface("remotesystemvolume"),
                    "sendMuted",
                    &(str_arg("name"), bool_arg("v", false)),
                )
                .await,
            );
            let _ = schedule_tx.send(500);
        }
        "dismiss" => {
            report_cmd_err(
                c,
                call_result::<_, ()>(
                    conn,
                    &format!("{base}/notifications/{}", str_arg("nid")),
                    &format!("{}.notification", plugin_iface("notifications")),
                    "dismiss",
                    &(),
                )
                .await,
            );
            let _ = schedule_tx.send(300);
        }
        "notifreply" => {
            report_cmd_err(
                c,
                call_result::<_, ()>(
                    conn,
                    &format!("{base}/notifications/{}", str_arg("nid")),
                    &format!("{}.notification", plugin_iface("notifications")),
                    "sendReply",
                    &(str_arg("text"),),
                )
                .await,
            );
        }
        "cursor" => {
            report_cmd_err(
                c,
                call_result::<_, ()>(
                    conn,
                    &format!("{base}/remotecontrol"),
                    &plugin_iface("remotecontrol"),
                    "moveCursor",
                    &((i64_arg("dx", 0) as i32, i64_arg("dy", 0) as i32),),
                )
                .await,
            );
        }
        "click" => {
            let name = msg
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("singleclick")
                .to_owned();
            report_cmd_err(
                c,
                call_result::<_, ()>(
                    conn,
                    &format!("{base}/remotecontrol"),
                    &plugin_iface("remotecontrol"),
                    "sendCommand",
                    &(name, true),
                )
                .await,
            );
        }
        "key" => {
            report_cmd_err(
                c,
                call_result::<_, ()>(
                    conn,
                    &format!("{base}/remotekeyboard"),
                    &plugin_iface("remotekeyboard"),
                    "sendKeyPress",
                    &(
                        str_arg("text"),
                        i64_arg("special", 0) as i32,
                        bool_arg("shift", false),
                        bool_arg("ctrl", false),
                        bool_arg("alt", false),
                        true,
                    ),
                )
                .await,
            );
        }
        _ => {}
    }
}
