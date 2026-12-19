//! Shared D-Bus service constants and desktop notification helper for `lucid-bt`.

use std::collections::HashMap;
use std::time::Duration;
use zbus::{Connection, Variant};

pub(crate) const BLUEZ: &str = "org.bluez";
pub(crate) const OBEX: &str = "org.bluez.obex";
pub(crate) const OBEX_PATH: &str = "/org/bluez/obex";
pub(crate) const NOTIFY: &str = "org.freedesktop.Notifications";
pub(crate) const NOTIFY_PATH: &str = "/org/freedesktop/Notifications";
pub(crate) const PROPS: &str = "org.freedesktop.DBus.Properties";

pub(crate) struct NotificationSpec<'a> {
    pub(crate) summary: &'a str,
    pub(crate) body: &'a str,
    pub(crate) actions: &'a [&'a str],
    pub(crate) hints: HashMap<&'a str, Variant<'a>>,
    pub(crate) replace: u32,
    pub(crate) expire: i32,
}

pub(crate) async fn send_notification(
    conn: &Connection,
    tag: &str,
    spec: NotificationSpec<'_>,
) -> u32 {
    let res = tokio::time::timeout(
        Duration::from_secs(3),
        conn.call_method(
            Some(NOTIFY),
            NOTIFY_PATH,
            Some(NOTIFY),
            "Notify",
            &(
                "Bluetooth",
                spec.replace,
                "bluetooth",
                spec.summary,
                spec.body,
                spec.actions,
                spec.hints,
                spec.expire,
            ),
        ),
    )
    .await;
    match res {
        Ok(Ok(msg)) => msg.body().deserialize::<u32>().unwrap_or(0),
        Ok(Err(e)) => {
            eprintln!("{tag}: notify failed: {e}");
            0
        }
        Err(_) => {
            eprintln!("{tag}: notify timed out");
            0
        }
    }
}

pub(crate) async fn close_notification(conn: &Connection, nid: u32) {
    if nid == 0 {
        return;
    }
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        conn.call_method(
            Some(NOTIFY),
            NOTIFY_PATH,
            Some(NOTIFY),
            "CloseNotification",
            &(nid,),
        ),
    )
    .await;
}
