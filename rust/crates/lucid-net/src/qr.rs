use qrcode::{Color, EcLevel, QrCode};

pub(crate) fn qr_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(ch, '\\' | ';' | ',' | ':' | '"') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

pub(crate) fn build_wifi_qr_payload(ssid: &str, security: &str, psk: &str, hidden: bool) -> String {
    let esc_ssid = qr_escape(ssid);
    let mut payload = format!("WIFI:T:{security};S:{esc_ssid};");
    if security != "nopass" {
        let esc_psk = qr_escape(psk);
        payload.push_str(&format!("P:{esc_psk};"));
    }
    if hidden {
        payload.push_str("H:true;");
    }
    payload.push(';');
    payload
}

pub(crate) fn qr_rows(payload: &str) -> Vec<String> {
    let Ok(code) = QrCode::with_error_correction_level(payload.as_bytes(), EcLevel::M) else {
        return Vec::new();
    };
    let width = code.width();
    let colors = code.to_colors();
    let mut rows = Vec::with_capacity(width);
    for y in 0..width {
        let mut row = String::with_capacity(width);
        let base = y * width;
        for x in 0..width {
            row.push(match colors[base + x] {
                Color::Dark => '1',
                Color::Light => '0',
            });
        }
        rows.push(row);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_rows_matches_level_m_payload() {
        let payload = build_wifi_qr_payload("mark", "WPA", "secret123", false);
        assert_eq!(payload, "WIFI:T:WPA;S:mark;P:secret123;;");
        let rows = qr_rows(&payload);
        assert!(!rows.is_empty());
        assert_eq!(rows.len(), rows[0].len());
        assert!(rows.iter().all(|r| r.chars().all(|c| c == '0' || c == '1')));
    }
}
