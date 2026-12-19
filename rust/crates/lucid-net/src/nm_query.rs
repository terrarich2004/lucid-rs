use crate::format::{
    ConnectionInfo, DeviceInfo, NetInfoOutput, NmSettings, WifiSecret, empty_detail,
    format_connection_detail, format_wifi_secret, link_speed, nm_connectivity_str,
    nm_device_state_str, nm_device_type_str, parse_address_data, parse_ip6_nameservers,
    parse_nameserver_data, val_ssid,
};
use lucid_core::dbus::{
    strip_dbus_error_msg, val_bool, val_obj_path, val_obj_paths, val_str, val_u32,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use tokio::task::JoinSet;
use zbus::{Connection, OwnedObjectPath, OwnedVariant as OwnedValue};

const NM_DEST: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_ROOT_PATH: &str = "/org/freedesktop";
const NM_SETTINGS_PATH: &str = "/org/freedesktop/NetworkManager/Settings";
const NM_SETTINGS_IFACE: &str = "org.freedesktop.NetworkManager.Settings";
const NM_CONN_IFACE: &str = "org.freedesktop.NetworkManager.Settings.Connection";
const NM_DEV_IFACE: &str = "org.freedesktop.NetworkManager.Device";
const NM_AC_IFACE: &str = "org.freedesktop.NetworkManager.Connection.Active";
const NM_IP4_IFACE: &str = "org.freedesktop.NetworkManager.IP4Config";
const NM_IP6_IFACE: &str = "org.freedesktop.NetworkManager.IP6Config";
const NM_WIFI_IFACE: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const NM_AP_IFACE: &str = "org.freedesktop.NetworkManager.AccessPoint";

type RawManagedObjects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>;
pub(crate) type ManagedMap = HashMap<String, HashMap<String, HashMap<String, OwnedValue>>>;

pub(crate) async fn get_all_props(
    conn: &Connection,
    path: &str,
    iface: &str,
) -> Result<HashMap<String, OwnedValue>, zbus::Error> {
    let msg = conn
        .call_method(
            Some(NM_DEST),
            path,
            Some("org.freedesktop.DBus.Properties"),
            "GetAll",
            &(iface,),
        )
        .await?;
    msg.body().deserialize::<HashMap<String, OwnedValue>>()
}

async fn get_all_props_logged(
    conn: &Connection,
    path: &str,
    iface: &str,
) -> HashMap<String, OwnedValue> {
    match get_all_props(conn, path, iface).await {
        Ok(props) => props,
        Err(err) => {
            eprintln!(
                "lucid-rs netinfo: GetAll {path} ({iface}) failed: {}",
                strip_dbus_error_msg(&err)
            );
            HashMap::new()
        }
    }
}

async fn get_managed_objects(conn: &Connection) -> Result<ManagedMap, zbus::Error> {
    let msg = conn
        .call_method(
            Some(NM_DEST),
            NM_ROOT_PATH,
            Some("org.freedesktop.DBus.ObjectManager"),
            "GetManagedObjects",
            &(),
        )
        .await?;
    let raw = msg.body().deserialize::<RawManagedObjects>()?;
    Ok(raw
        .into_iter()
        .map(|(path, ifaces)| (path.as_str().to_owned(), ifaces))
        .collect())
}

async fn list_connections(conn: &Connection) -> Result<Vec<OwnedObjectPath>, zbus::Error> {
    let msg = conn
        .call_method(
            Some(NM_DEST),
            NM_SETTINGS_PATH,
            Some(NM_SETTINGS_IFACE),
            "ListConnections",
            &(),
        )
        .await?;
    msg.body().deserialize::<Vec<OwnedObjectPath>>()
}

async fn fetch_connection_settings(
    conn: &Connection,
    conn_paths: Vec<OwnedObjectPath>,
) -> Vec<(OwnedObjectPath, NmSettings)> {
    let mut set = JoinSet::new();
    for cp in conn_paths {
        let conn = conn.clone();
        set.spawn(async move {
            let s_msg = match conn
                .call_method(
                    Some(NM_DEST),
                    cp.as_str(),
                    Some(NM_CONN_IFACE),
                    "GetSettings",
                    &(),
                )
                .await
            {
                Ok(m) => m,
                Err(e) => {
                    eprintln!(
                        "lucid-rs netinfo: GetSettings {} failed: {}",
                        cp.as_str(),
                        strip_dbus_error_msg(&e)
                    );
                    return None;
                }
            };
            match s_msg.body().deserialize::<NmSettings>() {
                Ok(settings) => Some((cp, settings)),
                Err(e) => {
                    eprintln!(
                        "lucid-rs netinfo: decode settings {} failed: {e}",
                        cp.as_str()
                    );
                    None
                }
            }
        });
    }
    let mut out = Vec::new();
    while let Some(res) = set.join_next().await {
        if let Ok(Some(pair)) = res {
            out.push(pair);
        }
    }
    out
}

fn iface_props<'a>(
    objs: &'a ManagedMap,
    path: &str,
    iface: &str,
) -> Option<&'a HashMap<String, OwnedValue>> {
    objs.get(path)?.get(iface)
}

fn build_connections(
    conn_settings: &[NmSettings],
    active_by_uuid: &HashMap<String, String>,
) -> Vec<ConnectionInfo> {
    let mut connections = Vec::with_capacity(conn_settings.len());
    for settings in conn_settings {
        let Some(csec) = settings.get("connection") else {
            continue;
        };
        let kind = csec.get("type").and_then(val_str).unwrap_or_default();
        if kind == "loopback" {
            continue;
        }
        let name = csec.get("id").and_then(val_str).unwrap_or_default();
        let uuid = csec.get("uuid").and_then(val_str).unwrap_or_default();
        let autoconnect = csec.get("autoconnect").and_then(val_bool).unwrap_or(true);
        let active_dev = active_by_uuid.get(&uuid);
        let active = active_dev.is_some();
        let device = active_dev.cloned().unwrap_or_default();
        let vpn = kind == "vpn" || kind == "wireguard";
        connections.push(ConnectionInfo {
            name,
            uuid,
            kind,
            device,
            active,
            autoconnect,
            vpn,
        });
    }
    connections.sort_by(|a, b| {
        (!a.active)
            .cmp(&!b.active)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    connections
}

pub(crate) fn build_nm_summary_from_objects(
    objs: &ManagedMap,
    conn_settings: &[NmSettings],
) -> Result<NetInfoOutput, String> {
    let nm_props = iface_props(objs, NM_PATH, NM_DEST)
        .ok_or_else(|| "missing /org/freedesktop/NetworkManager object".to_owned())?;

    let connectivity = nm_props
        .get("Connectivity")
        .and_then(val_u32)
        .map(nm_connectivity_str)
        .unwrap_or("")
        .to_owned();

    let all_device_paths = nm_props
        .get("AllDevices")
        .map(val_obj_paths)
        .unwrap_or_default();

    let mut dev_iface_by_path: HashMap<String, String> = HashMap::new();
    let mut devices: Vec<DeviceInfo> = Vec::new();
    let mut active_wifi_rate = String::new();

    for dp in &all_device_paths {
        let Some(dprops) = iface_props(objs, dp, NM_DEV_IFACE) else {
            continue;
        };
        if dprops.is_empty() {
            continue;
        }
        let name = dprops
            .get("Interface")
            .and_then(val_str)
            .unwrap_or_default();
        dev_iface_by_path.insert(dp.clone(), name.clone());

        let dev_type_code = dprops.get("DeviceType").and_then(val_u32).unwrap_or(0);
        let kind = nm_device_type_str(dev_type_code).to_owned();
        if kind == "loopback" || kind == "wifi-p2p" {
            continue;
        }

        let mac = dprops
            .get("HwAddress")
            .and_then(val_str)
            .unwrap_or_default();
        let mtu = dprops.get("Mtu").and_then(val_u32).unwrap_or(0);
        let state_code = dprops.get("State").and_then(val_u32).unwrap_or(0);

        let mut connection_name = String::new();
        let mut ac_flags = 0u32;
        if let Some(ac_path) = dprops.get("ActiveConnection").and_then(val_obj_path)
            && ac_path != "/"
            && let Some(ac_props) = iface_props(objs, &ac_path, NM_AC_IFACE)
        {
            connection_name = ac_props.get("Id").and_then(val_str).unwrap_or_default();
            ac_flags = ac_props.get("StateFlags").and_then(val_u32).unwrap_or(0);
        }

        let mut ip4 = Vec::new();
        let mut gw4 = String::new();
        let mut dns4 = Vec::new();
        if let Some(ip4_path) = dprops.get("Ip4Config").and_then(val_obj_path)
            && ip4_path != "/"
            && let Some(p) = iface_props(objs, &ip4_path, NM_IP4_IFACE)
        {
            if let Some(v) = p.get("AddressData") {
                ip4 = parse_address_data(v);
            }
            gw4 = p.get("Gateway").and_then(val_str).unwrap_or_default();
            if let Some(v) = p.get("NameserverData") {
                dns4 = parse_nameserver_data(v);
            }
        }

        let mut ip6 = Vec::new();
        let mut gw6 = String::new();
        let mut dns6 = Vec::new();
        if let Some(ip6_path) = dprops.get("Ip6Config").and_then(val_obj_path)
            && ip6_path != "/"
            && let Some(p) = iface_props(objs, &ip6_path, NM_IP6_IFACE)
        {
            if let Some(v) = p.get("AddressData") {
                ip6 = parse_address_data(v);
            }
            gw6 = p.get("Gateway").and_then(val_str).unwrap_or_default();
            if let Some(v) = p.get("Nameservers") {
                dns6 = parse_ip6_nameservers(v);
            }
            if dns6.is_empty()
                && let Some(v) = p.get("NameserverData")
            {
                dns6 = parse_nameserver_data(v);
            }
        }

        if dev_type_code == 2
            && active_wifi_rate.is_empty()
            && let Some(wprops) = iface_props(objs, dp, NM_WIFI_IFACE)
            && let Some(ap_path) = wprops.get("ActiveAccessPoint").and_then(val_obj_path)
            && ap_path != "/"
            && let Some(ap_props) = iface_props(objs, &ap_path, NM_AP_IFACE)
            && let Some(kbps) = ap_props.get("MaxBitrate").and_then(val_u32)
            && kbps > 0
        {
            active_wifi_rate = format!("{} Mbit/s", kbps / 1000);
        }

        let speed = link_speed(&name);
        let state = nm_device_state_str(state_code, ac_flags).to_owned();

        devices.push(DeviceInfo {
            name,
            kind,
            mac,
            mtu,
            state,
            state_code,
            connection: connection_name,
            ip4,
            gw4,
            dns4,
            ip6,
            gw6,
            dns6,
            speed,
            rate: String::new(),
        });
    }

    for dev in &mut devices {
        if dev.kind == "wifi" {
            dev.rate.clone_from(&active_wifi_rate);
        }
    }

    let active_paths = nm_props
        .get("ActiveConnections")
        .map(val_obj_paths)
        .unwrap_or_default();
    let mut active_by_uuid: HashMap<String, String> = HashMap::new();
    for acp in active_paths {
        let Some(ac_props) = iface_props(objs, &acp, NM_AC_IFACE) else {
            continue;
        };
        let Some(uuid) = ac_props.get("Uuid").and_then(val_str) else {
            continue;
        };
        let dev_name = ac_props
            .get("Devices")
            .map(val_obj_paths)
            .and_then(|paths| paths.into_iter().next())
            .and_then(|dp| dev_iface_by_path.get(&dp).cloned())
            .unwrap_or_default();
        active_by_uuid.insert(uuid, dev_name);
    }

    let connections = build_connections(conn_settings, &active_by_uuid);
    Ok(NetInfoOutput {
        connectivity,
        devices,
        connections,
    })
}

async fn query_nm_summary_fallback(
    conn: &Connection,
    conn_paths_prefetched: Option<Vec<OwnedObjectPath>>,
) -> Result<NetInfoOutput, String> {
    let nm_props = get_all_props(conn, NM_PATH, NM_DEST)
        .await
        .map_err(|e| format!("NetworkManager GetAll failed: {}", strip_dbus_error_msg(&e)))?;

    let connectivity = nm_props
        .get("Connectivity")
        .and_then(val_u32)
        .map(nm_connectivity_str)
        .unwrap_or("")
        .to_owned();

    let all_device_paths = nm_props
        .get("AllDevices")
        .map(val_obj_paths)
        .unwrap_or_default();

    let mut dev_iface_by_path: HashMap<String, String> = HashMap::new();
    let mut devices: Vec<DeviceInfo> = Vec::new();
    let mut active_wifi_rate = String::new();
    let mut ac_cache: HashMap<String, HashMap<String, OwnedValue>> = HashMap::new();

    for dp in &all_device_paths {
        let dprops = get_all_props_logged(conn, dp, NM_DEV_IFACE).await;
        if dprops.is_empty() {
            continue;
        }
        let name = dprops
            .get("Interface")
            .and_then(val_str)
            .unwrap_or_default();
        dev_iface_by_path.insert(dp.clone(), name.clone());

        let dev_type_code = dprops.get("DeviceType").and_then(val_u32).unwrap_or(0);
        let kind = nm_device_type_str(dev_type_code).to_owned();
        if kind == "loopback" || kind == "wifi-p2p" {
            continue;
        }

        let mac = dprops
            .get("HwAddress")
            .and_then(val_str)
            .unwrap_or_default();
        let mtu = dprops.get("Mtu").and_then(val_u32).unwrap_or(0);
        let state_code = dprops.get("State").and_then(val_u32).unwrap_or(0);

        let mut connection_name = String::new();
        let mut ac_flags = 0u32;
        if let Some(ac_path) = dprops.get("ActiveConnection").and_then(val_obj_path)
            && ac_path != "/"
        {
            let ac_props = if let Some(cached) = ac_cache.get(&ac_path) {
                cached
            } else {
                let fetched = get_all_props_logged(conn, &ac_path, NM_AC_IFACE).await;
                ac_cache.entry(ac_path.clone()).or_insert(fetched)
            };
            connection_name = ac_props.get("Id").and_then(val_str).unwrap_or_default();
            ac_flags = ac_props.get("StateFlags").and_then(val_u32).unwrap_or(0);
        }

        let mut ip4 = Vec::new();
        let mut gw4 = String::new();
        let mut dns4 = Vec::new();
        if let Some(ip4_path) = dprops.get("Ip4Config").and_then(val_obj_path)
            && ip4_path != "/"
        {
            let p = get_all_props_logged(conn, &ip4_path, NM_IP4_IFACE).await;
            if let Some(v) = p.get("AddressData") {
                ip4 = parse_address_data(v);
            }
            gw4 = p.get("Gateway").and_then(val_str).unwrap_or_default();
            if let Some(v) = p.get("NameserverData") {
                dns4 = parse_nameserver_data(v);
            }
        }

        let mut ip6 = Vec::new();
        let mut gw6 = String::new();
        let mut dns6 = Vec::new();
        if let Some(ip6_path) = dprops.get("Ip6Config").and_then(val_obj_path)
            && ip6_path != "/"
        {
            let p = get_all_props_logged(conn, &ip6_path, NM_IP6_IFACE).await;
            if let Some(v) = p.get("AddressData") {
                ip6 = parse_address_data(v);
            }
            gw6 = p.get("Gateway").and_then(val_str).unwrap_or_default();
            if let Some(v) = p.get("Nameservers") {
                dns6 = parse_ip6_nameservers(v);
            }
            if dns6.is_empty()
                && let Some(v) = p.get("NameserverData")
            {
                dns6 = parse_nameserver_data(v);
            }
        }

        if dev_type_code == 2 && active_wifi_rate.is_empty() {
            let wprops = get_all_props_logged(conn, dp, NM_WIFI_IFACE).await;
            if let Some(ap_path) = wprops.get("ActiveAccessPoint").and_then(val_obj_path)
                && ap_path != "/"
            {
                let ap_props = get_all_props_logged(conn, &ap_path, NM_AP_IFACE).await;
                if let Some(kbps) = ap_props.get("MaxBitrate").and_then(val_u32)
                    && kbps > 0
                {
                    active_wifi_rate = format!("{} Mbit/s", kbps / 1000);
                }
            }
        }

        let speed = link_speed(&name);
        let state = nm_device_state_str(state_code, ac_flags).to_owned();

        devices.push(DeviceInfo {
            name,
            kind,
            mac,
            mtu,
            state,
            state_code,
            connection: connection_name,
            ip4,
            gw4,
            dns4,
            ip6,
            gw6,
            dns6,
            speed,
            rate: String::new(),
        });
    }

    for dev in &mut devices {
        if dev.kind == "wifi" {
            dev.rate.clone_from(&active_wifi_rate);
        }
    }

    let active_paths = nm_props
        .get("ActiveConnections")
        .map(val_obj_paths)
        .unwrap_or_default();
    let mut active_by_uuid: HashMap<String, String> = HashMap::new();
    for acp in active_paths {
        let ac_props = if let Some(cached) = ac_cache.get(&acp) {
            cached.clone()
        } else {
            get_all_props_logged(conn, &acp, NM_AC_IFACE).await
        };
        let Some(uuid) = ac_props.get("Uuid").and_then(val_str) else {
            continue;
        };
        let dev_name = ac_props
            .get("Devices")
            .map(val_obj_paths)
            .and_then(|paths| paths.into_iter().next())
            .and_then(|dp| dev_iface_by_path.get(&dp).cloned())
            .unwrap_or_default();
        active_by_uuid.insert(uuid, dev_name);
    }

    let conn_paths = match conn_paths_prefetched {
        Some(paths) => paths,
        None => list_connections(conn).await.unwrap_or_default(),
    };
    let conn_settings: Vec<NmSettings> = fetch_connection_settings(conn, conn_paths)
        .await
        .into_iter()
        .map(|(_, s)| s)
        .collect();
    let connections = build_connections(&conn_settings, &active_by_uuid);

    Ok(NetInfoOutput {
        connectivity,
        devices,
        connections,
    })
}

pub(crate) async fn query_nm_summary() -> Result<NetInfoOutput, String> {
    let conn = Connection::system()
        .await
        .map_err(|e| format!("system dbus failed: {e}"))?;

    let (managed_res, list_res) = tokio::join!(get_managed_objects(&conn), list_connections(&conn));

    match managed_res {
        Ok(objs) => {
            let conn_paths = match list_res {
                Ok(paths) => paths,
                Err(_) => iface_props(&objs, NM_SETTINGS_PATH, NM_SETTINGS_IFACE)
                    .and_then(|p| p.get("Connections"))
                    .map(val_obj_paths)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|p| OwnedObjectPath::try_from(p).ok())
                    .collect(),
            };
            let conn_settings: Vec<NmSettings> = fetch_connection_settings(&conn, conn_paths)
                .await
                .into_iter()
                .map(|(_, s)| s)
                .collect();
            build_nm_summary_from_objects(&objs, &conn_settings)
        }
        Err(err) => {
            eprintln!(
                "lucid-rs netinfo: GetManagedObjects failed ({}), falling back to GetAll",
                strip_dbus_error_msg(&err)
            );
            query_nm_summary_fallback(&conn, list_res.ok()).await
        }
    }
}

pub(crate) async fn query_connection_detail(uuid: &str) -> Value {
    let Ok(conn) = Connection::system().await else {
        return empty_detail(uuid);
    };
    let Ok(path_msg) = conn
        .call_method(
            Some(NM_DEST),
            NM_SETTINGS_PATH,
            Some(NM_SETTINGS_IFACE),
            "GetConnectionByUuid",
            &(uuid,),
        )
        .await
    else {
        return empty_detail(uuid);
    };
    let Ok(conn_path) = path_msg.body().deserialize::<OwnedObjectPath>() else {
        return empty_detail(uuid);
    };
    let Ok(s_msg) = conn
        .call_method(
            Some(NM_DEST),
            conn_path.as_str(),
            Some(NM_CONN_IFACE),
            "GetSettings",
            &(),
        )
        .await
    else {
        return empty_detail(uuid);
    };
    let Ok(settings) = s_msg.body().deserialize::<NmSettings>() else {
        return empty_detail(uuid);
    };
    format_connection_detail(uuid, &settings)
}

fn collect_wifi_candidates(
    ssid: &str,
    active_uuids: &HashSet<String>,
    items: impl IntoIterator<Item = (OwnedObjectPath, NmSettings)>,
) -> Vec<(bool, bool, OwnedObjectPath, NmSettings)> {
    let mut candidates = Vec::new();
    for (cp, settings) in items {
        let Some(csec) = settings.get("connection") else {
            continue;
        };
        if csec.get("type").and_then(val_str).as_deref() != Some("802-11-wireless") {
            continue;
        }
        let Some(found_ssid) = settings
            .get("802-11-wireless")
            .and_then(|w| w.get("ssid"))
            .and_then(val_ssid)
        else {
            continue;
        };
        if found_ssid != ssid {
            continue;
        }
        let uuid = csec.get("uuid").and_then(val_str).unwrap_or_default();
        let name = csec.get("id").and_then(val_str).unwrap_or_default();
        let is_active = active_uuids.contains(&uuid);
        candidates.push((!is_active, name != ssid, cp, settings));
    }
    candidates.sort_by_key(|c| (c.0, c.1));
    candidates
}

pub(crate) async fn query_wifi_secret(ssid: &str) -> WifiSecret {
    let empty = WifiSecret {
        ssid: ssid.to_owned(),
        found: false,
        security: String::new(),
        hidden: false,
        psk: String::new(),
        agent_owned: false,
        qr: Vec::new(),
    };
    let Ok(conn) = Connection::system().await else {
        return empty;
    };

    let (managed_res, list_res) = tokio::join!(get_managed_objects(&conn), list_connections(&conn));

    let mut active_uuids = HashSet::new();
    let mut active_wifi_paths: Vec<OwnedObjectPath> = Vec::new();
    let mut all_conn_paths: Vec<OwnedObjectPath> = list_res.unwrap_or_default();

    if let Ok(objs) = managed_res {
        if let Some(nm_props) = iface_props(&objs, NM_PATH, NM_DEST) {
            for acp in nm_props
                .get("ActiveConnections")
                .map(val_obj_paths)
                .unwrap_or_default()
            {
                if let Some(ac_props) = iface_props(&objs, &acp, NM_AC_IFACE) {
                    if let Some(uuid) = ac_props.get("Uuid").and_then(val_str) {
                        active_uuids.insert(uuid);
                    }
                    if ac_props.get("Type").and_then(val_str).as_deref() == Some("802-11-wireless")
                        && let Some(cp) = ac_props.get("Connection").and_then(val_obj_path)
                        && cp != "/"
                        && let Ok(obj_path) = OwnedObjectPath::try_from(cp)
                    {
                        active_wifi_paths.push(obj_path);
                    }
                }
            }
        }
        if all_conn_paths.is_empty()
            && let Some(sprops) = iface_props(&objs, NM_SETTINGS_PATH, NM_SETTINGS_IFACE)
        {
            all_conn_paths = sprops
                .get("Connections")
                .map(val_obj_paths)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|p| OwnedObjectPath::try_from(p).ok())
                .collect();
        }
    } else {
        let Ok(nm_props) = get_all_props(&conn, NM_PATH, NM_DEST).await else {
            return empty;
        };
        let active_paths = nm_props
            .get("ActiveConnections")
            .map(val_obj_paths)
            .unwrap_or_default();
        let mut active_set = JoinSet::new();
        for acp in active_paths {
            let conn = conn.clone();
            active_set.spawn(async move { get_all_props_logged(&conn, &acp, NM_AC_IFACE).await });
        }
        while let Some(res) = active_set.join_next().await {
            if let Ok(ac_props) = res {
                if let Some(uuid) = ac_props.get("Uuid").and_then(val_str) {
                    active_uuids.insert(uuid);
                }
                if ac_props.get("Type").and_then(val_str).as_deref() == Some("802-11-wireless")
                    && let Some(cp) = ac_props.get("Connection").and_then(val_obj_path)
                    && cp != "/"
                    && let Ok(obj_path) = OwnedObjectPath::try_from(cp)
                {
                    active_wifi_paths.push(obj_path);
                }
            }
        }
    }

    // Query active wireless profiles first; if an active profile matches `ssid`, we can avoid
    // querying unrelated inactive profiles.
    let mut queried: HashSet<String> = HashSet::new();
    let mut candidates = Vec::new();
    if !active_wifi_paths.is_empty() {
        for p in &active_wifi_paths {
            queried.insert(p.as_str().to_owned());
        }
        let active_settings = fetch_connection_settings(&conn, active_wifi_paths).await;
        candidates = collect_wifi_candidates(ssid, &active_uuids, active_settings);
    }

    if candidates.is_empty() {
        let remaining: Vec<OwnedObjectPath> = all_conn_paths
            .into_iter()
            .filter(|p| !queried.contains(p.as_str()))
            .collect();
        if !remaining.is_empty() {
            let rest_settings = fetch_connection_settings(&conn, remaining).await;
            candidates = collect_wifi_candidates(ssid, &active_uuids, rest_settings);
        }
    }

    let Some((_, _, best_path, best_settings)) = candidates.into_iter().next() else {
        return empty;
    };

    // GetSecrets may legitimately fail (e.g. agent-owned secrets or insufficient permissions);
    // return non-secret metadata gracefully instead of failing the whole request.
    let secrets = match conn
        .call_method(
            Some(NM_DEST),
            best_path.as_str(),
            Some(NM_CONN_IFACE),
            "GetSecrets",
            &("802-11-wireless-security",),
        )
        .await
    {
        Ok(sec_msg) => sec_msg
            .body()
            .deserialize::<NmSettings>()
            .unwrap_or_default(),
        Err(_) => HashMap::new(),
    };

    format_wifi_secret(ssid, &best_settings, &secrets)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::Variant as ZValue;

    fn ov<T>(v: T) -> OwnedValue
    where
        T: Into<ZValue<'static>>,
    {
        let variant: ZValue<'static> = v.into();
        variant.try_into().expect("OwnedValue conversion")
    }

    fn make_obj(path: &str) -> OwnedObjectPath {
        OwnedObjectPath::try_from(path).unwrap()
    }

    #[test]
    fn managed_objects_builds_summary_and_reuses_active_connections() {
        let mut objs: ManagedMap = HashMap::new();

        // /org/freedesktop/NetworkManager
        let mut nm_props = HashMap::new();
        nm_props.insert("Connectivity".to_owned(), ov(4u32));
        nm_props.insert(
            "AllDevices".to_owned(),
            ov(vec![
                make_obj("/org/freedesktop/NetworkManager/Devices/1"),
                make_obj("/org/freedesktop/NetworkManager/Devices/2"),
            ]),
        );
        nm_props.insert(
            "ActiveConnections".to_owned(),
            ov(vec![make_obj(
                "/org/freedesktop/NetworkManager/ActiveConnection/1",
            )]),
        );
        objs.insert(
            NM_PATH.to_owned(),
            HashMap::from([(NM_DEST.to_owned(), nm_props)]),
        );

        // Devices/1 (loopback - filtered out of devices)
        let mut lo_props = HashMap::new();
        lo_props.insert("Interface".to_owned(), ov("lo"));
        lo_props.insert("DeviceType".to_owned(), ov(32u32));
        objs.insert(
            "/org/freedesktop/NetworkManager/Devices/1".to_owned(),
            HashMap::from([(NM_DEV_IFACE.to_owned(), lo_props)]),
        );

        // Devices/2 (wifi)
        let mut dev_props = HashMap::new();
        dev_props.insert("Interface".to_owned(), ov("wlan0"));
        dev_props.insert("DeviceType".to_owned(), ov(2u32));
        dev_props.insert("HwAddress".to_owned(), ov("AA:BB:CC:DD:EE:FF"));
        dev_props.insert("Mtu".to_owned(), ov(1500u32));
        dev_props.insert("State".to_owned(), ov(100u32));
        dev_props.insert(
            "ActiveConnection".to_owned(),
            ov(make_obj(
                "/org/freedesktop/NetworkManager/ActiveConnection/1",
            )),
        );
        dev_props.insert(
            "Ip4Config".to_owned(),
            ov(make_obj("/org/freedesktop/NetworkManager/IP4Config/1")),
        );
        dev_props.insert(
            "Ip6Config".to_owned(),
            ov(make_obj("/org/freedesktop/NetworkManager/IP6Config/1")),
        );

        let mut wifi_props = HashMap::new();
        wifi_props.insert(
            "ActiveAccessPoint".to_owned(),
            ov(make_obj("/org/freedesktop/NetworkManager/AccessPoint/1")),
        );

        objs.insert(
            "/org/freedesktop/NetworkManager/Devices/2".to_owned(),
            HashMap::from([
                (NM_DEV_IFACE.to_owned(), dev_props),
                (NM_WIFI_IFACE.to_owned(), wifi_props),
            ]),
        );

        // AccessPoint/1
        let mut ap_props = HashMap::new();
        ap_props.insert("MaxBitrate".to_owned(), ov(65_000u32));
        objs.insert(
            "/org/freedesktop/NetworkManager/AccessPoint/1".to_owned(),
            HashMap::from([(NM_AP_IFACE.to_owned(), ap_props)]),
        );

        // ActiveConnection/1 (used for both device connection name and active_by_uuid)
        let mut ac_props = HashMap::new();
        ac_props.insert("Id".to_owned(), ov("CafeNet"));
        ac_props.insert("Uuid".to_owned(), ov("uuid-cafe"));
        ac_props.insert("StateFlags".to_owned(), ov(0x80u32));
        ac_props.insert(
            "Devices".to_owned(),
            ov(vec![make_obj("/org/freedesktop/NetworkManager/Devices/2")]),
        );
        objs.insert(
            "/org/freedesktop/NetworkManager/ActiveConnection/1".to_owned(),
            HashMap::from([(NM_AC_IFACE.to_owned(), ac_props)]),
        );

        // IP4Config/1
        let mut addr4 = HashMap::new();
        addr4.insert("address", ZValue::from("192.168.1.50"));
        addr4.insert("prefix", ZValue::from(24u32));
        let mut dns4_entry = HashMap::new();
        dns4_entry.insert("address", ZValue::from("1.1.1.1"));
        let mut ip4_props = HashMap::new();
        ip4_props.insert("AddressData".to_owned(), ov(vec![addr4]));
        ip4_props.insert("Gateway".to_owned(), ov("192.168.1.1"));
        ip4_props.insert("NameserverData".to_owned(), ov(vec![dns4_entry]));
        objs.insert(
            "/org/freedesktop/NetworkManager/IP4Config/1".to_owned(),
            HashMap::from([(NM_IP4_IFACE.to_owned(), ip4_props)]),
        );

        // IP6Config/1
        let ip6_props = HashMap::new();
        objs.insert(
            "/org/freedesktop/NetworkManager/IP6Config/1".to_owned(),
            HashMap::from([(NM_IP6_IFACE.to_owned(), ip6_props)]),
        );

        // Settings
        let mut s1: NmSettings = HashMap::new();
        let mut c1 = HashMap::new();
        c1.insert("id".to_owned(), ov("CafeNet"));
        c1.insert("uuid".to_owned(), ov("uuid-cafe"));
        c1.insert("type".to_owned(), ov("802-11-wireless"));
        c1.insert("autoconnect".to_owned(), ov(true));
        s1.insert("connection".to_owned(), c1);

        let mut s2: NmSettings = HashMap::new();
        let mut c2 = HashMap::new();
        c2.insert("id".to_owned(), ov("WorkVPN"));
        c2.insert("uuid".to_owned(), ov("uuid-vpn"));
        c2.insert("type".to_owned(), ov("wireguard"));
        c2.insert("autoconnect".to_owned(), ov(false));
        s2.insert("connection".to_owned(), c2);

        let summary = build_nm_summary_from_objects(&objs, &[s2, s1]).unwrap();
        assert_eq!(summary.connectivity, "full");
        assert_eq!(summary.devices.len(), 1);
        assert_eq!(summary.devices[0].name, "wlan0");
        assert_eq!(summary.devices[0].state, "connected (externally)");
        assert_eq!(summary.devices[0].connection, "CafeNet");
        assert_eq!(summary.devices[0].ip4, vec!["192.168.1.50/24"]);
        assert_eq!(summary.devices[0].gw4, "192.168.1.1");
        assert_eq!(summary.devices[0].dns4, vec!["1.1.1.1"]);
        assert_eq!(summary.devices[0].rate, "65 Mbit/s");

        assert_eq!(summary.connections.len(), 2);
        // Active connection sorted first
        assert_eq!(summary.connections[0].name, "CafeNet");
        assert!(summary.connections[0].active);
        assert_eq!(summary.connections[0].device, "wlan0");
        assert!(!summary.connections[0].vpn);
        assert_eq!(summary.connections[1].name, "WorkVPN");
        assert!(!summary.connections[1].active);
        assert!(summary.connections[1].vpn);
    }

    #[test]
    fn managed_objects_missing_root_propagates_error() {
        let objs: ManagedMap = HashMap::new();
        let err = build_nm_summary_from_objects(&objs, &[]).err().unwrap();
        assert!(err.contains("missing /org/freedesktop/NetworkManager"));
    }

    #[test]
    fn get_all_props_returns_error_for_nonexistent_object() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            if let Ok(conn) = Connection::session().await {
                let res = get_all_props(
                    &conn,
                    "/org/lucid/nonexistent/test/object",
                    "org.freedesktop.NetworkManager",
                )
                .await;
                assert!(res.is_err());
            }
        });
    }

    #[test]
    fn selective_wifi_candidates_prioritize_active_and_exact_name() {
        let make_wifi = |id: &str, uuid: &str, ssid: &str| {
            let mut s: NmSettings = HashMap::new();
            let mut c = HashMap::new();
            c.insert("id".to_owned(), ov(id.to_owned()));
            c.insert("uuid".to_owned(), ov(uuid.to_owned()));
            c.insert("type".to_owned(), ov("802-11-wireless"));
            s.insert("connection".to_owned(), c);
            let mut w = HashMap::new();
            w.insert("ssid".to_owned(), ov(ssid.as_bytes().to_vec()));
            s.insert("802-11-wireless".to_owned(), w);
            s
        };

        let active_uuids = HashSet::from(["uuid-active".to_owned()]);
        let items = vec![
            (
                make_obj("/org/freedesktop/NetworkManager/Settings/1"),
                make_wifi("OtherName", "uuid-1", "HomeNet"),
            ),
            (
                make_obj("/org/freedesktop/NetworkManager/Settings/2"),
                make_wifi("HomeNet", "uuid-active", "HomeNet"),
            ),
            (
                make_obj("/org/freedesktop/NetworkManager/Settings/3"),
                make_wifi("WrongSsid", "uuid-3", "GuestNet"),
            ),
        ];

        let ranked = collect_wifi_candidates("HomeNet", &active_uuids, items);
        assert_eq!(ranked.len(), 2);
        assert_eq!(
            ranked[0].2.as_str(),
            "/org/freedesktop/NetworkManager/Settings/2"
        );
    }
}
