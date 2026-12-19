use lucid_core::dbus::{
    strip_dbus_error_msg, unwrap_val, val_bool, val_i64, val_str, val_str_list,
};
use std::collections::HashMap;
use std::time::Duration;
use zbus::{Connection, OwnedVariant as OwnedValue, Variant as ZValue};

pub(super) const SERVICE: &str = "org.kde.kdeconnect";
pub(super) const DAEMON_PATH: &str = "/modules/kdeconnect";
pub(super) const DAEMON_IFACE: &str = "org.kde.kdeconnect.daemon";
pub(super) const DEVICE_IFACE: &str = "org.kde.kdeconnect.device";
pub(super) const PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";
const INTROSPECT_IFACE: &str = "org.freedesktop.DBus.Introspectable";
pub(super) const DBUS_DEST: &str = "org.freedesktop.DBus";
pub(super) const DBUS_PATH: &str = "/org/freedesktop/DBus";
const DBUS_TIMEOUT: Duration = Duration::from_secs(4);

pub(super) fn device_path(dev_id: &str) -> String {
    format!("{DAEMON_PATH}/devices/{dev_id}")
}

pub(super) fn plugin_iface(name: &str) -> String {
    format!("{DEVICE_IFACE}.{name}")
}

pub(super) fn p_str(props: &HashMap<String, OwnedValue>, k: &str) -> String {
    props.get(k).and_then(val_str).unwrap_or_default()
}

pub(super) fn p_bool(props: &HashMap<String, OwnedValue>, k: &str) -> bool {
    props.get(k).and_then(val_bool).unwrap_or(false)
}

pub(super) fn p_i64(props: &HashMap<String, OwnedValue>, k: &str, default: i64) -> i64 {
    let Some(v) = props.get(k) else {
        return default;
    };
    if let Some(n) = val_i64(v) {
        return n;
    }
    match unwrap_val(v) {
        ZValue::I16(n) => i64::from(*n),
        ZValue::U16(n) => i64::from(*n),
        ZValue::U8(n) => i64::from(*n),
        ZValue::F64(n) => *n as i64,
        _ => default,
    }
}

pub(super) fn p_str_list(props: &HashMap<String, OwnedValue>, k: &str) -> Vec<String> {
    props.get(k).map(val_str_list).unwrap_or_default()
}

pub(super) fn format_zbus_err(err: &zbus::Error) -> String {
    match err {
        zbus::Error::MethodError(name, msg, _) => {
            if msg.as_deref().is_some_and(|s| !s.is_empty()) {
                strip_dbus_error_msg(err)
            } else {
                name.as_str().to_owned()
            }
        }
        other => strip_dbus_error_msg(other),
    }
}

pub(super) async fn call_at_result<B, R>(
    conn: &Connection,
    dest: &str,
    path: &str,
    iface: &str,
    method: &str,
    body: &B,
) -> Result<R, String>
where
    B: serde::ser::Serialize + zbus::zvariant::DynamicType,
    R: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
{
    let reply = tokio::time::timeout(
        DBUS_TIMEOUT,
        conn.call_method(Some(dest), path, Some(iface), method, body),
    )
    .await
    .map_err(|_| format!("D-Bus call {iface}.{method} timed out"))?
    .map_err(|e| format_zbus_err(&e))?;
    reply
        .body()
        .deserialize::<R>()
        .map_err(|e| format_zbus_err(&e))
}

pub(super) async fn call_result<B, R>(
    conn: &Connection,
    path: &str,
    iface: &str,
    method: &str,
    body: &B,
) -> Result<R, String>
where
    B: serde::ser::Serialize + zbus::zvariant::DynamicType,
    R: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
{
    call_at_result(conn, SERVICE, path, iface, method, body).await
}

pub(super) async fn try_call_at<B, R>(
    conn: &Connection,
    dest: &str,
    path: &str,
    iface: &str,
    method: &str,
    body: &B,
) -> Option<R>
where
    B: serde::ser::Serialize + zbus::zvariant::DynamicType,
    R: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
{
    call_at_result(conn, dest, path, iface, method, body)
        .await
        .ok()
}

pub(super) async fn try_call<B, R>(
    conn: &Connection,
    path: &str,
    iface: &str,
    method: &str,
    body: &B,
) -> Option<R>
where
    B: serde::ser::Serialize + zbus::zvariant::DynamicType,
    R: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
{
    call_result(conn, path, iface, method, body).await.ok()
}

pub(super) async fn get_all(
    conn: &Connection,
    path: &str,
    iface: &str,
) -> HashMap<String, OwnedValue> {
    try_call::<_, HashMap<String, OwnedValue>>(conn, path, PROPS_IFACE, "GetAll", &(iface,))
        .await
        .unwrap_or_default()
}

pub(super) async fn set_prop(
    conn: &Connection,
    path: &str,
    iface: &str,
    name: &str,
    val: ZValue<'_>,
) -> Result<(), String> {
    call_result::<_, ()>(conn, path, PROPS_IFACE, "Set", &(iface, name, val)).await
}

pub(super) async fn set_number(
    conn: &Connection,
    path: &str,
    iface: &str,
    name: &str,
    val: i64,
) -> Result<(), String> {
    if call_result::<_, ()>(
        conn,
        path,
        PROPS_IFACE,
        "Set",
        &(iface, name, ZValue::I64(val)),
    )
    .await
    .is_ok()
        || call_result::<_, ()>(
            conn,
            path,
            PROPS_IFACE,
            "Set",
            &(iface, name, ZValue::I32(val as i32)),
        )
        .await
        .is_ok()
        || call_result::<_, ()>(
            conn,
            path,
            PROPS_IFACE,
            "Set",
            &(iface, name, ZValue::U32(val.max(0) as u32)),
        )
        .await
        .is_ok()
    {
        return Ok(());
    }
    call_result::<_, ()>(
        conn,
        path,
        PROPS_IFACE,
        "Set",
        &(iface, name, ZValue::F64(val as f64)),
    )
    .await
}

pub(super) async fn call_number(
    conn: &Connection,
    path: &str,
    iface: &str,
    method: &str,
    val: i64,
) -> Result<(), String> {
    if call_result::<_, ()>(conn, path, iface, method, &(val as i32,))
        .await
        .is_ok()
        || call_result::<_, ()>(conn, path, iface, method, &(val,))
            .await
            .is_ok()
        || call_result::<_, ()>(conn, path, iface, method, &(val.max(0) as u32,))
            .await
            .is_ok()
    {
        return Ok(());
    }
    call_result::<_, ()>(conn, path, iface, method, &(val as f64,)).await
}

pub(super) async fn call_str_number(
    conn: &Connection,
    path: &str,
    iface: &str,
    method: &str,
    s: &str,
    val: i64,
) -> Result<(), String> {
    if call_result::<_, ()>(conn, path, iface, method, &(s, val as i32))
        .await
        .is_ok()
        || call_result::<_, ()>(conn, path, iface, method, &(s, val))
            .await
            .is_ok()
        || call_result::<_, ()>(conn, path, iface, method, &(s, val.max(0) as u32))
            .await
            .is_ok()
    {
        return Ok(());
    }
    call_result::<_, ()>(conn, path, iface, method, &(s, val as f64)).await
}

pub(super) fn extract_node_children(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let needle = "<node name=\"";
    let mut rest = xml;
    while let Some(pos) = rest.find(needle) {
        let after = &rest[pos + needle.len()..];
        let Some(end_q) = after.find('"') else {
            break;
        };
        let name = &after[..end_q];
        let after_q = after[end_q + 1..].trim_start();
        if after_q.starts_with("/>") && !name.is_empty() && !name.contains('/') {
            out.push(name.to_owned());
        }
        rest = &after[end_q + 1..];
    }
    out
}

pub(super) async fn children(conn: &Connection, path: &str) -> Vec<String> {
    let Some(xml) = try_call::<_, String>(conn, path, INTROSPECT_IFACE, "Introspect", &()).await
    else {
        return Vec::new();
    };
    extract_node_children(&xml)
}
