const MAX_ICS_BYTES: usize = 20 * 1024 * 1024;

fn http_reason(code: u16) -> String {
    match code {
        400 => "Bad Request".to_owned(),
        401 => "Unauthorized".to_owned(),
        403 => "Forbidden".to_owned(),
        404 => "Not Found".to_owned(),
        405 => "Method Not Allowed".to_owned(),
        408 => "Request Timeout".to_owned(),
        410 => "Gone".to_owned(),
        429 => "Too Many Requests".to_owned(),
        500 => "Internal Server Error".to_owned(),
        501 => "Not Implemented".to_owned(),
        502 => "Bad Gateway".to_owned(),
        503 => "Service Unavailable".to_owned(),
        504 => "Gateway Timeout".to_owned(),
        _ => format!("HTTP Error {code}"),
    }
}

pub(super) fn fetch_ics(url: &str) -> Result<String, String> {
    let resolved = if let Some(rest) = url.strip_prefix("webcal://") {
        format!("https://{rest}")
    } else {
        url.to_owned()
    };
    if !resolved.starts_with("https://") && !resolved.starts_with("http://") {
        return Err("not a web link".to_owned());
    }
    let resp = lucid_core::http::fetch_url_bytes(
        &resolved,
        25,
        MAX_ICS_BYTES,
        Some("Lucid calendar"),
        &[],
    )?;
    if !(200..300).contains(&resp.status_code) {
        return Err(http_reason(resp.status_code));
    }
    let body = String::from_utf8_lossy(&resp.body);
    let prefix: String = body.chars().take(4096).collect();
    if !prefix.to_ascii_uppercase().contains("BEGIN:VCALENDAR") {
        return Err("not a calendar".to_owned());
    }
    Ok(body.into_owned())
}
