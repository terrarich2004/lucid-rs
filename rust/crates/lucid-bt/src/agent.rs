//! BlueZ default pairing and profile authorization agent (`bt-agent`).

use crate::dbus_common::{
    BLUEZ, NOTIFY, NOTIFY_PATH, NotificationSpec, PROPS, close_notification, send_notification,
};
use futures_util::StreamExt;
use lucid_core::dbus::{strip_dbus_error_msg, val_bool, val_str};
use lucid_core::{die_with_parent, emit_json, format_passkey_body, markup_escape};
use serde::Serialize;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;
use zbus::message::Header;
use zbus::{
    Connection, DBusError, MatchRule, MessageStream, OwnedVariant, Variant, interface,
    message::Type as MsgType,
};

const AGENT_PATH: &str = "/org/lucid/bluez/agent";
const CAPABILITY: &str = "DisplayYesNo";
const LEGACY_PIN: &str = "0000";

#[derive(Serialize)]
struct StateEvent<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    state: &'a str,
    detail: &'a str,
}

#[derive(Debug, DBusError)]
#[zbus(prefix = "org.bluez.Error")]
enum AgentError {
    Rejected(String),
    Canceled(String),
}

struct PendingAsk {
    tx: oneshot::Sender<Result<(), AgentError>>,
    nid: u32,
}

struct AgentState {
    bluez_owner: String,
    registered: bool,
    pending: Option<PendingAsk>,
    shown: u32,
}

impl AgentState {
    fn new() -> Self {
        Self {
            bluez_owner: String::new(),
            registered: false,
            pending: None,
            shown: 0,
        }
    }
}

#[derive(Clone)]
struct BtAgent {
    sysbus: Connection,
    bus: Connection,
    state: Arc<Mutex<AgentState>>,
    ask_lock: Arc<tokio::sync::Mutex<()>>,
}

fn emit_state(state: &str, detail: &str) {
    emit_json(&StateEvent {
        kind: "state",
        state,
        detail,
    });
}

impl BtAgent {
    fn is_bluez_sender(&self, hdr: &Header<'_>) -> bool {
        let guard = self.state.lock().expect("agent mutex poisoned");
        let sender = hdr.sender().map(|s| s.as_str()).unwrap_or("");
        !guard.bluez_owner.is_empty() && sender == guard.bluez_owner
    }

    async fn device_info(&self, path: &str) -> (String, bool) {
        let reply = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            self.sysbus.call_method(
                Some(BLUEZ),
                path,
                Some(PROPS),
                "GetAll",
                &("org.bluez.Device1",),
            ),
        )
        .await;
        let props: HashMap<String, OwnedVariant> = match reply {
            Ok(Ok(msg)) => msg.body().deserialize().unwrap_or_default(),
            _ => HashMap::new(),
        };
        let name = props
            .get("Alias")
            .and_then(val_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                props
                    .get("Name")
                    .and_then(val_str)
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                props
                    .get("Address")
                    .and_then(val_str)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| "A device".to_owned());
        let paired = props.get("Paired").and_then(val_bool).unwrap_or(false)
            || props.get("Bonded").and_then(val_bool).unwrap_or(false);
        (name, paired)
    }

    async fn notify(
        &self,
        summary: &str,
        body: &str,
        actions: &[&str],
        replace: u32,
        resident: bool,
    ) -> u32 {
        let mut hints: HashMap<&str, Variant<'_>> = HashMap::new();
        let urgency: u8 = if actions.is_empty() { 1 } else { 2 };
        hints.insert("urgency", Variant::U8(urgency));
        if resident {
            hints.insert("resident", Variant::Bool(true));
        }
        let expire: i32 = if resident { 0 } else { -1 };
        send_notification(
            &self.bus,
            "bt-agent",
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

    async fn close_notif(&self, nid: u32) {
        close_notification(&self.bus, nid).await;
    }

    async fn drop_pending(&self) {
        drop_pending_with(&self.state, |nid| self.close_notif(nid)).await;
    }

    async fn ask(&self, summary: &str, body: &str) -> Result<(), AgentError> {
        ask_with(
            &self.state,
            &self.ask_lock,
            || {
                self.notify(
                    summary,
                    body,
                    &["accept", "Pair", "decline", "Decline"],
                    0,
                    true,
                )
            },
            |nid| self.close_notif(nid),
        )
        .await
    }

    async fn answer(&self, nid: u32, yes: bool) {
        let taken = {
            let mut guard = self.state.lock().expect("agent mutex poisoned");
            if guard.pending.as_ref().is_some_and(|p| p.nid == nid) {
                guard.pending.take()
            } else {
                None
            }
        };
        if let Some(PendingAsk { tx, nid }) = taken {
            self.close_notif(nid).await;
            let res = if yes {
                Ok(())
            } else {
                Err(AgentError::Rejected("Declined".to_owned()))
            };
            let _ = tx.send(res);
        }
    }

    async fn on_bluez_appeared(&self, owner: String) {
        {
            let mut guard = self.state.lock().expect("agent mutex poisoned");
            guard.bluez_owner = owner;
            guard.registered = false;
        }
        let path = zbus::wire::ObjectPath::try_from(AGENT_PATH).expect("valid agent path");
        let reg = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            self.sysbus.call_method(
                Some(BLUEZ),
                "/org/bluez",
                Some("org.bluez.AgentManager1"),
                "RegisterAgent",
                &(&path, CAPABILITY),
            ),
        )
        .await;
        if let Err(e) = match reg {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(err)) => Err(strip_dbus_error_msg(&err)),
            Err(_) => Err("RegisterAgent timed out".to_owned()),
        } {
            emit_state("error", &e);
            return;
        }

        let def = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            self.sysbus.call_method(
                Some(BLUEZ),
                "/org/bluez",
                Some("org.bluez.AgentManager1"),
                "RequestDefaultAgent",
                &(&path,),
            ),
        )
        .await;
        if let Err(e) = match def {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(err)) => Err(strip_dbus_error_msg(&err)),
            Err(_) => Err("RequestDefaultAgent timed out".to_owned()),
        } {
            emit_state("error", &e);
            return;
        }

        {
            let mut guard = self.state.lock().expect("agent mutex poisoned");
            guard.registered = true;
        }
        emit_state("ready", "");
    }

    async fn on_bluez_vanished(&self) {
        {
            let mut guard = self.state.lock().expect("agent mutex poisoned");
            guard.bluez_owner.clear();
            guard.registered = false;
        }
        self.drop_pending().await;
        emit_state("missing", "");
    }

    async fn shutdown(&self) {
        self.drop_pending().await;
        let (shown, registered) = {
            let mut guard = self.state.lock().expect("agent mutex poisoned");
            let s = guard.shown;
            guard.shown = 0;
            let r = guard.registered;
            guard.registered = false;
            (s, r)
        };
        self.close_notif(shown).await;
        if registered {
            let path = zbus::wire::ObjectPath::try_from(AGENT_PATH).expect("valid agent path");
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                self.sysbus.call_method(
                    Some(BLUEZ),
                    "/org/bluez",
                    Some("org.bluez.AgentManager1"),
                    "UnregisterAgent",
                    &(&path,),
                ),
            )
            .await;
        }
    }
}

struct AgentIface {
    inner: BtAgent,
}

#[interface(name = "org.bluez.Agent1")]
impl AgentIface {
    #[zbus(name = "Release")]
    async fn release(&self, #[zbus(header)] hdr: Header<'_>) -> Result<(), AgentError> {
        if !self.inner.is_bluez_sender(&hdr) {
            return Err(AgentError::Rejected("Declined".to_owned()));
        }
        {
            let mut guard = self.inner.state.lock().expect("agent mutex poisoned");
            guard.registered = false;
        }
        emit_state("error", "bluez released the agent");
        Ok(())
    }

    #[zbus(name = "RequestPinCode")]
    async fn request_pin_code(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        _device: zbus::OwnedObjectPath,
    ) -> Result<String, AgentError> {
        if !self.inner.is_bluez_sender(&hdr) {
            return Err(AgentError::Rejected("Declined".to_owned()));
        }
        Ok(LEGACY_PIN.to_owned())
    }

    #[zbus(name = "DisplayPinCode")]
    async fn display_pin_code(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        device: zbus::OwnedObjectPath,
        pincode: String,
    ) -> Result<(), AgentError> {
        if !self.inner.is_bluez_sender(&hdr) {
            return Err(AgentError::Rejected("Declined".to_owned()));
        }
        let (dev_name, _) = self.inner.device_info(device.as_str()).await;
        let replace = self.inner.state.lock().expect("agent mutex poisoned").shown;
        let summary = format!("Pair with {dev_name}");
        let body = format!(
            "Type <b>{}</b> on {}, then press Enter.",
            markup_escape(&pincode),
            markup_escape(&dev_name)
        );
        let nid = self.inner.notify(&summary, &body, &[], replace, true).await;
        self.inner.state.lock().expect("agent mutex poisoned").shown = nid;
        Ok(())
    }

    #[zbus(name = "RequestPasskey")]
    async fn request_passkey(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        _device: zbus::OwnedObjectPath,
    ) -> Result<u32, AgentError> {
        let _ = self.inner.is_bluez_sender(&hdr);
        Err(AgentError::Rejected("Declined".to_owned()))
    }

    #[zbus(name = "DisplayPasskey")]
    async fn display_passkey(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        device: zbus::OwnedObjectPath,
        passkey: u32,
        _entered: u16,
    ) -> Result<(), AgentError> {
        if !self.inner.is_bluez_sender(&hdr) {
            return Err(AgentError::Rejected("Declined".to_owned()));
        }
        let (dev_name, _) = self.inner.device_info(device.as_str()).await;
        let replace = self.inner.state.lock().expect("agent mutex poisoned").shown;
        let summary = format!("Pair with {dev_name}");
        let body = format_passkey_body(passkey, &dev_name, false);
        let nid = self.inner.notify(&summary, &body, &[], replace, true).await;
        self.inner.state.lock().expect("agent mutex poisoned").shown = nid;
        Ok(())
    }

    #[zbus(name = "RequestConfirmation")]
    async fn request_confirmation(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        device: zbus::OwnedObjectPath,
        passkey: u32,
    ) -> Result<(), AgentError> {
        if !self.inner.is_bluez_sender(&hdr) {
            return Err(AgentError::Rejected("Declined".to_owned()));
        }
        let (dev_name, _) = self.inner.device_info(device.as_str()).await;
        let summary = format!("Pair with {dev_name}?");
        let body = format_passkey_body(passkey, &dev_name, true);
        self.inner.ask(&summary, &body).await
    }

    #[zbus(name = "RequestAuthorization")]
    async fn request_authorization(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        device: zbus::OwnedObjectPath,
    ) -> Result<(), AgentError> {
        if !self.inner.is_bluez_sender(&hdr) {
            return Err(AgentError::Rejected("Declined".to_owned()));
        }
        let (dev_name, _) = self.inner.device_info(device.as_str()).await;
        let summary = format!("Pair with {dev_name}?");
        let body = format!(
            "{} wants to pair with this computer.",
            markup_escape(&dev_name)
        );
        self.inner.ask(&summary, &body).await
    }

    #[zbus(name = "AuthorizeService")]
    async fn authorize_service(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        device: zbus::OwnedObjectPath,
        uuid: String,
    ) -> Result<(), AgentError> {
        if !self.inner.is_bluez_sender(&hdr) {
            return Err(AgentError::Rejected("Declined".to_owned()));
        }
        let (_name, paired) = self.inner.device_info(device.as_str()).await;
        if paired {
            Ok(())
        } else {
            eprintln!("bt-agent: refused {uuid} for unpaired {device}");
            Err(AgentError::Rejected("Declined".to_owned()))
        }
    }

    #[zbus(name = "Cancel")]
    async fn cancel(&self, #[zbus(header)] hdr: Header<'_>) -> Result<(), AgentError> {
        if !self.inner.is_bluez_sender(&hdr) {
            return Err(AgentError::Rejected("Declined".to_owned()));
        }
        self.inner.drop_pending().await;
        let shown = {
            let mut guard = self.inner.state.lock().expect("agent mutex poisoned");
            let s = guard.shown;
            guard.shown = 0;
            s
        };
        self.inner.close_notif(shown).await;
        Ok(())
    }
}

async fn run_async() -> i32 {
    let Ok(bus) = Connection::session().await else {
        emit_state("error", "cannot connect to session dbus");
        return 1;
    };
    let state = Arc::new(Mutex::new(AgentState::new()));
    let sysbus = match Connection::system().await {
        Ok(c) => c,
        Err(e) => {
            emit_state("error", &format!("cannot connect to system dbus: {e}"));
            return 1;
        }
    };

    let agent = BtAgent {
        sysbus: sysbus.clone(),
        bus: bus.clone(),
        state,
        ask_lock: Arc::new(tokio::sync::Mutex::new(())),
    };

    if let Err(e) = sysbus
        .object_server()
        .at(
            AGENT_PATH,
            AgentIface {
                inner: agent.clone(),
            },
        )
        .await
    {
        emit_state("error", &format!("failed to export agent: {e}"));
        return 1;
    }

    // Watch org.freedesktop.Notifications ActionInvoked and NotificationClosed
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
        .arg(0, BLUEZ)
        .build();

    let (Ok(action_rule), Ok(closed_rule), Ok(name_rule)) = (action_rule, closed_rule, name_rule)
    else {
        emit_state("error", "invalid dbus match rule");
        return 1;
    };

    let mut action_stream = match MessageStream::for_match_rule(action_rule, &bus, None).await {
        Ok(s) => s,
        Err(e) => {
            emit_state("error", &format!("notification subscribe failed: {e}"));
            return 1;
        }
    };
    let mut closed_stream = match MessageStream::for_match_rule(closed_rule, &bus, None).await {
        Ok(s) => s,
        Err(e) => {
            emit_state(
                "error",
                &format!("notification close subscribe failed: {e}"),
            );
            return 1;
        }
    };
    let mut name_stream = match MessageStream::for_match_rule(name_rule, &sysbus, None).await {
        Ok(s) => s,
        Err(e) => {
            emit_state("error", &format!("bluez watch failed: {e}"));
            return 1;
        }
    };

    // Initial org.bluez owner probe
    match sysbus
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "GetNameOwner",
            &(BLUEZ,),
        )
        .await
    {
        Ok(msg) => {
            if let Ok(owner) = msg.body().deserialize::<String>()
                && !owner.is_empty()
            {
                agent.on_bluez_appeared(owner).await;
            } else {
                agent.on_bluez_vanished().await;
            }
        }
        Err(_) => {
            agent.on_bluez_vanished().await;
        }
    }

    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok();
    let mut sigterm_open = sigterm.is_some();
    let mut sigint_open = sigint.is_some();

    loop {
        tokio::select! {
            item = action_stream.next() => {
                match item {
                    Some(Ok(msg)) => {
                        if let Ok((nid, key)) = msg.body().deserialize::<(u32, String)>() {
                            agent.answer(nid, key == "accept" || key == "default").await;
                        }
                    }
                    Some(Err(e)) => {
                        emit_state("error", &format!("notification action stream error: {e}"));
                        agent.shutdown().await;
                        return 1;
                    }
                    None => {
                        agent.shutdown().await;
                        return 1;
                    }
                }
            }
            item = closed_stream.next() => {
                match item {
                    Some(Ok(msg)) => {
                        if let Ok((nid, _reason)) = msg.body().deserialize::<(u32, u32)>() {
                            let is_pending = agent
                                .state
                                .lock()
                                .expect("agent mutex poisoned")
                                .pending
                                .as_ref()
                                .is_some_and(|p| p.nid == nid);
                            if is_pending {
                                agent.answer(nid, false).await;
                            } else {
                                let mut guard = agent.state.lock().expect("agent mutex poisoned");
                                if guard.shown == nid {
                                    guard.shown = 0;
                                }
                            }
                        }
                    }
                    Some(Err(e)) => {
                        emit_state("error", &format!("notification close stream error: {e}"));
                        agent.shutdown().await;
                        return 1;
                    }
                    None => {
                        agent.shutdown().await;
                        return 1;
                    }
                }
            }
            item = name_stream.next() => {
                match item {
                    Some(Ok(msg)) => {
                        if let Ok((name, _old_owner, new_owner)) =
                            msg.body().deserialize::<(String, String, String)>()
                            && name == BLUEZ
                        {
                            if new_owner.is_empty() {
                                agent.on_bluez_vanished().await;
                            } else {
                                agent.on_bluez_appeared(new_owner).await;
                            }
                        }
                    }
                    Some(Err(e)) => {
                        emit_state("error", &format!("bluez watch stream error: {e}"));
                        agent.shutdown().await;
                        return 1;
                    }
                    None => {
                        agent.shutdown().await;
                        return 1;
                    }
                }
            }
            res = async {
                match sigterm.as_mut() {
                    Some(s) => s.recv().await,
                    None => std::future::pending().await,
                }
            }, if sigterm_open => {
                match res {
                    Some(()) => {
                        agent.shutdown().await;
                        return 0;
                    }
                    None => sigterm_open = false,
                }
            }
            res = async {
                match sigint.as_mut() {
                    Some(s) => s.recv().await,
                    None => std::future::pending().await,
                }
            }, if sigint_open => {
                match res {
                    Some(()) => {
                        agent.shutdown().await;
                        return 0;
                    }
                    None => sigint_open = false,
                }
            }
        }
    }
}

/// Entrypoint for `lucid-rs bt-agent`.
pub fn run_agent() -> i32 {
    die_with_parent();
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return 1;
    };
    rt.block_on(run_async())
}

async fn drop_pending_with<FClose, FutClose>(state: &Mutex<AgentState>, close_fn: FClose)
where
    FClose: Fn(u32) -> FutClose,
    FutClose: Future<Output = ()>,
{
    let old = {
        let mut guard = state.lock().expect("agent mutex poisoned");
        guard.pending.take()
    };
    if let Some(PendingAsk { tx, nid }) = old {
        let _ = tx.send(Err(AgentError::Canceled("Canceled".to_owned())));
        close_fn(nid).await;
    }
}

async fn ask_with<FNotify, FutNotify, FClose, FutClose>(
    state: &Mutex<AgentState>,
    ask_lock: &tokio::sync::Mutex<()>,
    notify_fn: FNotify,
    close_fn: FClose,
) -> Result<(), AgentError>
where
    FNotify: FnOnce() -> FutNotify,
    FutNotify: Future<Output = u32>,
    FClose: Fn(u32) -> FutClose,
    FutClose: Future<Output = ()>,
{
    let rx = {
        let _ask_guard = ask_lock.lock().await;
        drop_pending_with(state, &close_fn).await;
        let nid = notify_fn().await;
        if nid == 0 {
            return Err(AgentError::Rejected("Declined".to_owned()));
        }
        let (tx, rx) = oneshot::channel();
        let displaced = {
            let mut guard = state.lock().expect("agent mutex poisoned");
            guard.pending.replace(PendingAsk { tx, nid })
        };
        if let Some(PendingAsk {
            tx: old_tx,
            nid: old_nid,
        }) = displaced
        {
            let _ = old_tx.send(Err(AgentError::Canceled("Canceled".to_owned())));
            close_fn(old_nid).await;
        }
        rx
    };
    rx.await
        .unwrap_or_else(|_| Err(AgentError::Canceled("Canceled".to_owned())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    #[test]
    fn concurrent_ask_serializes_and_closes_displaced_notifications() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        rt.block_on(async {
            let state = Arc::new(Mutex::new(AgentState::new()));
            let ask_lock = Arc::new(tokio::sync::Mutex::new(()));
            let next_nid = Arc::new(AtomicU32::new(10));
            let closed = Arc::new(Mutex::new(Vec::<u32>::new()));

            let spawn_ask = |delay_ms: u64| {
                let state = Arc::clone(&state);
                let ask_lock = Arc::clone(&ask_lock);
                let next_nid = Arc::clone(&next_nid);
                let closed = Arc::clone(&closed);
                tokio::spawn(async move {
                    ask_with(
                        &state,
                        &ask_lock,
                        || async {
                            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                            next_nid.fetch_add(1, Ordering::SeqCst)
                        },
                        |nid| {
                            let closed = Arc::clone(&closed);
                            async move {
                                closed.lock().unwrap().push(nid);
                            }
                        },
                    )
                    .await
                })
            };

            let t1 = spawn_ask(30);
            let t2 = spawn_ask(10);

            // Yield so both tasks reach/complete setup, then answer whichever notification is pending.
            tokio::time::sleep(Duration::from_millis(80)).await;
            let active = {
                let mut guard = state.lock().unwrap();
                guard.pending.take()
            }
            .expect("one ask should remain pending");
            assert_eq!(active.nid, 11);
            let _ = active.tx.send(Ok(()));

            let r1 = t1.await.unwrap();
            let r2 = t2.await.unwrap();
            assert!(matches!(r1, Err(AgentError::Canceled(_))));
            assert!(r2.is_ok());
            assert_eq!(*closed.lock().unwrap(), vec![10]);

            // Verify guard.pending.replace also closes any displaced nid even if inserted directly.
            let (orphan_tx, orphan_rx) = oneshot::channel();
            state.lock().unwrap().pending = Some(PendingAsk {
                tx: orphan_tx,
                nid: 77,
            });
            // Acquire ask_lock? No, drop_pending_with clears pending first; to test replace path
            // directly, insert during notify_fn:
            let state2 = Arc::clone(&state);
            let closed2 = Arc::clone(&closed);
            let t3 = tokio::spawn(async move {
                ask_with(
                    &state2,
                    &ask_lock,
                    || {
                        let state2 = Arc::clone(&state2);
                        async move {
                            let (inj_tx, inj_rx) = oneshot::channel();
                            drop(inj_rx);
                            state2.lock().unwrap().pending = Some(PendingAsk {
                                tx: inj_tx,
                                nid: 88,
                            });
                            99
                        }
                    },
                    |nid| {
                        let closed2 = Arc::clone(&closed2);
                        async move {
                            closed2.lock().unwrap().push(nid);
                        }
                    },
                )
                .await
            });
            tokio::time::sleep(Duration::from_millis(20)).await;
            let active3 = state.lock().unwrap().pending.take().unwrap();
            assert_eq!(active3.nid, 99);
            let _ = active3.tx.send(Ok(()));
            assert!(t3.await.unwrap().is_ok());
            assert!(matches!(
                orphan_rx.await.unwrap(),
                Err(AgentError::Canceled(_))
            ));
            assert_eq!(*closed.lock().unwrap(), vec![10, 77, 88]);
        });
    }
}
