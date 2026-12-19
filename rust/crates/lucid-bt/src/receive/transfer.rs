use crate::dbus_common::{OBEX, PROPS};
use futures_util::StreamExt;
use serde::Serialize;
use std::collections::HashMap;
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;
use zbus::message::{Header, Type as MsgType};
use zbus::{
    Connection, DBusError, MatchRule, MessageStream, OwnedObjectPath, OwnedVariant, interface,
};

use super::Evt;

#[derive(Debug, DBusError)]
#[zbus(prefix = "org.bluez.obex.Error")]
pub(super) enum ObexError {
    Rejected(String),
    Canceled(String),
}

#[derive(Serialize)]
pub(super) struct StateEvent<'a> {
    #[serde(rename = "type")]
    pub(super) kind: &'static str,
    pub(super) state: &'a str,
    pub(super) detail: &'a str,
    #[serde(rename = "defaultFolder")]
    pub(super) default_folder: &'a str,
}

#[derive(Serialize)]
pub(super) struct RequestEvent<'a> {
    #[serde(rename = "type")]
    pub(super) kind: &'static str,
    pub(super) device: &'a str,
    pub(super) name: &'a str,
    pub(super) size: i64,
}

#[derive(Serialize)]
pub(super) struct ReceivedEvent<'a> {
    #[serde(rename = "type")]
    pub(super) kind: &'static str,
    pub(super) file: &'a str,
    pub(super) name: &'a str,
    pub(super) device: &'a str,
    pub(super) time: u64,
}

pub(super) struct ObexAgentIface {
    pub(super) tx: mpsc::UnboundedSender<Evt>,
}

#[interface(name = "org.bluez.obex.Agent1")]
impl ObexAgentIface {
    #[zbus(name = "Release")]
    async fn release(&self) {
        let _ = self.tx.send(Evt::AgentRelease);
    }

    #[zbus(name = "AuthorizePush")]
    async fn authorize_push(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        transfer: OwnedObjectPath,
    ) -> Result<String, ObexError> {
        let sender = hdr
            .sender()
            .map(|s| s.as_str().to_owned())
            .unwrap_or_default();
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .tx
            .send(Evt::AuthorizePush {
                sender,
                transfer: transfer.as_str().to_owned(),
                reply: reply_tx,
            })
            .is_err()
        {
            return Err(ObexError::Rejected("Receiver shutting down".to_owned()));
        }
        reply_rx
            .await
            .unwrap_or_else(|_| Err(ObexError::Canceled("Canceled".to_owned())))
    }

    #[zbus(name = "Cancel")]
    async fn cancel(&self) {
        let _ = self.tx.send(Evt::AgentCancel);
    }
}

pub(super) fn read_process_umask() -> u32 {
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Umask:")
                && let Ok(mask) = u32::from_str_radix(rest.trim(), 8)
            {
                return mask;
            }
        }
    }
    0o022
}

pub(super) static TMP_COPY_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn is_authorized_obex_sender(obex_owner: &str, sender: &str) -> bool {
    !obex_owner.is_empty() && sender == obex_owner
}

pub(crate) fn calc_progress_pct(done_bytes: i64, size: i64) -> Option<i32> {
    if size > 0 {
        Some(((i128::from(done_bytes) * 100) / i128::from(size)).clamp(0, 100) as i32)
    } else {
        None
    }
}

pub(crate) fn next_stage_dir(stage_root: &str, mono_ms: u128, seq: u64) -> String {
    format!("{}/{}-{}-{}", stage_root, std::process::id(), mono_ms, seq)
}

pub(super) fn cleanup_stage_path(stage: &str) {
    if stage.is_empty() {
        return;
    }
    let stage_path = Path::new(stage);
    let _ = std::fs::remove_file(stage_path);
    if let Some(dir) = stage_path.parent() {
        let _ = std::fs::remove_dir(dir);
    }
}

pub(super) async fn cleanup_stage_path_async(stage: String) {
    if stage.is_empty() {
        return;
    }
    let _ = tokio::task::spawn_blocking(move || cleanup_stage_path(&stage)).await;
}

pub(super) async fn create_stage_dir_async(stage_dir: String) -> io::Result<()> {
    tokio::task::spawn_blocking(move || {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&stage_dir)
    })
    .await
    .map_err(|e| io::Error::other(e.to_string()))?
}

pub(crate) fn move_file_cross_fs_blocking(src: &Path, dst: &Path) -> io::Result<()> {
    match std::fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(err) if err.raw_os_error() == Some(libc::EXDEV) => copy_atomic_and_remove(src, dst),
        Err(err) => Err(err),
    }
}

pub(crate) fn copy_atomic_and_remove(src: &Path, dst: &Path) -> io::Result<()> {
    let parent = dst
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let seq = TMP_COPY_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".bt-recv-{}-{seq}.tmp", std::process::id()));

    let res = (|| -> io::Result<()> {
        let mut reader = std::fs::File::open(src)?;
        let mut writer = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp_path)?;
        io::copy(&mut reader, &mut writer)?;
        writer.sync_all()?;
        drop(writer);
        std::fs::rename(&tmp_path, dst)?;
        Ok(())
    })();

    if res.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
        return res;
    }
    let _ = std::fs::remove_file(src);
    Ok(())
}

pub(super) fn open_uri_detached(uri: &str) {
    let uri = uri.to_owned();
    tokio::spawn(async move {
        if let Ok(mut child) = tokio::process::Command::new("xdg-open")
            .arg(&uri)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            let _ = child.wait().await;
        }
    });
}

pub(super) async fn spawn_transfer_watch(
    bus: &Connection,
    tx: &mpsc::UnboundedSender<Evt>,
    session: String,
    transfer: String,
) -> Option<AbortHandle> {
    let rule = MatchRule::builder()
        .msg_type(MsgType::Signal)
        .sender(OBEX)
        .interface(PROPS)
        .member("PropertiesChanged")
        .path(transfer.as_str())
        .build()
        .ok()?;
    let mut stream = MessageStream::for_match_rule(rule, bus, None).await.ok()?;
    let tx = tx.clone();
    let handle = tokio::spawn(async move {
        while let Some(Ok(msg)) = stream.next().await {
            if let Ok((iface, changed, _inv)) =
                msg.body()
                    .deserialize::<(String, HashMap<String, OwnedVariant>, Vec<String>)>()
                && iface == "org.bluez.obex.Transfer1"
            {
                let _ = tx.send(Evt::TransferProps {
                    session: session.clone(),
                    transfer: transfer.clone(),
                    changed,
                });
            }
        }
    });
    Some(handle.abort_handle())
}
