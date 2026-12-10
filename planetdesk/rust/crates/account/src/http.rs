//! Minimal HTTPS client for the handful of REST calls sign-in needs.
//!
//! The crate tree has no HTTP client (the stack is QUIC plus a socket), and
//! pulling one in would mean a TLS client plus a dependency tree just to post
//! four short JSON bodies. `curl.exe` ships with Windows 10 1803 and later, so
//! the transport is a child process instead.
//!
//! Every option, including tokens, secrets and bodies, goes to curl through a
//! config file on stdin (`-K -`). A command line is readable by any process on
//! the PC; stdin is not.

use std::io::Write;
use std::process::Stdio;

use anyhow::{anyhow, bail, Context, Result};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

/// A GUI process has no console of its own, so every child would get a fresh
/// console window unless it is created hidden.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The system curl by absolute path, so a `curl.exe` dropped in the working
/// directory or early on PATH cannot receive the account tokens.
fn curl() -> String {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let system = std::path::Path::new(&root)
        .join("System32")
        .join("curl.exe");
    if system.exists() {
        system.to_string_lossy().into_owned()
    } else {
        "curl.exe".to_string()
    }
}

/// One curl config line: `name = "value"` with the config file escapes.
fn option(name: &str, value: &str) -> String {
    let mut out = String::with_capacity(value.len() + name.len() + 6);
    out.push_str(name);
    out.push_str(" = \"");
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push_str("\"\n");
    out
}

/// Common options: quiet but with errors, bounded time, HTTPS only, and the
/// status code appended on its own line.
fn base_config(url: &str) -> String {
    let mut cfg = String::new();
    cfg.push_str("silent\nshow-error\n");
    cfg.push_str(&option("max-time", "25"));
    cfg.push_str(&option("proto", "=https"));
    cfg.push_str(&option("write-out", "\n%{http_code}"));
    cfg.push_str(&option("url", url));
    cfg
}

fn run(config: &str) -> Result<(u16, String)> {
    let mut command = std::process::Command::new(curl());
    command
        .args(["-K", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    let mut child = command.spawn().with_context(|| "curl.exe not available")?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(config.as_bytes())?;
    }
    let output = child.wait_with_output()?;
    let body = String::from_utf8_lossy(&output.stdout).to_string();
    if !output.status.success() && body.trim().is_empty() {
        let err = String::from_utf8_lossy(&output.stderr).to_string();
        bail!("curl failed: {}", err.trim());
    }
    Ok((status_code(&body), body))
}

/// curl appends `-w` output on the last line; everything before it is the body.
fn status_code(body: &str) -> u16 {
    body.rsplit('\n')
        .next()
        .and_then(|line| line.trim().parse::<u16>().ok())
        .unwrap_or(0)
}

fn strip_status(body: &str) -> String {
    match body.rfind('\n') {
        Some(index) => body[..index].to_string(),
        None => body.to_string(),
    }
}

/// Sends one request and returns the body when the status is 2xx.
fn request(
    method: &str,
    url: &str,
    content_type: Option<&str>,
    body: Option<&str>,
) -> Result<Option<String>> {
    let mut cfg = base_config(url);
    cfg.push_str(&option("request", method));
    if let Some(kind) = content_type {
        cfg.push_str(&option("header", &format!("Content-Type: {kind}")));
    }
    if let Some(data) = body {
        // data-raw: a body starting with '@' must never be read as a file name.
        cfg.push_str(&option("data-raw", data));
    }
    let (status, raw) = run(&cfg)?;
    let text = strip_status(&raw);
    if method == "GET" && status == 404 {
        return Ok(None);
    }
    if !(200..300).contains(&status) {
        return Err(api_error(method, url, status, &text));
    }
    Ok(Some(text))
}

fn parse(url: &str, text: &str) -> Result<serde_json::Value> {
    serde_json::from_str(text).with_context(|| format!("bad JSON from {}", redact(url)))
}

/// POSTs a JSON body and parses the JSON answer.
pub fn post_json(url: &str, body: &str) -> Result<serde_json::Value> {
    let text = request("POST", url, Some("application/json"), Some(body))?.unwrap_or_default();
    parse(url, &text)
}

/// Downloads a URL to a file (the Google avatar).
pub fn download(url: &str, path: &std::path::Path) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).ok();
    }
    let mut cfg = String::from("silent\nshow-error\nlocation\nfail\n");
    cfg.push_str(&option("max-time", "20"));
    cfg.push_str(&option("proto", "=https"));
    cfg.push_str(&option("proto-redir", "=https"));
    cfg.push_str(&option("max-filesize", "5000000"));
    cfg.push_str(&option("output", &path.to_string_lossy()));
    cfg.push_str(&option("url", url));
    let mut command = std::process::Command::new(curl());
    command
        .args(["-K", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    let mut child = command.spawn().with_context(|| "curl.exe not available")?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(cfg.as_bytes())?;
    }
    let output = child.wait_with_output()?;
    if !output.status.success() {
        bail!(
            "download failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if size == 0 {
        bail!("download produced an empty file");
    }
    Ok(())
}

/// POSTs an `application/x-www-form-urlencoded` body (Google's token endpoint).
pub fn post_form(url: &str, fields: &[(&str, &str)]) -> Result<serde_json::Value> {
    let mut encoded = String::new();
    for (key, value) in fields {
        if !encoded.is_empty() {
            encoded.push('&');
        }
        encoded.push_str(&urlencode(key));
        encoded.push('=');
        encoded.push_str(&urlencode(value));
    }
    let text = request(
        "POST",
        url,
        Some("application/x-www-form-urlencoded"),
        Some(&encoded),
    )?
    .unwrap_or_default();
    parse(url, &text)
}

/// URL without its query string: `?key=` must not end up in the log file.
fn redact(url: &str) -> &str {
    url.split('?').next().unwrap_or(url)
}

fn api_error(method: &str, url: &str, status: u16, body: &str) -> anyhow::Error {
    // Google nests the useful bit in error.message; surface it verbatim so the
    // window can show why a step failed instead of "HTTP 400".
    let detail = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|json| {
            json["error"]["message"]
                .as_str()
                .or_else(|| json["error_description"].as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| body.trim().to_string());
    anyhow!("{method} {} -> {status}: {detail}", redact(url))
}

/// Percent-encodes everything outside the unreserved set.
pub fn urlencode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_reserved_characters() {
        assert_eq!(urlencode("a b/c?d=e&f"), "a%20b%2Fc%3Fd%3De%26f");
        assert_eq!(urlencode("safe-._~"), "safe-._~");
    }

    #[test]
    fn strips_the_status_line_curl_appends() {
        let raw = "{\"a\":1}\n200";
        assert_eq!(status_code(raw), 200);
        assert_eq!(strip_status(raw), "{\"a\":1}");
    }
}
