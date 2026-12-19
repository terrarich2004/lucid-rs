//! Bounded `curl`-backed HTTP(S) byte fetcher with concurrent stderr draining.

use std::io::{self, Read};
use std::process::{Command, Stdio};

const MAX_STDERR_BYTES: usize = 64 * 1024;
const TRAILER_ALLOWANCE: u64 = 16;

/// HTTP response returned by [`fetch_url_bytes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status_code: u16,
    pub body: Vec<u8>,
}

fn validate_header_component(s: &str, label: &str) -> Result<(), String> {
    if s.contains(['\r', '\n', '\0']) {
        return Err(format!("invalid {label}: contains control characters"));
    }
    Ok(())
}

fn build_curl_args(
    url: &str,
    timeout_secs: u64,
    user_agent: Option<&str>,
    extra_headers: &[(&str, &str)],
) -> Result<Vec<String>, String> {
    if url.is_empty() {
        return Err("empty URL".to_owned());
    }
    validate_header_component(url, "URL")?;

    let connect_timeout = timeout_secs.clamp(1, 10);
    let max_time = timeout_secs.max(1);
    let mut args = vec![
        "-sS".to_owned(),
        "-L".to_owned(),
        "--proto".to_owned(),
        "=http,https".to_owned(),
        "--proto-redir".to_owned(),
        "=http,https".to_owned(),
        "--max-redirs".to_owned(),
        "5".to_owned(),
        "--connect-timeout".to_owned(),
        connect_timeout.to_string(),
        "--max-time".to_owned(),
        max_time.to_string(),
    ];

    if let Some(ua) = user_agent
        && !ua.is_empty()
    {
        validate_header_component(ua, "user-agent")?;
        args.push("-A".to_owned());
        args.push(ua.to_owned());
    }

    for &(k, v) in extra_headers {
        validate_header_component(k, "header name")?;
        validate_header_component(v, "header value")?;
        args.push("-H".to_owned());
        args.push(format!("{k}: {v}"));
    }

    args.push("-w".to_owned());
    args.push("\n%{http_code}".to_owned());
    args.push("--".to_owned());
    args.push(url.to_owned());
    Ok(args)
}

fn drain_capped<R: Read>(mut reader: Option<R>, cap: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let Some(ref mut r) = reader else {
        return out;
    };
    let mut buf = [0u8; 4096];
    loop {
        match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if out.len() < cap {
                    let take = (cap - out.len()).min(n);
                    out.extend_from_slice(&buf[..take]);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    out
}

fn parse_curl_response(raw: &[u8], max_bytes: usize) -> Result<HttpResponse, String> {
    let Some(pos) = raw.iter().rposition(|&b| b == b'\n') else {
        return Err("missing HTTP status code".to_owned());
    };
    let body = &raw[..pos];
    let code_str = std::str::from_utf8(&raw[pos + 1..])
        .map_err(|_| "invalid HTTP status code".to_owned())?
        .trim();
    let status_code = code_str
        .parse::<u16>()
        .map_err(|_| format!("invalid HTTP status code: {code_str}"))?;
    if status_code == 0 {
        return Err("empty HTTP response".to_owned());
    }
    if body.len() > max_bytes {
        return Err(format!("response exceeded {max_bytes} byte limit"));
    }
    Ok(HttpResponse {
        status_code,
        body: body.to_vec(),
    })
}

/// Fetch `url` via `curl` on `PATH` using `http`/`https` only, bounding stdout to `max_bytes`
/// and draining stderr concurrently to prevent pipe deadlocks.
pub fn fetch_url_bytes(
    url: &str,
    timeout_secs: u64,
    max_bytes: usize,
    user_agent: Option<&str>,
    extra_headers: &[(&str, &str)],
) -> Result<HttpResponse, String> {
    let args = build_curl_args(url, timeout_secs, user_agent, extra_headers)?;
    fetch_with_cmd("curl", &args, max_bytes)
}

fn fetch_with_cmd(cmd: &str, args: &[String], max_bytes: usize) -> Result<HttpResponse, String> {
    let mut child = Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn {cmd}: {e}"))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let read_limit = (max_bytes as u64).saturating_add(TRAILER_ALLOWANCE);

    std::thread::scope(|scope| {
        let stderr_handle = scope.spawn(move || drain_capped(stderr, MAX_STDERR_BYTES));

        let mut raw = Vec::new();
        let read_res = match stdout {
            Some(out) => out.take(read_limit.saturating_add(1)).read_to_end(&mut raw),
            None => Ok(0),
        };

        if let Err(e) = read_res {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stderr_handle.join();
            return Err(format!("failed reading {cmd} stdout: {e}"));
        }

        if (raw.len() as u64) > read_limit {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stderr_handle.join();
            return Err(format!("response exceeded {max_bytes} byte limit"));
        }

        let status = child
            .wait()
            .map_err(|e| format!("failed waiting for {cmd}: {e}"))?;
        let stderr_bytes = stderr_handle.join().unwrap_or_default();

        if !status.success() {
            let err = String::from_utf8_lossy(&stderr_bytes).trim().to_owned();
            return Err(if err.is_empty() {
                format!("{cmd} exited with {status}")
            } else {
                err
            });
        }

        parse_curl_response(&raw, max_bytes)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_safe_curl_flags_and_headers() {
        let args = build_curl_args(
            "https://example.com/a?b=1",
            25,
            Some("lucid-ua"),
            &[("Accept", "text/html"), ("X-Test", "1")],
        )
        .unwrap();
        assert_eq!(
            args,
            vec![
                "-sS",
                "-L",
                "--proto",
                "=http,https",
                "--proto-redir",
                "=http,https",
                "--max-redirs",
                "5",
                "--connect-timeout",
                "10",
                "--max-time",
                "25",
                "-A",
                "lucid-ua",
                "-H",
                "Accept: text/html",
                "-H",
                "X-Test: 1",
                "-w",
                "\n%{http_code}",
                "--",
                "https://example.com/a?b=1",
            ]
        );
    }

    #[test]
    fn rejects_control_chars_and_empty_url() {
        assert!(build_curl_args("", 5, None, &[]).is_err());
        assert!(build_curl_args("https://example.com\n-o", 5, None, &[]).is_err());
        assert!(build_curl_args("https://example.com", 5, Some("ua\r\n"), &[]).is_err());
        assert!(build_curl_args("https://example.com", 5, None, &[("X-Bad\n", "1")]).is_err());
    }

    #[test]
    fn parses_status_and_enforces_max_bytes() {
        let ok = parse_curl_response(b"hello\nworld\n200", 11).unwrap();
        assert_eq!(ok.status_code, 200);
        assert_eq!(ok.body, b"hello\nworld");

        let exact_zero = parse_curl_response(b"\n204", 0).unwrap();
        assert_eq!(exact_zero.status_code, 204);
        assert!(exact_zero.body.is_empty());

        let too_big = parse_curl_response(b"abcdef\n200", 5);
        assert!(too_big.is_err());

        assert!(parse_curl_response(b"no-newline", 100).is_err());
        assert!(parse_curl_response(b"body\n000", 100).is_err());
        assert!(parse_curl_response(b"body\nabc", 100).is_err());
    }

    #[test]
    fn rejects_non_http_scheme_via_curl() {
        let err = fetch_url_bytes("file:///etc/passwd", 2, 1024, None, &[])
            .expect_err("file:// scheme must be rejected by --proto =http,https");
        assert!(!err.is_empty());
    }

    #[test]
    fn concurrent_stderr_drain_and_truncation_via_subprocess() {
        // Simulates a helper emitting >64 KiB of stderr while emitting a valid response on stdout
        // (tests pipe deadlock freedom).
        let args = vec![
            "-c".to_owned(),
            "head -c 131072 /dev/zero | tr '\\0' 'e' >&2; printf 'payload\\n200'".to_owned(),
        ];
        let resp = fetch_with_cmd("sh", &args, 64).unwrap();
        assert_eq!(resp.status_code, 200);
        assert_eq!(resp.body, b"payload");

        // Simulates oversized stdout stream killed early without hanging.
        let big_args = vec![
            "-c".to_owned(),
            "head -c 1048576 /dev/zero | tr '\\0' 'x'; printf '\\n200'".to_owned(),
        ];
        let err = fetch_with_cmd("sh", &big_args, 64).expect_err("oversized stream must fail");
        assert!(err.contains("exceeded 64 byte limit"));
    }
}
