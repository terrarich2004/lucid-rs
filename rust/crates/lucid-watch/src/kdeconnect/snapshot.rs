use super::dbus::{
    DAEMON_IFACE, DAEMON_PATH, DEVICE_IFACE, children, device_path, get_all, p_bool, p_i64, p_str,
    p_str_list, plugin_iface, try_call,
};
use futures_util::future::join_all;
use serde_json::{Map, Value, json};
use zbus::Connection;

async fn notifications(conn: &Connection, base: &str) -> Vec<Value> {
    let p_iface = plugin_iface("notifications");
    let Some(nids) = try_call::<_, Vec<String>>(
        conn,
        &format!("{base}/notifications"),
        &p_iface,
        "activeNotifications",
        &(),
    )
    .await
    else {
        return Vec::new();
    };

    let n_iface = format!("{p_iface}.notification");
    let props_list = join_all(nids.iter().map(|nid| {
        let path = format!("{base}/notifications/{nid}");
        let iface = n_iface.clone();
        async move { get_all(conn, &path, &iface).await }
    }))
    .await;

    let mut out = Vec::with_capacity(nids.len());
    for (nid, p) in nids.into_iter().zip(props_list) {
        if p.is_empty() {
            continue;
        }
        let icon = if p_bool(&p, "hasIcon") {
            p_str(&p, "iconPath")
        } else {
            String::new()
        };
        out.push(json!({
            "id": nid,
            "app": p_str(&p, "appName"),
            "title": p_str(&p, "title"),
            "text": p_str(&p, "text"),
            "ticker": p_str(&p, "ticker"),
            "icon": icon,
            "dismissable": p_bool(&p, "dismissable"),
            "replyId": p_str(&p, "replyId"),
            "silent": p_bool(&p, "silent"),
        }));
    }
    out
}

async fn plugin_state(conn: &Connection, base: &str, nodes: &[String]) -> Map<String, Value> {
    let has = |n: &str| nodes.iter().any(|x| x == n);

    let fut_battery = async {
        if !has("battery") {
            return None;
        }
        let p = get_all(conn, &format!("{base}/battery"), &plugin_iface("battery")).await;
        (!p.is_empty()).then(|| {
            json!({
                "charge": p_i64(&p, "charge", -1),
                "charging": p_bool(&p, "isCharging"),
            })
        })
    };

    let fut_signal = async {
        if !has("connectivity_report") {
            return None;
        }
        let p = get_all(
            conn,
            &format!("{base}/connectivity_report"),
            &plugin_iface("connectivity_report"),
        )
        .await;
        (!p.is_empty()).then(|| {
            json!({
                "type": p_str(&p, "cellularNetworkType"),
                "strength": p_i64(&p, "cellularNetworkStrength", -1),
            })
        })
    };

    let fut_locked = async {
        if !has("lockdevice") {
            return None;
        }
        let p = get_all(
            conn,
            &format!("{base}/lockdevice"),
            &plugin_iface("lockdevice"),
        )
        .await;
        (!p.is_empty()).then(|| json!(p_bool(&p, "isLocked")))
    };

    let fut_sftp = async {
        if !has("sftp") {
            return None;
        }
        let sftp_iface = plugin_iface("sftp");
        let sftp_path = format!("{base}/sftp");
        let mounted = try_call::<_, bool>(conn, &sftp_path, &sftp_iface, "isMounted", &())
            .await
            .unwrap_or(false);
        let point = if mounted {
            try_call::<_, String>(conn, &sftp_path, &sftp_iface, "mountPoint", &())
                .await
                .unwrap_or_default()
        } else {
            String::new()
        };
        Some(json!({ "mounted": mounted, "point": point }))
    };

    let fut_commands = async {
        if !has("remotecommands") {
            return None;
        }
        let p = get_all(
            conn,
            &format!("{base}/remotecommands"),
            &plugin_iface("remotecommands"),
        )
        .await;
        let raw = p_str(&p, "commands");
        let parsed: Map<String, Value> = serde_json::from_str(&raw).unwrap_or_default();
        let cmds: Vec<Value> = parsed
            .into_iter()
            .map(|(k, v)| {
                let name = v
                    .get("name")
                    .and_then(|x| x.as_str())
                    .unwrap_or(&k)
                    .to_owned();
                let cmd = v
                    .get("command")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_owned();
                json!({ "key": k, "name": name, "cmd": cmd })
            })
            .collect();
        Some(Value::Array(cmds))
    };

    let fut_share = async {
        if !has("share") {
            return None;
        }
        let p = get_all(conn, &format!("{base}/share"), &plugin_iface("share")).await;
        Some(json!({ "dest": p_str(&p, "destUrl") }))
    };

    let fut_mpris = async {
        if !has("mprisremote") {
            return None;
        }
        let p = get_all(
            conn,
            &format!("{base}/mprisremote"),
            &plugin_iface("mprisremote"),
        )
        .await;
        if p.is_empty() {
            return None;
        }
        let art = {
            let a = p_str(&p, "albumArtUrl");
            if a.is_empty() {
                p_str(&p, "localAlbumArtUrl")
            } else {
                a
            }
        };
        Some(json!({
            "player": p_str(&p, "player"),
            "players": p_str_list(&p, "playerList"),
            "playing": p_bool(&p, "isPlaying"),
            "title": p_str(&p, "title"),
            "artist": p_str(&p, "artist"),
            "album": p_str(&p, "album"),
            "length": p_i64(&p, "length", 0),
            "position": p_i64(&p, "position", 0),
            "volume": p_i64(&p, "volume", -1),
            "canSeek": p_bool(&p, "canSeek"),
            "art": art,
        }))
    };

    let fut_sinks = async {
        if !has("remotesystemvolume") {
            return None;
        }
        let raw = try_call::<_, String>(
            conn,
            &format!("{base}/remotesystemvolume"),
            &plugin_iface("remotesystemvolume"),
            "sinks",
            &(),
        )
        .await
        .unwrap_or_default();
        let sinks: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!([]));
        Some(sinks)
    };

    let fut_keyboard = async {
        if !has("remotekeyboard") {
            return None;
        }
        let p = get_all(
            conn,
            &format!("{base}/remotekeyboard"),
            &plugin_iface("remotekeyboard"),
        )
        .await;
        Some(json!(p_bool(&p, "remoteState")))
    };

    let fut_notifs = async {
        if !has("notifications") {
            return None;
        }
        Some(Value::Array(notifications(conn, base).await))
    };

    let (battery, signal, locked, sftp, commands, share, mpris, sinks, keyboard, notifs) = tokio::join!(
        fut_battery,
        fut_signal,
        fut_locked,
        fut_sftp,
        fut_commands,
        fut_share,
        fut_mpris,
        fut_sinks,
        fut_keyboard,
        fut_notifs
    );

    let mut out = Map::new();
    if let Some(v) = battery {
        out.insert("battery".into(), v);
    }
    if let Some(v) = signal {
        out.insert("signal".into(), v);
    }
    if let Some(v) = locked {
        out.insert("locked".into(), v);
    }
    if let Some(v) = sftp {
        out.insert("sftp".into(), v);
    }
    if let Some(v) = commands {
        out.insert("commands".into(), v);
    }
    if let Some(v) = share {
        out.insert("share".into(), v);
    }
    if let Some(v) = mpris {
        out.insert("mpris".into(), v);
    }
    if let Some(v) = sinks {
        out.insert("sinks".into(), v);
    }
    if let Some(v) = keyboard {
        out.insert("keyboard".into(), v);
    }
    if let Some(v) = notifs {
        out.insert("notifications".into(), v);
    }
    out
}

async fn build_device_entry(
    conn: &Connection,
    dev_id: String,
) -> Option<(bool, bool, String, Value)> {
    let base = device_path(&dev_id);
    let p = get_all(conn, &base, DEVICE_IFACE).await;
    if p.is_empty() {
        return None;
    }
    let reachable = p_bool(&p, "isReachable");
    let paired = p_bool(&p, "isPaired");
    let name = {
        let n = p_str(&p, "name");
        if n.is_empty() { dev_id.clone() } else { n }
    };
    let (nodes, loaded_opt) = tokio::join!(
        async {
            if reachable {
                children(conn, &base).await
            } else {
                Vec::new()
            }
        },
        try_call::<_, Vec<String>>(conn, &base, DEVICE_IFACE, "loadedPlugins", &()),
    );
    let mut loaded = loaded_opt.unwrap_or_default();
    loaded.sort();
    let mut supported = p_str_list(&p, "supportedPlugins");
    supported.sort();

    let dev_type = {
        let t = p_str(&p, "type");
        if t.is_empty() {
            "unknown".to_owned()
        } else {
            t
        }
    };
    let mut dev = Map::new();
    dev.insert("id".into(), json!(dev_id));
    dev.insert("name".into(), json!(name.clone()));
    dev.insert("type".into(), json!(dev_type));
    dev.insert("reachable".into(), json!(reachable));
    dev.insert("paired".into(), json!(paired));
    dev.insert("pairRequested".into(), json!(p_bool(&p, "isPairRequested")));
    dev.insert(
        "pairRequestedByPeer".into(),
        json!(p_bool(&p, "isPairRequestedByPeer")),
    );
    dev.insert("pairState".into(), json!(p_i64(&p, "pairState", 0)));
    dev.insert("key".into(), json!(p_str(&p, "verificationKey")));
    dev.insert(
        "addresses".into(),
        json!(p_str_list(&p, "reachableAddresses")),
    );
    dev.insert("links".into(), json!(p_str_list(&p, "activeProviderNames")));
    dev.insert("supported".into(), json!(supported));
    dev.insert("loaded".into(), json!(loaded));
    dev.insert("plugins".into(), json!(nodes));

    let pstate = plugin_state(conn, &base, &nodes).await;
    for (k, v) in pstate {
        dev.insert(k, v);
    }
    Some((!reachable, !paired, name.to_lowercase(), Value::Object(dev)))
}

pub(super) async fn build_snapshot(conn: &Connection, present: bool) -> Value {
    if !present {
        return json!({
            "t": "state",
            "running": false,
            "devices": [],
            "selfId": "",
            "selfName": "",
            "backends": [],
            "requests": [],
        });
    }

    let (ids_opt, name_opt, self_id_opt, daemon, lp_opt) = tokio::join!(
        try_call::<_, Vec<String>>(conn, DAEMON_PATH, DAEMON_IFACE, "devices", &()),
        try_call::<_, String>(conn, DAEMON_PATH, DAEMON_IFACE, "announcedName", &()),
        try_call::<_, String>(conn, DAEMON_PATH, DAEMON_IFACE, "selfId", &()),
        get_all(conn, DAEMON_PATH, DAEMON_IFACE),
        try_call::<_, Vec<String>>(conn, DAEMON_PATH, DAEMON_IFACE, "linkProviders", &()),
    );

    let ids = ids_opt.unwrap_or_default();
    let mut devices: Vec<_> = join_all(ids.into_iter().map(|id| build_device_entry(conn, id)))
        .await
        .into_iter()
        .flatten()
        .collect();

    devices.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let sorted_devs: Vec<Value> = devices.into_iter().map(|d| d.3).collect();

    let name = name_opt.unwrap_or_default();
    let self_id = self_id_opt.unwrap_or_default();
    let lp = lp_opt.unwrap_or_default();
    let backends: Vec<Value> = lp
        .into_iter()
        .filter_map(|entry| {
            let bits: Vec<&str> = entry.split('|').collect();
            (bits.len() >= 3).then(|| json!({ "name": bits[0], "enabled": bits[2] == "enabled" }))
        })
        .collect();

    json!({
        "t": "state",
        "running": true,
        "selfId": self_id,
        "selfName": name,
        "backends": backends,
        "requests": p_str_list(&daemon, "pairingRequests"),
        "devices": sorted_devs,
    })
}
