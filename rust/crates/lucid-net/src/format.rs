use crate::qr::{build_wifi_qr_payload, qr_rows};
use lucid_core::dbus::{unwrap_val, val_bool, val_i64, val_str, val_str_list, val_u32};
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr};
use zbus::{OwnedVariant as OwnedValue, Variant as ZValue};

pub(crate) type NmSettings = HashMap<String, HashMap<String, OwnedValue>>;

#[derive(Serialize)]
pub(crate) struct NetInfoOutput {
    pub(crate) connectivity: String,
    pub(crate) devices: Vec<DeviceInfo>,
    pub(crate) connections: Vec<ConnectionInfo>,
}

#[derive(Serialize)]
pub(crate) struct DeviceInfo {
    pub(crate) name: String,
    #[serde(rename = "type")]
    pub(crate) kind: String,
    pub(crate) mac: String,
    pub(crate) mtu: u32,
    pub(crate) state: String,
    #[serde(rename = "stateCode")]
    pub(crate) state_code: u32,
    pub(crate) connection: String,
    pub(crate) ip4: Vec<String>,
    pub(crate) gw4: String,
    pub(crate) dns4: Vec<String>,
    pub(crate) ip6: Vec<String>,
    pub(crate) gw6: String,
    pub(crate) dns6: Vec<String>,
    pub(crate) speed: i64,
    pub(crate) rate: String,
}

#[derive(Serialize)]
pub(crate) struct ConnectionInfo {
    pub(crate) name: String,
    pub(crate) uuid: String,
    #[serde(rename = "type")]
    pub(crate) kind: String,
    pub(crate) device: String,
    pub(crate) active: bool,
    pub(crate) autoconnect: bool,
    pub(crate) vpn: bool,
}

#[derive(Serialize)]
pub(crate) struct WifiSecret {
    pub(crate) ssid: String,
    pub(crate) found: bool,
    pub(crate) security: String,
    pub(crate) hidden: bool,
    pub(crate) psk: String,
    #[serde(rename = "agentOwned")]
    pub(crate) agent_owned: bool,
    pub(crate) qr: Vec<String>,
}

fn val_bytes(v: &OwnedValue) -> Option<Vec<u8>> {
    let ZValue::Array(arr) = unwrap_val(v) else {
        return None;
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr.iter() {
        let ZValue::U8(b) = unwrap_val(item) else {
            return None;
        };
        out.push(*b);
    }
    Some(out)
}

pub(crate) fn val_ssid(v: &OwnedValue) -> Option<String> {
    match unwrap_val(v) {
        ZValue::Str(s) => Some(s.as_str().to_owned()),
        _ => val_bytes(v).map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
    }
}

fn nm_bool_str(val: bool) -> &'static str {
    if val { "yes" } else { "no" }
}

fn nm_metered_str(code: u32) -> &'static str {
    match code {
        1 => "yes",
        2 => "no",
        3 => "guess-yes",
        4 => "guess-no",
        _ => "unknown",
    }
}

fn parse_legacy_ipv4_addresses(v: &OwnedValue) -> (Vec<String>, String) {
    let ZValue::Array(arr) = unwrap_val(v) else {
        return (Vec::new(), String::new());
    };
    let mut addrs = Vec::new();
    let mut gw = String::new();
    for item in arr.iter() {
        let ZValue::Array(tuple) = unwrap_val(item) else {
            continue;
        };
        let mut nums = [0u32; 3];
        let mut count = 0usize;
        for elem in tuple.iter().take(3) {
            if let Some(n) = match unwrap_val(elem) {
                ZValue::U32(u) => Some(*u),
                ZValue::I32(i) => u32::try_from(*i).ok(),
                _ => None,
            } {
                nums[count] = n;
                count += 1;
            }
        }
        if count >= 2 {
            let ip = Ipv4Addr::from(nums[0].to_ne_bytes());
            addrs.push(format!("{ip}/{}", nums[1]));
            if count >= 3 && gw.is_empty() && nums[2] != 0 {
                gw = Ipv4Addr::from(nums[2].to_ne_bytes()).to_string();
            }
        }
    }
    (addrs, gw)
}

fn parse_ipv4_dns_u32(v: &OwnedValue) -> Vec<String> {
    let ZValue::Array(arr) = unwrap_val(v) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr.iter() {
        if let ZValue::U32(ip) = unwrap_val(item) {
            out.push(Ipv4Addr::from(ip.to_ne_bytes()).to_string());
        }
    }
    out
}

pub(crate) fn nm_connectivity_str(code: u32) -> &'static str {
    match code {
        1 => "none",
        2 => "portal",
        3 => "limited",
        4 => "full",
        _ => "unknown",
    }
}

pub(crate) fn nm_device_type_str(code: u32) -> &'static str {
    match code {
        1 => "ethernet",
        2 => "wifi",
        5 => "bt",
        6 => "olpc-mesh",
        7 => "wimax",
        8 => "modem",
        9 => "infiniband",
        10 => "bond",
        11 => "vlan",
        12 => "adsl",
        13 => "bridge",
        14 => "generic",
        15 => "team",
        16 => "tun",
        17 => "ip-tunnel",
        18 => "macvlan",
        19 => "vxlan",
        20 => "veth",
        21 => "macsec",
        22 => "dummy",
        23 => "ppp",
        24 => "ovs-interface",
        25 => "ovs-port",
        26 => "ovs-bridge",
        27 => "wpan",
        28 => "6lowpan",
        29 => "wireguard",
        30 => "wifi-p2p",
        31 => "vrf",
        32 => "loopback",
        _ => "unknown",
    }
}

pub(crate) fn nm_device_state_str(state_code: u32, ac_state_flags: u32) -> &'static str {
    let base = match state_code {
        0 => "unknown",
        10 => "unmanaged",
        20 => "unavailable",
        30 => "disconnected",
        40 => "prepare",
        50 => "config",
        60 => "need-auth",
        70 => "ip-config",
        80 => "ip-check",
        90 => "secondaries",
        100 => "connected",
        110 => "deactivating",
        120 => "failed",
        _ => "unknown",
    };
    if state_code == 100 && (ac_state_flags & 0x80) != 0 {
        "connected (externally)"
    } else {
        base
    }
}

pub(crate) fn link_speed(dev: &str) -> i64 {
    let path = format!("/sys/class/net/{dev}/speed");
    let Ok(text) = std::fs::read_to_string(path) else {
        return 0;
    };
    match text.trim().parse::<i64>() {
        Ok(v) if v > 0 => v,
        _ => 0,
    }
}

pub(crate) fn parse_address_data(v: &OwnedValue) -> Vec<String> {
    let ZValue::Array(arr) = unwrap_val(v) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr.iter() {
        let ZValue::Dict(dict) = unwrap_val(item) else {
            continue;
        };
        let mut address = None::<String>;
        let mut prefix = None::<u32>;
        for (k, val) in dict.iter() {
            if let ZValue::Str(ks) = unwrap_val(k) {
                match ks.as_str() {
                    "address" => {
                        if let ZValue::Str(s) = unwrap_val(val) {
                            address = Some(s.as_str().to_owned());
                        }
                    }
                    "prefix" => {
                        if let ZValue::U32(p) = unwrap_val(val) {
                            prefix = Some(*p);
                        }
                    }
                    _ => {}
                }
            }
        }
        if let (Some(addr), Some(pfx)) = (address, prefix) {
            out.push(format!("{addr}/{pfx}"));
        }
    }
    out
}

pub(crate) fn parse_nameserver_data(v: &OwnedValue) -> Vec<String> {
    let ZValue::Array(arr) = unwrap_val(v) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr.iter() {
        let ZValue::Dict(dict) = unwrap_val(item) else {
            continue;
        };
        for (k, val) in dict.iter() {
            if let ZValue::Str(ks) = unwrap_val(k)
                && ks.as_str() == "address"
                && let ZValue::Str(s) = unwrap_val(val)
            {
                out.push(s.as_str().to_owned());
            }
        }
    }
    out
}

pub(crate) fn parse_ip6_nameservers(v: &OwnedValue) -> Vec<String> {
    let ZValue::Array(arr) = unwrap_val(v) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr.iter() {
        let ZValue::Array(bytes) = unwrap_val(item) else {
            continue;
        };
        let mut octets = [0u8; 16];
        let mut count = 0usize;
        for b in bytes.iter() {
            if count >= 16 {
                break;
            }
            if let ZValue::U8(byte) = unwrap_val(b) {
                octets[count] = *byte;
                count += 1;
            }
        }
        if count == 16 {
            out.push(Ipv6Addr::from(octets).to_string());
        }
    }
    out
}

pub(crate) fn format_connection_detail(uuid: &str, settings: &NmSettings) -> Value {
    let mut map = Map::new();
    map.insert("uuid".to_owned(), Value::String(uuid.to_owned()));

    let ipv4 = settings.get("ipv4");
    let ipv6 = settings.get("ipv6");
    let conn_sec = settings.get("connection");

    let ipv4_method = ipv4
        .and_then(|s| s.get("method"))
        .and_then(val_str)
        .unwrap_or_default();
    map.insert("ipv4.method".to_owned(), Value::String(ipv4_method));

    let mut addrs = ipv4
        .and_then(|s| s.get("address-data"))
        .map(parse_address_data)
        .unwrap_or_default();
    let mut legacy_gw = String::new();
    if addrs.is_empty()
        && let Some(v) = ipv4.and_then(|s| s.get("addresses"))
    {
        let (parsed, gw) = parse_legacy_ipv4_addresses(v);
        addrs = parsed;
        legacy_gw = gw;
    } else if let Some(v) = ipv4.and_then(|s| s.get("addresses")) {
        let (_, gw) = parse_legacy_ipv4_addresses(v);
        legacy_gw = gw;
    }
    map.insert("ipv4.addresses".to_owned(), Value::String(addrs.join(",")));

    let gateway = ipv4
        .and_then(|s| s.get("gateway"))
        .and_then(val_str)
        .filter(|g| !g.is_empty())
        .unwrap_or(legacy_gw);
    map.insert("ipv4.gateway".to_owned(), Value::String(gateway));

    let mut dns = ipv4
        .and_then(|s| s.get("dns-data"))
        .map(val_str_list)
        .unwrap_or_default();
    if dns.is_empty()
        && let Some(v) = ipv4.and_then(|s| s.get("dns"))
    {
        dns = parse_ipv4_dns_u32(v);
    }
    map.insert("ipv4.dns".to_owned(), Value::String(dns.join(",")));

    let ignore_auto_dns = ipv4
        .and_then(|s| s.get("ignore-auto-dns"))
        .and_then(val_bool)
        .unwrap_or(false);
    map.insert(
        "ipv4.ignore-auto-dns".to_owned(),
        Value::String(nm_bool_str(ignore_auto_dns).to_owned()),
    );

    let ipv6_method = ipv6
        .and_then(|s| s.get("method"))
        .and_then(val_str)
        .unwrap_or_default();
    map.insert("ipv6.method".to_owned(), Value::String(ipv6_method));

    let metered = conn_sec
        .and_then(|s| s.get("metered"))
        .and_then(val_u32)
        .map(nm_metered_str)
        .unwrap_or("unknown");
    map.insert(
        "connection.metered".to_owned(),
        Value::String(metered.to_owned()),
    );

    let autoconnect = conn_sec
        .and_then(|s| s.get("autoconnect"))
        .and_then(val_bool)
        .unwrap_or(true);
    map.insert(
        "connection.autoconnect".to_owned(),
        Value::String(nm_bool_str(autoconnect).to_owned()),
    );

    let priority = conn_sec
        .and_then(|s| s.get("autoconnect-priority"))
        .and_then(val_i64)
        .unwrap_or(0);
    map.insert(
        "connection.autoconnect-priority".to_owned(),
        Value::String(priority.to_string()),
    );

    if let Some(key_mgmt) = settings
        .get("802-11-wireless-security")
        .and_then(|s| s.get("key-mgmt"))
        .and_then(val_str)
    {
        map.insert(
            "802-11-wireless-security.key-mgmt".to_owned(),
            Value::String(key_mgmt),
        );
    }

    Value::Object(map)
}

pub(crate) fn empty_detail(uuid: &str) -> Value {
    let mut map = Map::new();
    map.insert("uuid".to_owned(), Value::String(uuid.to_owned()));
    Value::Object(map)
}

pub(crate) fn format_wifi_secret(
    ssid: &str,
    settings: &NmSettings,
    secrets: &NmSettings,
) -> WifiSecret {
    let mut out = WifiSecret {
        ssid: ssid.to_owned(),
        found: true,
        security: String::new(),
        hidden: false,
        psk: String::new(),
        agent_owned: false,
        qr: Vec::new(),
    };

    let wireless = settings.get("802-11-wireless");
    let wsec_settings = settings.get("802-11-wireless-security");
    let wsec_secrets = secrets.get("802-11-wireless-security");

    out.hidden = wireless
        .and_then(|s| s.get("hidden"))
        .and_then(val_bool)
        .unwrap_or(false);

    let mgmt = wsec_settings
        .and_then(|s| s.get("key-mgmt"))
        .and_then(val_str)
        .unwrap_or_default();
    let mgmt = mgmt.trim();

    let get_secret_str = |key: &str| -> String {
        wsec_secrets
            .and_then(|s| s.get(key))
            .and_then(val_str)
            .or_else(|| wsec_settings.and_then(|s| s.get(key)).and_then(val_str))
            .unwrap_or_default()
    };

    let wep = get_secret_str("wep-key0");
    if mgmt == "wpa-psk" || mgmt == "sae" {
        out.security = "WPA".to_owned();
        out.psk = get_secret_str("psk");
    } else if mgmt == "none" && !wep.is_empty() {
        out.security = "WEP".to_owned();
        out.psk = wep;
    } else if mgmt.is_empty() || mgmt == "owe" {
        out.security = "nopass".to_owned();
    } else {
        out.security = "enterprise".to_owned();
    }

    let psk_flags = wsec_settings
        .and_then(|s| s.get("psk-flags"))
        .and_then(val_u32)
        .unwrap_or(0);
    out.agent_owned = (psk_flags & 1) == 1;

    if out.security == "enterprise" {
        return out;
    }
    if out.security != "nopass" && out.psk.is_empty() {
        return out;
    }
    let payload = build_wifi_qr_payload(ssid, &out.security, &out.psk, out.hidden);
    out.qr = qr_rows(&payload);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn ov<T>(v: T) -> OwnedValue
    where
        T: Into<ZValue<'static>>,
    {
        let variant: ZValue<'static> = v.into();
        variant.try_into().expect("OwnedValue conversion")
    }

    #[test]
    fn formats_connection_detail_with_address_data_dns_and_defaults() {
        let mut settings: NmSettings = HashMap::new();

        let mut conn = HashMap::new();
        conn.insert("metered".to_owned(), ov(3u32));
        settings.insert("connection".to_owned(), conn);

        let mut addr1 = HashMap::new();
        addr1.insert("address", ZValue::from("192.168.1.10"));
        addr1.insert("prefix", ZValue::from(24u32));
        let mut addr2 = HashMap::new();
        addr2.insert("address", ZValue::from("10.0.0.2"));
        addr2.insert("prefix", ZValue::from(16u32));

        let mut ipv4 = HashMap::new();
        ipv4.insert("method".to_owned(), ov("manual"));
        ipv4.insert("address-data".to_owned(), ov(vec![addr1, addr2]));
        ipv4.insert("gateway".to_owned(), ov("192.168.1.1"));
        ipv4.insert(
            "dns-data".to_owned(),
            ov(vec!["1.1.1.1".to_owned(), "8.8.8.8".to_owned()]),
        );
        ipv4.insert("ignore-auto-dns".to_owned(), ov(true));
        settings.insert("ipv4".to_owned(), ipv4);

        let mut ipv6 = HashMap::new();
        ipv6.insert("method".to_owned(), ov("disabled"));
        settings.insert("ipv6".to_owned(), ipv6);

        let val = format_connection_detail("abc-123", &settings);
        assert_eq!(val["uuid"], "abc-123");
        assert_eq!(val["ipv4.method"], "manual");
        assert_eq!(val["ipv4.addresses"], "192.168.1.10/24,10.0.0.2/16");
        assert_eq!(val["ipv4.gateway"], "192.168.1.1");
        assert_eq!(val["ipv4.dns"], "1.1.1.1,8.8.8.8");
        assert_eq!(val["ipv4.ignore-auto-dns"], "yes");
        assert_eq!(val["ipv6.method"], "disabled");
        assert_eq!(val["connection.metered"], "guess-yes");
        assert_eq!(val["connection.autoconnect"], "yes");
        assert_eq!(val["connection.autoconnect-priority"], "0");
        assert!(val.get("802-11-wireless-security.key-mgmt").is_none());
    }

    #[test]
    fn formats_connection_detail_legacy_u32_ips_and_autoconnect_false() {
        let mut settings: NmSettings = HashMap::new();

        let mut conn = HashMap::new();
        conn.insert("autoconnect".to_owned(), ov(false));
        conn.insert("autoconnect-priority".to_owned(), ov(-5i32));
        conn.insert("metered".to_owned(), ov(2u32));
        settings.insert("connection".to_owned(), conn);

        let ip_u32 = u32::from_ne_bytes([172, 19, 0, 1]);
        let gw_u32 = u32::from_ne_bytes([172, 19, 0, 2]);
        let dns_u32 = u32::from_ne_bytes([9, 9, 9, 9]);

        let mut ipv4 = HashMap::new();
        ipv4.insert("method".to_owned(), ov("manual"));
        ipv4.insert(
            "addresses".to_owned(),
            ov(vec![vec![ip_u32, 30u32, gw_u32]]),
        );
        ipv4.insert("dns".to_owned(), ov(vec![dns_u32]));
        settings.insert("ipv4".to_owned(), ipv4);

        let mut wsec = HashMap::new();
        wsec.insert("key-mgmt".to_owned(), ov("wpa-psk"));
        settings.insert("802-11-wireless-security".to_owned(), wsec);

        let val = format_connection_detail("u-1", &settings);
        assert_eq!(val["ipv4.addresses"], "172.19.0.1/30");
        assert_eq!(val["ipv4.gateway"], "172.19.0.2");
        assert_eq!(val["ipv4.dns"], "9.9.9.9");
        assert_eq!(val["ipv4.ignore-auto-dns"], "no");
        assert_eq!(val["connection.metered"], "no");
        assert_eq!(val["connection.autoconnect"], "no");
        assert_eq!(val["connection.autoconnect-priority"], "-5");
        assert_eq!(val["802-11-wireless-security.key-mgmt"], "wpa-psk");
    }

    #[test]
    fn formats_wifi_secret_from_dbus_settings_and_handles_missing_secrets() {
        let mut settings: NmSettings = HashMap::new();
        let mut wireless = HashMap::new();
        wireless.insert("ssid".to_owned(), ov(b"Cafe\xF0Net".to_vec()));
        wireless.insert("hidden".to_owned(), ov(true));
        settings.insert("802-11-wireless".to_owned(), wireless);

        let mut wsec = HashMap::new();
        wsec.insert("key-mgmt".to_owned(), ov("sae"));
        wsec.insert("psk-flags".to_owned(), ov(1u32));
        settings.insert("802-11-wireless-security".to_owned(), wsec);

        assert_eq!(
            val_ssid(settings["802-11-wireless"].get("ssid").unwrap()).as_deref(),
            Some("Cafe\u{FFFD}Net")
        );

        // Simulate GetSecrets failure (empty secrets map) -> graceful metadata without QR/psk
        let empty_secrets = HashMap::new();
        let res_no_sec = format_wifi_secret("Cafe\u{FFFD}Net", &settings, &empty_secrets);
        assert!(res_no_sec.found);
        assert!(res_no_sec.hidden);
        assert_eq!(res_no_sec.security, "WPA");
        assert!(res_no_sec.agent_owned);
        assert!(res_no_sec.psk.is_empty());
        assert!(res_no_sec.qr.is_empty());

        // Simulate GetSecrets success -> populates psk and QR
        let mut secrets: NmSettings = HashMap::new();
        let mut sec_wsec = HashMap::new();
        sec_wsec.insert("psk".to_owned(), ov("hunter22"));
        secrets.insert("802-11-wireless-security".to_owned(), sec_wsec);
        let res_with_sec = format_wifi_secret("Cafe\u{FFFD}Net", &settings, &secrets);
        assert_eq!(res_with_sec.psk, "hunter22");
        assert!(!res_with_sec.qr.is_empty());
    }
}
