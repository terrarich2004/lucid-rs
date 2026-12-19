use super::transfer::{
    ObexError, ReceivedEvent, RequestEvent, StateEvent, calc_progress_pct, cleanup_stage_path,
    cleanup_stage_path_async, create_stage_dir_async, is_authorized_obex_sender,
    move_file_cross_fs_blocking, next_stage_dir, open_uri_detached, read_process_umask,
    spawn_transfer_watch,
};
use super::{AGENT_PATH, BATCH_GRACE_MS, Evt, PAINT_MS, STAGE_DIR};
use crate::dbus_common::{
    NotificationSpec, OBEX, OBEX_PATH, PROPS, close_notification, send_notification,
};
use lucid_core::dbus::{val_bool, val_i64, val_obj_path, val_str};
use lucid_core::{
    default_download_folder, emit_json, expand_tilde, format_batch_summary, format_progress_line,
    home_dir, human_size, is_image_path, markup_escape, path_to_file_uri, pretty_path, safe_name,
    unique_path,
};
use std::collections::{HashMap, VecDeque};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;
use zbus::{Connection, OwnedObjectPath, OwnedVariant, Variant};

pub(super) struct PendingTransfer {
    pub(super) reply: oneshot::Sender<Result<String, ObexError>>,
    pub(super) transfer: String,
    pub(super) name: String,
    pub(super) size: i64,
}

pub(super) struct Batch {
    pub(super) device: String,
    pub(super) accepted: bool,
    pub(super) declined: bool,
    pub(super) notif: u32,
    pub(super) paired: bool,
    pub(super) pending: Option<PendingTransfer>,
    pub(super) transfer: Option<String>,
    pub(super) sub_abort: Option<AbortHandle>,
    pub(super) name: String,
    pub(super) stage: String,
    pub(super) size: i64,
    pub(super) done_bytes: i64,
    pub(super) status: String,
    pub(super) cancelled: bool,
    pub(super) files: Vec<String>,
    pub(super) failed: Vec<String>,
    pub(super) finish_seq: u64,
    pub(super) finish_abort: Option<AbortHandle>,
    pub(super) drop_seq: u64,
    pub(super) last_paint: Option<Instant>,
    pub(super) painted: Option<(String, Option<i32>)>,
}

impl Drop for Batch {
    fn drop(&mut self) {
        cleanup_stage_path(&self.stage);
    }
}

impl Batch {
    pub(super) fn new(device: String, paired: bool) -> Self {
        Self {
            device,
            accepted: false,
            declined: false,
            notif: 0,
            paired,
            pending: None,
            transfer: None,
            sub_abort: None,
            name: String::new(),
            stage: String::new(),
            size: -1,
            done_bytes: 0,
            status: String::new(),
            cancelled: false,
            files: Vec::new(),
            failed: Vec::new(),
            finish_seq: 0,
            finish_abort: None,
            drop_seq: 0,
            last_paint: None,
            painted: None,
        }
    }
}

pub(super) struct Receiver {
    bus: Connection,
    sysbus: Option<Connection>,
    tx: mpsc::UnboundedSender<Evt>,
    start_instant: Instant,
    home: String,
    pub(super) folder: String,
    pub(super) auto_paired: bool,
    pub(super) registered: Arc<AtomicBool>,
    registering: bool,
    obex_owner: String,
    retry: u32,
    retry_pending: bool,
    pub(super) batches: HashMap<String, Batch>,
    by_notif: HashMap<u32, String>,
    done_actions: VecDeque<(u32, Vec<String>)>,
    stage_root: String,
    stage_seq: u64,
}

impl Receiver {
    pub(super) fn new(
        bus: Connection,
        sysbus: Option<Connection>,
        tx: mpsc::UnboundedSender<Evt>,
    ) -> Self {
        Self {
            bus,
            sysbus,
            tx,
            start_instant: Instant::now(),
            home: home_dir().to_string_lossy().into_owned(),
            folder: String::new(),
            auto_paired: false,
            registered: Arc::new(AtomicBool::new(false)),
            registering: false,
            obex_owner: String::new(),
            retry: 0,
            retry_pending: false,
            batches: HashMap::new(),
            by_notif: HashMap::new(),
            done_actions: VecDeque::new(),
            stage_root: String::new(),
            stage_seq: 0,
        }
    }

    fn target_folder(&self) -> String {
        if self.folder.is_empty() {
            default_download_folder()
        } else {
            expand_tilde(&self.folder, &self.home)
        }
    }

    pub(super) fn report(&self, state: &str, detail: &str) {
        let def = default_download_folder();
        emit_json(&StateEvent {
            kind: "state",
            state,
            detail,
            default_folder: &def,
        });
    }

    pub(super) fn start_register(&mut self) {
        self.retry_pending = false;
        if self.registering || self.registered.load(Ordering::Relaxed) {
            return;
        }
        self.registering = true;
        let bus = self.bus.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let path = zbus::wire::ObjectPath::try_from(AGENT_PATH).expect("valid obex agent path");
            let res = tokio::time::timeout(
                Duration::from_secs(10),
                bus.call_method(
                    Some(OBEX),
                    OBEX_PATH,
                    Some("org.bluez.obex.AgentManager1"),
                    "RegisterAgent",
                    &(&path,),
                ),
            )
            .await;
            let out = match res {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(zbus::Error::MethodError(name, msg, _))) => {
                    Err((name.as_str().to_owned(), msg.unwrap_or_default()))
                }
                Ok(Err(e)) => Err((String::new(), e.to_string())),
                Err(_) => Err((String::new(), "RegisterAgent timed out".to_owned())),
            };
            let _ = tx.send(Evt::RegisterDone(out));
        });
    }

    pub(super) fn handle_register_done(&mut self, res: Result<(), (String, String)>) {
        self.registering = false;
        match res {
            Ok(()) => {
                self.registered.store(true, Ordering::Relaxed);
                self.retry = 0;
                self.report("ready", "");
            }
            Err((err_name, msg)) => {
                self.registered.store(false, Ordering::Relaxed);
                if err_name == "org.freedesktop.DBus.Error.ServiceUnknown"
                    || err_name == "org.freedesktop.DBus.Error.NameHasNoOwner"
                {
                    self.report("missing", "");
                } else if err_name == "org.bluez.obex.Error.AlreadyExists" {
                    self.report("taken", "");
                } else {
                    self.report("error", &msg);
                    self.schedule_retry();
                }
            }
        }
    }

    fn schedule_retry(&mut self) {
        if self.retry_pending || self.retry >= 5 {
            return;
        }
        self.retry += 1;
        self.retry_pending = true;
        let delay = Duration::from_millis(u64::from(2000 * self.retry));
        let tx = self.tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = tx.send(Evt::RetryTimer);
        });
    }

    pub(super) fn on_obex_appeared(&mut self, owner: String) {
        self.obex_owner = owner;
        if !self.registered.load(Ordering::Relaxed) && !self.retry_pending {
            self.start_register();
        }
    }

    pub(super) async fn on_obex_vanished(&mut self) {
        let was = std::mem::take(&mut self.obex_owner);
        if was.is_empty() {
            if !self.retry_pending {
                self.start_register();
            }
            return;
        }
        self.registered.store(false, Ordering::Relaxed);
        let keys: Vec<String> = self.batches.keys().cloned().collect();
        for session in keys {
            let active_in_flight = self.batches.get(&session).is_some_and(|b| {
                b.transfer.is_some() && b.status != "complete" && b.status != "error"
            });
            if active_in_flight {
                if let Some(b) = self.batches.get_mut(&session) {
                    b.status = "error".to_owned();
                }
                self.transfer_ended(&session).await;
            }
        }
        self.report("error", "obexd stopped; starting it again");
        self.schedule_retry();
    }

    async fn get_all(&self, path: &str, iface: &str) -> HashMap<String, OwnedVariant> {
        let res = tokio::time::timeout(
            Duration::from_secs(3),
            self.bus
                .call_method(Some(OBEX), path, Some(PROPS), "GetAll", &(iface,)),
        )
        .await;
        match res {
            Ok(Ok(msg)) => msg.body().deserialize().unwrap_or_default(),
            _ => HashMap::new(),
        }
    }

    async fn device_info(&self, address: &str) -> (String, bool) {
        let fallback = if address.is_empty() {
            "A device".to_owned()
        } else {
            address.to_owned()
        };
        let Some(ref sysbus) = self.sysbus else {
            return (fallback, false);
        };
        if address.is_empty() {
            return (fallback, false);
        }
        let res = tokio::time::timeout(
            Duration::from_secs(3),
            sysbus.call_method(
                Some("org.bluez"),
                "/",
                Some("org.freedesktop.DBus.ObjectManager"),
                "GetManagedObjects",
                &(),
            ),
        )
        .await;
        type ManagedObjects =
            HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedVariant>>>;
        let Ok(Ok(msg)) = res else {
            return (fallback, false);
        };
        let Ok(objs) = msg.body().deserialize::<ManagedObjects>() else {
            return (fallback, false);
        };
        let target_upper = address.to_ascii_uppercase();
        for (_path, ifaces) in objs {
            if let Some(dev) = ifaces.get("org.bluez.Device1")
                && dev
                    .get("Address")
                    .and_then(val_str)
                    .is_some_and(|a| a.to_ascii_uppercase() == target_upper)
            {
                let name = dev
                    .get("Alias")
                    .and_then(val_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| dev.get("Name").and_then(val_str).filter(|s| !s.is_empty()))
                    .unwrap_or(fallback);
                let paired = dev.get("Paired").and_then(val_bool).unwrap_or(false)
                    || dev.get("Bonded").and_then(val_bool).unwrap_or(false);
                return (name, paired);
            }
        }
        (fallback, false)
    }

    async fn notify(
        &self,
        summary: &str,
        body: &str,
        actions: &[&str],
        hints: HashMap<&str, Variant<'_>>,
        replace: u32,
        expire: i32,
    ) -> u32 {
        send_notification(
            &self.bus,
            "bt-receive",
            NotificationSpec {
                summary,
                body,
                actions,
                hints,
                replace,
                expire,
            },
        )
        .await
    }

    async fn close_notif(&mut self, nid: u32) {
        if nid == 0 {
            return;
        }
        self.by_notif.remove(&nid);
        close_notification(&self.bus, nid).await;
    }

    pub(super) fn prune_notif_for_session(&mut self, session: &str) {
        self.by_notif.retain(|_, s| s != session);
    }

    pub(super) async fn handle_authorize(
        &mut self,
        sender: String,
        transfer: String,
        reply: oneshot::Sender<Result<String, ObexError>>,
    ) {
        if !is_authorized_obex_sender(&self.obex_owner, &sender) {
            let _ = reply.send(Err(ObexError::Rejected("Not obexd".to_owned())));
            return;
        }
        let t = self.get_all(&transfer, "org.bluez.obex.Transfer1").await;
        let session = t.get("Session").and_then(val_obj_path).unwrap_or_default();
        let raw_name = t.get("Name").and_then(val_str).unwrap_or_default();
        let name = safe_name(&raw_name);
        let size = t.get("Size").and_then(val_i64).unwrap_or(-1);

        if !self.batches.contains_key(&session) {
            let s = if session.is_empty() {
                HashMap::new()
            } else {
                self.get_all(&session, "org.bluez.obex.Session1").await
            };
            let address = s.get("Destination").and_then(val_str).unwrap_or_default();
            let (dev_name, paired) = self.device_info(&address).await;
            let root = s
                .get("Root")
                .and_then(val_str)
                .filter(|r| !r.is_empty())
                .or_else(|| {
                    std::env::var("XDG_CACHE_HOME")
                        .ok()
                        .filter(|r| !r.is_empty())
                })
                .unwrap_or_else(|| format!("{}/.cache", self.home));
            self.stage_root = format!("{root}/{STAGE_DIR}");
            self.batches
                .insert(session.clone(), Batch::new(dev_name, paired));
        }

        let (declined, should_accept, dev_name, replace_notif) = {
            let b = self.batches.get_mut(&session).expect("batch inserted");
            if let Some(ah) = b.finish_abort.take() {
                ah.abort();
            }
            b.finish_seq += 1;
            (
                b.declined,
                b.accepted || (self.auto_paired && b.paired),
                b.device.clone(),
                b.notif,
            )
        };

        if declined {
            let _ = reply.send(Err(ObexError::Rejected("Declined by the user".to_owned())));
            return;
        }
        if should_accept {
            if let Some(b) = self.batches.get_mut(&session) {
                b.accepted = true;
            }
            self.accept(&session, reply, transfer, name, size).await;
            return;
        }

        let mut body = markup_escape(&name);
        if size > 0 {
            body.push_str(" · ");
            body.push_str(&human_size(Some(size)));
        }
        let mut hints = HashMap::new();
        hints.insert("resident", Variant::Bool(true));
        hints.insert("urgency", Variant::U8(1));
        let summary = format!("{dev_name} wants to send you a file");
        let nid = self
            .notify(
                &summary,
                &body,
                &["accept", "Accept", "decline", "Decline"],
                hints,
                replace_notif,
                0,
            )
            .await;

        if replace_notif != 0 && nid != replace_notif {
            self.by_notif.remove(&replace_notif);
        }
        if let Some(b) = self.batches.get_mut(&session) {
            b.notif = nid;
            b.pending = Some(PendingTransfer {
                reply,
                transfer,
                name: name.clone(),
                size,
            });
        }
        if nid != 0 {
            self.by_notif.insert(nid, session);
        }
        emit_json(&RequestEvent {
            kind: "request",
            device: &dev_name,
            name: &name,
            size,
        });
    }

    async fn accept(
        &mut self,
        session: &str,
        reply: oneshot::Sender<Result<String, ObexError>>,
        transfer: String,
        name: String,
        size: i64,
    ) {
        let mono_ms = self.start_instant.elapsed().as_millis();
        self.stage_seq += 1;
        let stage_dir = next_stage_dir(&self.stage_root, mono_ms, self.stage_seq);
        if let Err(err) = create_stage_dir_async(stage_dir.clone()).await {
            eprintln!("bt-receive: cannot make {stage_dir}: {err}");
            let _ = reply.send(Err(ObexError::Rejected("Declined by the user".to_owned())));
            if let Some(b) = self.batches.get_mut(session) {
                b.pending = None;
                b.failed.push(name);
            }
            self.finish(session).await;
            return;
        }

        let stage_file = format!("{stage_dir}/{name}");
        // Subscribe to Transfer1 PropertiesChanged before returning stage path to obexd
        let sub_abort =
            spawn_transfer_watch(&self.bus, &self.tx, session.to_owned(), transfer.clone()).await;

        if let Some(b) = self.batches.get_mut(session) {
            b.pending = None;
            b.transfer = Some(transfer);
            b.sub_abort = sub_abort;
            b.name = name.clone();
            b.stage = stage_file.clone();
            b.size = if size > 0 { size } else { -1 };
            b.done_bytes = 0;
            b.status = "queued".to_owned();
            b.cancelled = false;
        }

        if reply.send(Ok(stage_file.clone())).is_err() {
            if let Some(b) = self.batches.get_mut(session) {
                if let Some(ah) = b.sub_abort.take() {
                    ah.abort();
                }
                b.transfer = None;
                b.stage.clear();
                b.failed.push(name);
            }
            cleanup_stage_path_async(stage_file).await;
            self.finish(session).await;
            return;
        }
        self.paint(session, true).await;
    }

    async fn decline(&mut self, session: &str) {
        let (pending, old_notif) = {
            let Some(b) = self.batches.get_mut(session) else {
                return;
            };
            b.declined = true;
            let p = b.pending.take();
            let n = b.notif;
            b.notif = 0;
            (p, n)
        };
        if let Some(p) = pending {
            let _ = p
                .reply
                .send(Err(ObexError::Rejected("Declined by the user".to_owned())));
        }
        self.prune_notif_for_session(session);
        self.close_notif(old_notif).await;
        self.drop_later(session);
    }

    pub(super) async fn on_agent_cancel(&mut self) {
        let pending_sessions: Vec<String> = self
            .batches
            .iter()
            .filter_map(|(k, b)| b.pending.as_ref().map(|_| k.clone()))
            .collect();
        for session in pending_sessions {
            let (pending, old_notif, dev_name) = {
                let Some(b) = self.batches.get_mut(&session) else {
                    continue;
                };
                let p = b.pending.take();
                b.declined = true;
                let n = b.notif;
                b.notif = 0;
                (p, n, b.device.clone())
            };
            if let Some(p) = pending {
                drop(p.reply);
                self.prune_notif_for_session(&session);
                self.close_notif(old_notif).await;
                let mut hints = HashMap::new();
                hints.insert("urgency", Variant::U8(1));
                let summary = format!("Missed a file from {dev_name}");
                let body = format!("{} wasn't accepted in time.", markup_escape(&p.name));
                self.notify(&summary, &body, &[], hints, 0, -1).await;
            }
            self.drop_later(&session);
        }
    }

    pub(super) async fn on_transfer_props(
        &mut self,
        session: &str,
        transfer: &str,
        changed: HashMap<String, OwnedVariant>,
    ) {
        let (ended, force_paint) = {
            let Some(b) = self.batches.get_mut(session) else {
                return;
            };
            if b.transfer.as_deref() != Some(transfer) {
                return;
            }
            if let Some(sz) = changed.get("Size").and_then(val_i64)
                && sz > 0
            {
                b.size = sz;
            }
            if let Some(tr) = changed.get("Transferred").and_then(val_i64) {
                b.done_bytes = tr;
            }
            let status = changed.get("Status").and_then(val_str);
            if let Some(ref st) = status {
                b.status = st.clone();
            }
            let is_end = status
                .as_deref()
                .is_some_and(|s| s == "complete" || s == "error");
            (is_end, status.is_some())
        };
        if ended {
            self.transfer_ended(session).await;
        } else {
            self.paint(session, force_paint).await;
        }
    }

    async fn paint(&mut self, session: &str, force: bool) {
        let now = Instant::now();
        let (summary, body, pct_opt, replace_nid) = {
            let Some(b) = self.batches.get_mut(session) else {
                return;
            };
            if !force
                && let Some(last) = b.last_paint
                && now.duration_since(last) < Duration::from_millis(PAINT_MS)
            {
                return;
            }
            b.last_paint = Some(now);
            let pct_opt = calc_progress_pct(b.done_bytes, b.size);
            let body = format_progress_line(
                &b.name,
                b.done_bytes,
                b.size,
                b.files.len(),
                b.failed.len(),
                &b.status,
            );
            let painted = (body.clone(), pct_opt);
            if b.notif != 0 && b.painted.as_ref() == Some(&painted) {
                return;
            }
            b.painted = Some(painted);
            (
                format!("Receiving from {}", b.device),
                body,
                pct_opt,
                b.notif,
            )
        };

        let mut hints = HashMap::new();
        hints.insert("resident", Variant::Bool(true));
        hints.insert("urgency", Variant::U8(1));
        if let Some(pct) = pct_opt {
            hints.insert("value", Variant::I32(pct));
        }
        let nid = self
            .notify(
                &summary,
                &body,
                &["cancel", "Cancel"],
                hints,
                replace_nid,
                0,
            )
            .await;
        if replace_nid != 0 && nid != replace_nid {
            self.by_notif.remove(&replace_nid);
        }
        if let Some(b) = self.batches.get_mut(session) {
            b.notif = nid;
        }
        if nid != 0 {
            self.by_notif.insert(nid, session.to_owned());
        }
    }

    async fn transfer_ended(&mut self, session: &str) {
        let (sub_abort, stage, name, status, cancelled, device) = {
            let Some(b) = self.batches.get_mut(session) else {
                return;
            };
            (
                b.sub_abort.take(),
                b.stage.clone(),
                b.name.clone(),
                b.status.clone(),
                b.cancelled,
                b.device.clone(),
            )
        };
        if let Some(ah) = sub_abort {
            ah.abort();
        }
        if status == "complete" && !stage.is_empty() {
            let folder = self.target_folder();
            let stage_clone = stage.clone();
            let name_clone = name.clone();
            enum MoveOutcome {
                Moved(PathBuf),
                MissingStage,
            }
            let move_res = tokio::task::spawn_blocking(move || -> Result<MoveOutcome, String> {
                if !Path::new(&stage_clone).exists() {
                    return Ok(MoveOutcome::MissingStage);
                }
                let folder_path = Path::new(&folder);
                std::fs::create_dir_all(folder_path)
                    .map_err(|e| format!("cannot create {folder}: {e}"))?;
                let dest = unique_path(folder_path, &name_clone);
                move_file_cross_fs_blocking(Path::new(&stage_clone), &dest)
                    .map_err(|e| format!("cannot move {stage_clone}: {e}"))?;
                let mask = read_process_umask();
                let mode = 0o666 & !mask;
                let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(mode));
                Ok(MoveOutcome::Moved(dest))
            })
            .await;

            match move_res {
                Ok(Ok(MoveOutcome::Moved(dest))) => {
                    let dest_str = dest.to_string_lossy().into_owned();
                    let base_str = dest
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| name.clone());
                    let now_ms = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0);
                    if let Some(b) = self.batches.get_mut(session) {
                        b.files.push(dest_str.clone());
                    }
                    emit_json(&ReceivedEvent {
                        kind: "received",
                        file: &dest_str,
                        name: &base_str,
                        device: &device,
                        time: now_ms,
                    });
                }
                Ok(Ok(MoveOutcome::MissingStage)) => {
                    if !cancelled && let Some(b) = self.batches.get_mut(session) {
                        b.failed.push(name);
                    }
                }
                Ok(Err(err_msg)) => {
                    eprintln!("bt-receive: {err_msg}");
                    if let Some(b) = self.batches.get_mut(session) {
                        b.failed.push(name);
                    }
                }
                Err(join_err) => {
                    eprintln!("bt-receive: file move task failed: {join_err}");
                    if let Some(b) = self.batches.get_mut(session) {
                        b.failed.push(name);
                    }
                }
            }
        } else if !cancelled && let Some(b) = self.batches.get_mut(session) {
            b.failed.push(name);
        }
        cleanup_stage_path_async(stage).await;

        let is_complete = {
            let Some(b) = self.batches.get_mut(session) else {
                return;
            };
            b.transfer = None;
            b.stage.clear();
            if b.cancelled {
                b.declined = true;
                false
            } else {
                if b.status == "complete" && b.size > 0 {
                    b.done_bytes = b.size;
                }
                b.status == "complete"
            }
        };

        if cancelled {
            self.finish(session).await;
            return;
        }
        if is_complete {
            self.paint(session, true).await;
        }

        let seq = {
            let Some(b) = self.batches.get_mut(session) else {
                return;
            };
            b.finish_seq += 1;
            b.finish_seq
        };
        let tx = self.tx.clone();
        let sess = session.to_owned();
        let handle = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(BATCH_GRACE_MS)).await;
            let _ = tx.send(Evt::FinishTimer { session: sess, seq });
        });
        if let Some(b) = self.batches.get_mut(session) {
            b.finish_abort = Some(handle.abort_handle());
        }
    }

    pub(super) async fn finish(&mut self, session: &str) {
        let old_notif = if let Some(b) = self.batches.get_mut(session) {
            b.finish_abort = None;
            let n = b.notif;
            b.notif = 0;
            n
        } else {
            return;
        };
        self.prune_notif_for_session(session);
        self.close_notif(old_notif).await;

        let Some(mut b) = self.batches.remove(session) else {
            return;
        };
        let stage = std::mem::take(&mut b.stage);
        cleanup_stage_path_async(stage).await;
        let folder = self.target_folder();
        let where_str = pretty_path(&folder, &self.home);

        if !b.files.is_empty() {
            let first_base = Path::new(&b.files[0])
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let (summary, body) = format_batch_summary(
                b.files.len(),
                &first_base,
                &b.device,
                &where_str,
                b.failed.len(),
            );
            let mut hints = HashMap::new();
            hints.insert("urgency", Variant::U8(1));
            let image_uri = if b.files.len() == 1 && is_image_path(&b.files[0]) {
                Some(path_to_file_uri(&b.files[0]))
            } else {
                None
            };
            if let Some(ref uri) = image_uri {
                hints.insert("image-path", Variant::Str(uri.as_str().into()));
            }
            let actions: &[&str] = if b.files.len() == 1 {
                &[
                    "default",
                    "Open",
                    "open",
                    "Open",
                    "folder",
                    "Show in folder",
                ]
            } else {
                &["default", "Show in folder", "folder", "Show in folder"]
            };
            let nid = self.notify(&summary, &body, actions, hints, 0, -1).await;
            if nid != 0 {
                self.done_actions
                    .push_back((nid, std::mem::take(&mut b.files)));
                while self.done_actions.len() > 50 {
                    self.done_actions.pop_front();
                }
            }
        } else if !b.failed.is_empty() {
            let name = if b.failed.len() == 1 {
                b.failed[0].clone()
            } else {
                format!("{} files", b.failed.len())
            };
            let mut hints = HashMap::new();
            hints.insert("urgency", Variant::U8(1));
            let summary = format!("Couldn't receive {name}");
            let body = format!(
                "{} stopped sending before it was done.",
                markup_escape(&b.device)
            );
            self.notify(&summary, &body, &[], hints, 0, -1).await;
        }
    }

    fn drop_later(&mut self, session: &str) {
        let Some(b) = self.batches.get_mut(session) else {
            return;
        };
        b.drop_seq += 1;
        let seq = b.drop_seq;
        let sess = session.to_owned();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let _ = tx.send(Evt::DropTimer { session: sess, seq });
        });
    }

    pub(super) async fn show_in_folder(&self, files: &[String]) {
        let files_owned = files.to_vec();
        let uris = tokio::task::spawn_blocking(move || -> Vec<String> {
            files_owned
                .iter()
                .filter(|f| Path::new(f).exists())
                .map(|f| path_to_file_uri(f))
                .collect()
        })
        .await
        .unwrap_or_default();
        if uris.is_empty() {
            open_uri_detached(&path_to_file_uri(&self.target_folder()));
            return;
        }
        let uri_refs: Vec<&str> = uris.iter().map(String::as_str).collect();
        let res = tokio::time::timeout(
            Duration::from_secs(3),
            self.bus.call_method(
                Some("org.freedesktop.FileManager1"),
                "/org/freedesktop/FileManager1",
                Some("org.freedesktop.FileManager1"),
                "ShowItems",
                &(&uri_refs, ""),
            ),
        )
        .await;
        if !matches!(res, Ok(Ok(_))) {
            let parent = Path::new(&files[0])
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.target_folder());
            open_uri_detached(&path_to_file_uri(&parent));
        }
    }

    pub(super) async fn on_action(&mut self, nid: u32, key: &str) {
        if let Some(session) = self.by_notif.get(&nid).cloned() {
            if key == "accept" {
                let pending = self.batches.get_mut(&session).and_then(|b| {
                    b.accepted = true;
                    b.pending.take()
                });
                if let Some(p) = pending {
                    self.accept(&session, p.reply, p.transfer, p.name, p.size)
                        .await;
                }
            } else if key == "decline" {
                let has_pending = self
                    .batches
                    .get(&session)
                    .is_some_and(|b| b.pending.is_some());
                if has_pending {
                    self.decline(&session).await;
                }
            } else if key == "cancel" {
                let transfer = self.batches.get_mut(&session).and_then(|b| {
                    if b.transfer.is_some() {
                        b.cancelled = true;
                    }
                    b.transfer.clone()
                });
                if let Some(tr) = transfer
                    && let Err(e) = tokio::time::timeout(
                        Duration::from_secs(3),
                        self.bus.call_method(
                            Some(OBEX),
                            tr.as_str(),
                            Some("org.bluez.obex.Transfer1"),
                            "Cancel",
                            &(),
                        ),
                    )
                    .await
                {
                    eprintln!("bt-receive: cancel failed: {e}");
                }
            }
            return;
        }

        let files = self
            .done_actions
            .iter()
            .find(|(id, _)| *id == nid)
            .map(|(_, f)| f.clone());
        let Some(files) = files else {
            return;
        };
        if (key == "open" || key == "default") && files.len() == 1 {
            open_uri_detached(&path_to_file_uri(&files[0]));
        } else if key == "folder" || key == "default" {
            self.show_in_folder(&files).await;
        }
    }

    pub(super) async fn on_closed(&mut self, nid: u32, reason: u32) {
        let Some(session) = self.by_notif.remove(&nid) else {
            return;
        };
        let has_pending = self
            .batches
            .get(&session)
            .is_some_and(|b| b.pending.is_some());
        if has_pending && reason == 2 {
            self.decline(&session).await;
        } else if let Some(b) = self.batches.get_mut(&session)
            && b.notif == nid
        {
            b.notif = 0;
        }
    }

    pub(super) async fn shutdown(&mut self) {
        if self.registered.swap(false, Ordering::Relaxed) {
            let path = zbus::wire::ObjectPath::try_from(AGENT_PATH).expect("valid obex agent path");
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                self.bus.call_method(
                    Some(OBEX),
                    OBEX_PATH,
                    Some("org.bluez.obex.AgentManager1"),
                    "UnregisterAgent",
                    &(&path,),
                ),
            )
            .await;
        }
        let keys: Vec<String> = self.batches.keys().cloned().collect();
        for session in keys {
            let (pending, notif_to_close, stage) = {
                let Some(b) = self.batches.get_mut(&session) else {
                    continue;
                };
                if let Some(ah) = b.finish_abort.take() {
                    ah.abort();
                }
                if let Some(ah) = b.sub_abort.take() {
                    ah.abort();
                }
                let p = b.pending.take();
                let n = if b.notif != 0 && b.files.is_empty() {
                    b.notif
                } else {
                    0
                };
                let s = std::mem::take(&mut b.stage);
                (p, n, s)
            };
            if let Some(p) = pending {
                let _ = p
                    .reply
                    .send(Err(ObexError::Rejected("Declined by the user".to_owned())));
            }
            if notif_to_close != 0 {
                self.close_notif(notif_to_close).await;
            }
            cleanup_stage_path_async(stage).await;
        }
        self.batches.clear();
        self.by_notif.clear();
    }
}
