//! NetworkManager inspection helper for Lucid `Net.qml`.
//!
//! Pure parsing and NetworkManager enum mapping logic was ported and verified
//! via `rust-anything` (`netinfo-pure-rs`: 2188/2188 recorded + 761 held-out cases).

mod format;
mod nm_query;
mod qr;

/// Entrypoint for `lucid-rs netinfo`.
pub fn run(conn_uuid: Option<&str>, secret_ssid: Option<&str>) -> i32 {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return 1;
    };

    if let Some(uuid) = conn_uuid {
        let detail = rt.block_on(nm_query::query_connection_detail(uuid));
        if let Ok(json) = serde_json::to_string(&detail) {
            println!("{json}");
        }
        return 0;
    }
    if let Some(ssid) = secret_ssid {
        let secret = rt.block_on(nm_query::query_wifi_secret(ssid));
        if let Ok(json) = serde_json::to_string(&secret) {
            println!("{json}");
        }
        return 0;
    }

    match rt.block_on(nm_query::query_nm_summary()) {
        Ok(summary) => {
            if let Ok(json) = serde_json::to_string(&summary) {
                println!("{json}");
            }
            0
        }
        Err(err) => {
            eprintln!("lucid-rs netinfo: {err}");
            1
        }
    }
}
