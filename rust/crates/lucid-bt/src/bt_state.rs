//! BlueZ + rfkill + PipeWire audio-card snapshot (`bt-snapshot`) and
//! event-driven watcher (`bt-watch`) replacing the 20s `bluetoothctl`/`rfkill`/`pactl`
//! polling loop in `Bt.qml`.

use futures_util::StreamExt;
use lucid_core::dbus::{val_str, val_str_list};
use lucid_core::die_with_parent;
use lucid_core::pulse::{
    PA_CONTEXT_FAILED, PA_CONTEXT_READY, PA_CONTEXT_TERMINATED, PA_SUBSCRIPTION_EVENT_CARD,
    PA_SUBSCRIPTION_EVENT_FACILITY_MASK, PA_SUBSCRIPTION_MASK_CARD, PulseLib,
};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::ffi::{CString, c_int, c_void};
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::runtime::Builder;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;
use zbus::message::Type as MsgType;
use zbus::{Connection, MatchRule, Message, MessageStream, OwnedObjectPath, OwnedVariant};

const BLUEZ_DEST: &str = "org.bluez";
const ADAPTER1_IFACE: &str = "org.bluez.Adapter1";
const DEVICE1_IFACE: &str = "org.bluez.Device1";
const OBEX_PUSH_UUID: &str = "00001105-0000-1000-8000-00805f9b34fb";
const DBUS_DEST: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";

const RFKILL_TYPE_BLUETOOTH: u8 = 2;
const RFKILL_OP_ADD: u8 = 0;

#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct AudioCard {
    pub name: String,
    pub active: String,
    pub profiles: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BtSnapshotOutput {
    address: String,
    alias: String,
    soft_blocked: bool,
    hard_blocked: bool,
    push_targets: Vec<String>,
    audio_cards: Vec<AudioCard>,
}

/// Verified via `rust-anything` (`wave12-helpers-rs`, `filter_bluez_cards_json`, 1051/1051 cases):
/// filter `pactl -f json list cards` output to `bluez_card.*` entries with available non-`off`
/// profiles sorted by descending priority.
#[must_use]
pub fn filter_bluez_cards(pactl_json: &str) -> Vec<AudioCard> {
    let raw = pactl_json.trim();
    if raw.is_empty() {
        return Vec::new();
    }
    let Ok(Value::Array(parsed)) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for card in parsed {
        let Value::Object(map) = card else {
            continue;
        };
        let Some(Value::String(name)) = map.get("name") else {
            continue;
        };
        if !name.starts_with("bluez_card.") {
            continue;
        }
        let active = match map.get("active_profile") {
            Some(Value::String(s)) => s.clone(),
            _ => String::new(),
        };
        let mut profiles: Vec<(i128, usize, String)> = Vec::new();
        if let Some(Value::Object(profs)) = map.get("profiles") {
            for (idx, (pname, pval)) in profs.iter().enumerate() {
                if pname == "off" {
                    continue;
                }
                let prio_num: i128 = if let Value::Object(pobj) = pval {
                    if pobj.get("available") == Some(&Value::Bool(false)) {
                        continue;
                    }
                    match pobj.get("priority") {
                        Some(Value::Number(num)) => num
                            .as_i64()
                            .map(i128::from)
                            .or_else(|| num.as_u64().map(i128::from))
                            .unwrap_or(0),
                        _ => 0,
                    }
                } else {
                    0
                };
                profiles.push((-prio_num, idx, pname.clone()));
            }
        }
        profiles.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        out.push(AudioCard {
            name: name.clone(),
            active,
            profiles: profiles.into_iter().map(|p| p.2).collect(),
        });
    }
    out
}

fn read_rfkill_blocked() -> (bool, bool) {
    let Ok(entries) = fs::read_dir(Path::new("/sys/class/rfkill")) else {
        return (false, false);
    };
    let mut soft = false;
    let mut hard = false;
    for entry in entries.flatten() {
        let dir = entry.path();
        let Ok(kind) = fs::read_to_string(dir.join("type")) else {
            continue;
        };
        if kind.trim() != "bluetooth" {
            continue;
        }
        if fs::read_to_string(dir.join("soft"))
            .ok()
            .is_some_and(|s| s.trim() == "1")
        {
            soft = true;
        }
        if fs::read_to_string(dir.join("hard"))
            .ok()
            .is_some_and(|s| s.trim() == "1")
        {
            hard = true;
        }
    }
    (soft, hard)
}

async fn query_bluez_state() -> (String, String, Vec<String>) {
    let Ok(Ok(conn)) = tokio::time::timeout(Duration::from_secs(2), Connection::system()).await
    else {
        return (String::new(), String::new(), Vec::new());
    };

    // Never D-Bus-activate bluetooth.service if it is stopped.
    let owner_ok = tokio::time::timeout(
        Duration::from_secs(1),
        conn.call_method(
            Some(DBUS_DEST),
            DBUS_PATH,
            Some(DBUS_DEST),
            "NameHasOwner",
            &(BLUEZ_DEST,),
        ),
    )
    .await;
    let has_owner = owner_ok
        .ok()
        .and_then(Result::ok)
        .and_then(|msg| msg.body().deserialize::<bool>().ok())
        .unwrap_or(false);
    if !has_owner {
        return (String::new(), String::new(), Vec::new());
    }

    let res = tokio::time::timeout(
        Duration::from_secs(2),
        conn.call_method(
            Some(BLUEZ_DEST),
            "/",
            Some("org.freedesktop.DBus.ObjectManager"),
            "GetManagedObjects",
            &(),
        ),
    )
    .await;
    type ManagedObjects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedVariant>>>;
    let Ok(Ok(msg)) = res else {
        return (String::new(), String::new(), Vec::new());
    };
    let Ok(objs) = msg.body().deserialize::<ManagedObjects>() else {
        return (String::new(), String::new(), Vec::new());
    };

    let mut paths: Vec<_> = objs.keys().collect();
    paths.sort_by(|a, b| a.as_str().cmp(b.as_str()));

    let mut address = String::new();
    let mut alias = String::new();
    let mut push_targets = BTreeSet::new();

    for path in paths {
        let Some(ifaces) = objs.get(path) else {
            continue;
        };
        if address.is_empty()
            && let Some(adapter) = ifaces.get(ADAPTER1_IFACE)
        {
            address = adapter
                .get("Address")
                .and_then(val_str)
                .unwrap_or_default()
                .trim()
                .to_ascii_uppercase();
            alias = adapter
                .get("Alias")
                .and_then(val_str)
                .unwrap_or_default()
                .trim()
                .to_owned();
        }
        if let Some(dev) = ifaces.get(DEVICE1_IFACE) {
            let uuids = dev.get("UUIDs").map(val_str_list).unwrap_or_default();
            if uuids.iter().any(|u| u.eq_ignore_ascii_case(OBEX_PUSH_UUID))
                && let Some(addr) = dev.get("Address").and_then(val_str)
            {
                let norm = addr.trim().to_ascii_uppercase();
                if !norm.is_empty() {
                    push_targets.insert(norm);
                }
            }
        }
    }

    (address, alias, push_targets.into_iter().collect())
}

async fn query_audio_cards() -> Vec<AudioCard> {
    let mut cmd = tokio::process::Command::new("pactl");
    cmd.args(["-f", "json", "list", "cards"]);
    cmd.kill_on_drop(true);
    let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(2), cmd.output()).await else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    filter_bluez_cards(&text)
}

/// Entrypoint for `lucid-rs bt-snapshot`.
pub fn run_bt_snapshot() -> i32 {
    let Ok(rt) = Builder::new_current_thread().enable_all().build() else {
        return 1;
    };
    let (soft_blocked, hard_blocked) = read_rfkill_blocked();
    let ((address, alias, push_targets), audio_cards) =
        rt.block_on(async { tokio::join!(query_bluez_state(), query_audio_cards()) });

    lucid_core::emit_json(&BtSnapshotOutput {
        address,
        alias,
        soft_blocked,
        hard_blocked,
        push_targets,
        audio_cards,
    });
    0
}

fn is_relevant_bluez_signal(msg: &Message) -> bool {
    let hdr = msg.header();
    let Some(iface) = hdr.interface().map(|i| i.as_str()) else {
        return true;
    };
    let member = hdr.member().map(|m| m.as_str()).unwrap_or("");
    if iface == PROPS_IFACE
        && member == "PropertiesChanged"
        && let Ok((prop_iface, changed, invalidated)) =
            msg.body()
                .deserialize::<(String, HashMap<String, OwnedVariant>, Vec<String>)>()
        && prop_iface == DEVICE1_IFACE
    {
        const RELEVANT_KEYS: [&str; 8] = [
            "UUIDs",
            "Connected",
            "Paired",
            "Bonded",
            "Trusted",
            "ServicesResolved",
            "Alias",
            "Address",
        ];
        return RELEVANT_KEYS
            .iter()
            .any(|k| changed.contains_key(*k) || invalidated.iter().any(|inv| inv == k));
    }
    true
}

fn poll_rfkill_fd(fd: libc::c_int, tx: &mpsc::UnboundedSender<()>) {
    // Drain initial RFKILL_OP_ADD state dump before polling for live changes.
    let mut buf = [0u8; 8];
    loop {
        // SAFETY: `fd` is open and `buf` is an 8-byte stack buffer.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast::<c_void>(), buf.len()) };
        if n <= 0 {
            break;
        }
    }

    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        pfd.revents = 0;
        // SAFETY: `pfd` points to one valid `pollfd`.
        let rc = unsafe { libc::poll(&mut pfd, 1, -1) };
        if rc < 0 {
            if io::Error::last_os_error().kind() == ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0
            && (pfd.revents & libc::POLLIN) == 0
        {
            break;
        }
        let mut bt_changed = false;
        let mut eof_or_err = false;
        loop {
            // SAFETY: `fd` is open and `buf` is an 8-byte stack buffer.
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast::<c_void>(), buf.len()) };
            if n == 0 {
                eof_or_err = true;
                break;
            }
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == ErrorKind::Interrupted {
                    continue;
                }
                if err.kind() != ErrorKind::WouldBlock {
                    eof_or_err = true;
                }
                break;
            }
            if n != 8 {
                break;
            }
            let kind = buf[4];
            let op = buf[5];
            if kind == RFKILL_TYPE_BLUETOOTH && op != RFKILL_OP_ADD {
                bt_changed = true;
            }
        }
        if bt_changed && tx.send(()).is_err() {
            break;
        }
        if eof_or_err || (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
            break;
        }
    }
}

fn spawn_rfkill_thread(tx: mpsc::UnboundedSender<()>) {
    std::thread::spawn(move || {
        let Ok(c_path) = CString::new("/dev/rfkill") else {
            return;
        };
        // SAFETY: `c_path` is NUL-terminated; opening `/dev/rfkill` read-only nonblocking.
        let fd = unsafe {
            libc::open(
                c_path.as_ptr(),
                libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return;
        }

        poll_rfkill_fd(fd, &tx);

        // SAFETY: `fd` was opened above and is closed once on exit.
        unsafe { libc::close(fd) };
    });
}

struct PaCardWatchState<'a> {
    pa: &'a PulseLib,
    mainloop: *mut c_void,
    tx: mpsc::UnboundedSender<()>,
    subscribed: AtomicBool,
    was_ready: AtomicBool,
}

unsafe extern "C" fn pa_subscribe_cb(_ctx: *mut c_void, t: u32, _idx: u32, userdata: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: `userdata` points to stack-pinned `PaCardWatchState` during `mainloop_run`.
    let st = unsafe { &*(userdata as *const PaCardWatchState<'_>) };
    if (t & PA_SUBSCRIPTION_EVENT_FACILITY_MASK) == PA_SUBSCRIPTION_EVENT_CARD
        && st.tx.send(()).is_err()
    {
        // SAFETY: `st.mainloop` is active on this thread.
        unsafe { (st.pa.mainloop_quit)(st.mainloop, 0) };
    }
}

unsafe extern "C" fn pa_state_cb(ctx: *mut c_void, userdata: *mut c_void) {
    if ctx.is_null() || userdata.is_null() {
        return;
    }
    // SAFETY: `userdata` points to stack-pinned `PaCardWatchState`.
    let st = unsafe { &*(userdata as *const PaCardWatchState<'_>) };
    // SAFETY: Valid `pa_context*`.
    let code = unsafe { (st.pa.context_get_state)(ctx) };
    match code {
        PA_CONTEXT_READY => {
            st.was_ready.store(true, Ordering::Relaxed);
            if !st.subscribed.swap(true, Ordering::SeqCst) {
                // SAFETY: Valid `ctx` and `userdata`.
                unsafe {
                    (st.pa.context_set_subscribe_callback)(ctx, Some(pa_subscribe_cb), userdata);
                    let op = (st.pa.context_subscribe)(
                        ctx,
                        PA_SUBSCRIPTION_MASK_CARD,
                        None,
                        ptr::null_mut(),
                    );
                    if !op.is_null() {
                        (st.pa.operation_unref)(op);
                    }
                }
            }
        }
        PA_CONTEXT_FAILED | PA_CONTEXT_TERMINATED => {
            // SAFETY: Exit code 1 triggers reconnect backoff.
            unsafe { (st.pa.mainloop_quit)(st.mainloop, 1) };
        }
        _ => {}
    }
}

fn spawn_pa_card_thread(tx: mpsc::UnboundedSender<()>) {
    std::thread::spawn(move || {
        let Some(pa) = PulseLib::open() else {
            return;
        };
        let mut backoff_secs = 1u64;
        loop {
            if tx.is_closed() {
                return;
            }
            // SAFETY: Standard libpulse mainloop lifecycle on this dedicated thread.
            let (rc, was_ready) = unsafe {
                let ml = (pa.mainloop_new)();
                if ml.is_null() {
                    return;
                }
                let api = (pa.mainloop_get_api)(ml);
                if api.is_null() {
                    (pa.mainloop_free)(ml);
                    return;
                }
                let app = c"lucid-rs-bt-watch";
                let ctx = (pa.context_new)(api, app.as_ptr());
                if ctx.is_null() {
                    (pa.mainloop_free)(ml);
                    return;
                }
                let mut state = PaCardWatchState {
                    pa: &pa,
                    mainloop: ml,
                    tx: tx.clone(),
                    subscribed: AtomicBool::new(false),
                    was_ready: AtomicBool::new(false),
                };
                let ud = (&raw mut state).cast::<c_void>();
                (pa.context_set_state_callback)(ctx, Some(pa_state_cb), ud);
                let conn_rc = (pa.context_connect)(ctx, ptr::null(), 0, ptr::null());
                let mut ret: c_int = 1;
                if conn_rc >= 0 {
                    let _ = (pa.mainloop_run)(ml, &raw mut ret);
                }
                let was_ready = state.was_ready.load(Ordering::Relaxed);
                (pa.context_set_subscribe_callback)(ctx, None, ptr::null_mut());
                (pa.context_set_state_callback)(ctx, None, ptr::null_mut());
                (pa.context_disconnect)(ctx);
                (pa.context_unref)(ctx);
                (pa.mainloop_free)(ml);
                (ret, was_ready)
            };
            if rc == 0 || tx.is_closed() {
                return;
            }
            if was_ready {
                backoff_secs = 1;
            }
            for _ in 0..backoff_secs {
                if tx.is_closed() {
                    return;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
            backoff_secs = (backoff_secs * 2).min(30);
        }
    });
}

fn emit_changed() -> io::Result<()> {
    let stdout = io::stdout();
    let mut lock = stdout.lock();
    lock.write_all(b"changed\n")?;
    lock.flush()
}

/// Entrypoint for `lucid-rs bt-watch`.
pub fn run_bt_watch() -> i32 {
    die_with_parent();

    let Ok(rt) = Builder::new_current_thread().enable_all().build() else {
        return 1;
    };

    rt.block_on(async {
        let Ok(conn) = Connection::system().await else {
            return 1;
        };
        let Ok(bluez_rule) = MatchRule::builder()
            .msg_type(MsgType::Signal)
            .sender(BLUEZ_DEST)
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
            .arg(0, BLUEZ_DEST)
            .build()
        else {
            return 1;
        };

        let Ok(mut bluez_stream) = MessageStream::for_match_rule(bluez_rule, &conn, None).await
        else {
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

        let (tx, mut rx) = mpsc::unbounded_channel();
        spawn_rfkill_thread(tx.clone());
        spawn_pa_card_thread(tx);

        let mut rx_open = true;
        let mut sigterm_open = true;
        let mut sigint_open = true;
        let mut debounce_pending = false;
        let debounce = tokio::time::sleep(Duration::from_millis(150));
        tokio::pin!(debounce);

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
                item = bluez_stream.next() => {
                    let Some(Ok(msg)) = item else { return 1; };
                    if is_relevant_bluez_signal(&msg) {
                        debounce_pending = true;
                        debounce.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(150));
                    }
                }
                item = owner_stream.next() => {
                    let Some(Ok(_)) = item else { return 1; };
                    debounce_pending = true;
                    debounce.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(150));
                }
                ev = rx.recv(), if rx_open => {
                    match ev {
                        Some(()) => {
                            debounce_pending = true;
                            debounce.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(150));
                        }
                        None => {
                            rx_open = false;
                        }
                    }
                }
                () = &mut debounce, if debounce_pending => {
                    debounce_pending = false;
                    if let Err(e) = emit_changed() {
                        return if e.kind() == ErrorKind::BrokenPipe { 0 } else { 1 };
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
    fn filters_bluez_cards_and_sorts_by_priority() {
        let sample = r#"[
            {"name":"alsa_card.pci-0000_04_00.6","active_profile":"analog-stereo","profiles":{"off":{"available":true,"priority":0},"analog-stereo":{"available":true,"priority":100}}},
            {"name":"bluez_card.AA_BB_CC","active_profile":"a2dp-sink","profiles":{"off":{"available":true,"priority":0},"hfp":{"available":true,"priority":10},"a2dp-sink":{"available":true,"priority":50},"unavailable":{"available":false,"priority":999}}}
        ]"#;
        let cards = filter_bluez_cards(sample);
        assert_eq!(
            cards,
            vec![AudioCard {
                name: "bluez_card.AA_BB_CC".to_owned(),
                active: "a2dp-sink".to_owned(),
                profiles: vec!["a2dp-sink".to_owned(), "hfp".to_owned()],
            }]
        );
    }

    #[test]
    fn handles_invalid_json_gracefully() {
        assert!(filter_bluez_cards("not json").is_empty());
        assert!(filter_bluez_cards("").is_empty());
    }

    #[test]
    fn rfkill_poll_exits_cleanly_on_eof() {
        let mut fds = [-1i32; 2];
        // SAFETY: `fds` is a valid 2-element stack buffer.
        assert_eq!(
            unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) },
            0
        );
        let (rfd, wfd) = (fds[0], fds[1]);
        let (tx, mut rx) = mpsc::unbounded_channel();

        let reader = std::thread::spawn(move || {
            poll_rfkill_fd(rfd, &tx);
            // SAFETY: `rfd` is owned here and closed once.
            unsafe { libc::close(rfd) };
        });

        // Give reader a moment to drain initial non-blocking read, then send a BT rfkill change and close.
        std::thread::sleep(Duration::from_millis(20));
        let pkt: [u8; 8] = [0, 0, 0, 0, RFKILL_TYPE_BLUETOOTH, 2, 1, 0];
        // SAFETY: `wfd` is valid and `pkt` is 8 bytes.
        let wn = unsafe { libc::write(wfd, pkt.as_ptr().cast::<c_void>(), pkt.len()) };
        assert_eq!(wn, 8);
        // SAFETY: `wfd` is closed once to trigger EOF/POLLHUP.
        unsafe { libc::close(wfd) };

        reader
            .join()
            .expect("rfkill reader thread exits cleanly on EOF");
        assert_eq!(rx.try_recv(), Ok(()));
    }
}
