//! Google sign-in for the PC and the Firebase session behind it.
//!
//! The phone already signs in with Firebase, so every PC has to end up on the
//! same uid for the two to see each other's device list. That means the same
//! steps the phone performs: Google gives an ID token, Firebase trades it for a
//! session, and the relay accepts that token as the account behind a PC.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use crate::http;

const AUTH_ENDPOINT: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";

/// Values from `planetdesk/host-oauth.env`: the desktop OAuth client and the
/// Firebase Web API key.
#[derive(Debug, Clone)]
pub struct Credentials {
    pub project: String,
    pub api_key: String,
    pub client_id: String,
    pub client_secret: String,
}

impl Credentials {
    /// Reads the env file next to the repo, then the environment itself, so a
    /// packaged build can be configured without the repository.
    pub fn load() -> Result<Self> {
        let mut project = std::env::var("PD_FIREBASE_PROJECT").ok();
        let mut api_key = std::env::var("PD_FIREBASE_API_KEY").ok();
        let mut client_id = std::env::var("PD_GOOGLE_DESKTOP_CLIENT_ID").ok();
        let mut client_secret = std::env::var("PD_GOOGLE_DESKTOP_CLIENT_SECRET").ok();

        for candidate in env_candidates() {
            if [
                project.is_some(),
                api_key.is_some(),
                client_id.is_some(),
                client_secret.is_some(),
            ]
            .iter()
            .all(|present| *present)
            {
                break;
            }
            let Ok(text) = std::fs::read_to_string(&candidate) else {
                continue;
            };
            for line in text.lines() {
                let line = line.trim();
                let Some((key, value)) = line.split_once('=') else {
                    continue;
                };
                let value = value.trim().to_string();
                match key.trim() {
                    "PD_FIREBASE_PROJECT" => project = project.or(Some(value)),
                    "PD_FIREBASE_API_KEY" => api_key = api_key.or(Some(value)),
                    "PD_GOOGLE_DESKTOP_CLIENT_ID" => client_id = client_id.or(Some(value)),
                    "PD_GOOGLE_DESKTOP_CLIENT_SECRET" => {
                        client_secret = client_secret.or(Some(value))
                    }
                    _ => {}
                }
            }
        }

        // Never compiled in: credentials only come from the env or a file.

        Ok(Self {
            project: project.context("PD_FIREBASE_PROJECT missing")?,
            api_key: api_key.context("PD_FIREBASE_API_KEY missing")?,
            client_id: client_id.context(
                "PD_GOOGLE_DESKTOP_CLIENT_ID missing: put host-oauth.env in \
                 %ProgramData%\\PlanetDesk or %APPDATA%\\PlanetDesk",
            )?,
            client_secret: client_secret.context("PD_GOOGLE_DESKTOP_CLIENT_SECRET missing")?,
        })
    }
}

fn env_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    // Per-user config, then machine-wide (the LocalSystem host service has no
    // user profile), then next to the exe, then the repo for dev runs.
    if let Ok(appdata) = std::env::var("APPDATA") {
        out.push(PathBuf::from(appdata).join("PlanetDesk").join("host-oauth.env"));
    }
    if let Ok(programdata) = std::env::var("ProgramData") {
        out.push(PathBuf::from(programdata).join("PlanetDesk").join("host-oauth.env"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            out.push(dir.join("host-oauth.env"));
        }
    }
    out.push(PathBuf::from("planetdesk").join("host-oauth.env"));
    out.push(PathBuf::from("host-oauth.env"));
    out
}

/// A signed-in Google/Firebase session.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Session {
    pub uid: String,
    pub email: String,
    pub id_token: String,
    pub refresh_token: String,
    pub expires_at: u64,
    /// Google profile picture URL and display name, read from the ID token.
    #[serde(default)]
    pub picture: String,
    #[serde(default)]
    pub name: String,
}

impl Session {
    /// Firebase ID tokens last an hour; refresh a minute early.
    pub fn expired(&self) -> bool {
        now_secs() + 60 >= self.expires_at
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// `%APPDATA%\PlanetDesk\account.json`.
///
/// The host service runs as SYSTEM with an empty profile of its own, so it
/// passes the profile of the user who last signed in. A desktop app passes
/// `None` and uses the profile it is running in.
pub fn session_path_for(profile: Option<&Path>) -> PathBuf {
    if let Some(profile) = profile {
        return profile
            .join("AppData")
            .join("Roaming")
            .join("PlanetDesk")
            .join("account.json");
    }
    let base = std::env::var("APPDATA")
        .or_else(|_| std::env::var("LOCALAPPDATA"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(base).join("PlanetDesk").join("account.json")
}

/// Profile of the current user.
pub fn session_path() -> PathBuf {
    session_path_for(None)
}

/// Where the downloaded avatar lives. No extension: GDI+ and egui sniff the bytes.
pub fn avatar_path_for(profile: Option<&Path>) -> PathBuf {
    if let Some(profile) = profile {
        return profile
            .join("AppData")
            .join("Local")
            .join("PlanetDesk")
            .join("avatar");
    }
    let base = std::env::var("LOCALAPPDATA")
        .or_else(|_| std::env::var("APPDATA"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(base).join("PlanetDesk").join("avatar")
}

/// Avatar of the current user.
pub fn avatar_path() -> PathBuf {
    avatar_path_for(None)
}

/// Reads one claim out of the ID token. Firebase has already verified the token,
/// so the payload is only trusted for display data.
fn claim(id_token: &str, key: &str) -> Option<String> {
    let payload = id_token.split('.').nth(1)?;
    let bytes = base64url(payload)?;
    let json: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    json[key].as_str().map(str::to_string)
}

/// base64url without padding, which is how a JWT segment is encoded.
fn base64url(input: &str) -> Option<Vec<u8>> {
    fn value(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'-' | b'+' => Some(62),
            b'_' | b'/' => Some(63),
            _ => None,
        }
    }
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits = 0;
    for byte in input.bytes() {
        if byte == b'=' {
            break;
        }
        let v = value(byte)? as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

pub fn load_session() -> Option<Session> {
    load_session_from(&session_path())
}

pub fn load_session_from(path: &Path) -> Option<Session> {
    // The host service refreshes this file from another process. A read that
    // lands on its replace can fail once; only a missing file means signed out.
    let mut session: Session = {
        let mut attempt = 0;
        loop {
            let parsed = std::fs::read_to_string(path)
                .map_err(|e| e.kind() == std::io::ErrorKind::NotFound)
                .and_then(|text| serde_json::from_str::<Session>(&text).map_err(|_| false));
            match parsed {
                Ok(session) => break session,
                Err(true) => return None,
                Err(false) if attempt >= 4 => return None,
                Err(false) => {
                    attempt += 1;
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
        }
    };
    // Sessions written before the avatar existed have no picture claim; the ID
    // token still carries one while it is valid.
    if session.picture.is_empty() {
        if let Some(picture) = claim(&session.id_token, "picture") {
            session.picture = picture;
            session.name = claim(&session.id_token, "name").unwrap_or_default();
            let _ = save_session_to(path, &session);
        }
    }
    Some(session)
}

pub fn save_session(session: &Session) -> Result<()> {
    save_session_to(&session_path(), session)
}

pub fn save_session_to(path: &Path, session: &Session) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let bytes = serde_json::to_vec_pretty(session)?;
    // Write beside the real file and rename, so a crash or a full disk leaves the
    // previous session intact instead of a truncated one that signs the user out.
    let temp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&temp, &bytes)?;
    if let Err(error) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(error).with_context(|| format!("cannot replace {}", path.display()));
    }
    Ok(())
}

pub fn sign_out() {
    sign_out_at(&session_path());
}

pub fn sign_out_at(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// Runs the whole browser flow. Blocking: call it from a worker thread.
///
/// Loopback flow with PKCE and a `state` nonce, as Google requires for
/// installed apps: another program on this PC cannot inject its own code into
/// the redirect, and an intercepted code is useless without the verifier.
pub fn sign_in_with_google() -> Result<Session> {
    sign_in_with_google_with(open_in_browser)
}

/// Same flow with an injected browser opener. The host service needs to launch
/// the browser with the console user's token instead of its own SYSTEM token.
pub fn sign_in_with_google_with<F>(open_browser: F) -> Result<Session>
where
    F: FnOnce(&str) -> Result<()>,
{
    let creds = Credentials::load()?;
    // Loopback listener first: the port has to be inside the authorize URL.
    let listener = TcpListener::bind(("127.0.0.1", 0)).context("cannot open the loopback port")?;
    let port = listener.local_addr()?.port();
    let redirect = format!("http://127.0.0.1:{port}/");
    let state = random_token();
    let verifier = random_token();
    let challenge =
        base64url_encode(ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()).as_ref());

    let url = format!(
        "{AUTH_ENDPOINT}?client_id={}&redirect_uri={}&response_type=code&scope={}\
         &access_type=offline&prompt=consent&include_granted_scopes=true\
         &state={}&code_challenge={}&code_challenge_method=S256",
        http::urlencode(&creds.client_id),
        http::urlencode(&redirect),
        http::urlencode("openid email profile"),
        http::urlencode(&state),
        http::urlencode(&challenge),
    );

    open_browser(&url)?;
    let code = wait_for_code(listener, &state, Duration::from_secs(300))?;
    let tokens = exchange_code(&creds, &code, &redirect, &verifier)?;
    finish_sign_in(&creds, &tokens)
}

/// 43 random URL-safe characters: a PKCE verifier or a state nonce.
fn random_token() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    base64url_encode(&bytes)
}

fn base64url_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len() * 4 / 3 + 2);
    for group in bytes.chunks(3) {
        let b = [
            group[0],
            *group.get(1).unwrap_or(&0),
            *group.get(2).unwrap_or(&0),
        ];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        let chars = group.len() + 1;
        for i in 0..chars {
            out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

/// Waits for the browser to come back with `?code=` and our `state`. Times out
/// so a cancelled browser cannot leave the caller waiting forever.
fn wait_for_code(listener: TcpListener, state: &str, timeout: Duration) -> Result<String> {
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + timeout;
    loop {
        if Instant::now() > deadline {
            bail!("Google did not redirect back in time");
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                stream.set_read_timeout(Some(Duration::from_secs(5)))?;
                let mut buf = [0u8; 4096];
                let read = stream.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..read]).to_string();
                let line = request.lines().next().unwrap_or_default().to_string();
                let _ = stream.write_all(thanks_page());
                let _ = stream.flush();
                if let Some(code) = code_from_request(&line, state) {
                    return Ok(code);
                }
                // Anything else (favicon, a second connection) just gets the page.
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(80));
            }
            Err(e) => return Err(e).context("loopback accept failed"),
        }
    }
}

/// `GET /?state=xxx&code=xxx&scope=... HTTP/1.1`. A code without our state
/// did not come from the flow this process started and is ignored.
fn code_from_request(request_line: &str, state: &str) -> Option<String> {
    let target = request_line.split_whitespace().nth(1)?;
    let query = target.split_once('?')?.1;
    let mut code = None;
    let mut state_ok = false;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        match key {
            "code" => code = Some(percent_decode(value)),
            "state" => state_ok = percent_decode(value) == state,
            _ => {}
        }
    }
    if state_ok {
        code
    } else {
        None
    }
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(byte) => {
                        out.push(byte);
                        index += 3;
                    }
                    Err(_) => {
                        out.push(bytes[index]);
                        index += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn thanks_page() -> &'static [u8] {
    b"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n\
<html><head><meta charset=\"utf-8\"><title>PlanetDesk</title></head>\
<body style=\"background:#0b1020;color:#e8ecff;font-family:Segoe UI,sans-serif;\
display:flex;align-items:center;justify-content:center;height:100vh;margin:0\">\
<div style=\"text-align:center\"><h1 style=\"font-weight:600\">You are signed in</h1>\
<p style=\"color:#8a93b2\">PlanetDesk on this PC is now linked to your account. \
You can close this tab.</p></div></body></html>"
}

/// Default opener for a normal user process.
fn open_in_browser(url: &str) -> Result<()> {
    // rundll32 avoids cmd.exe quoting rules entirely and never shows a console.
    // No cmd.exe fallback: `start` would split the URL at every '&'.
    let mut launcher = std::process::Command::new("rundll32.exe");
    launcher.arg("url.dll,FileProtocolHandler").arg(url);
    #[cfg(windows)]
    launcher.creation_flags(http::CREATE_NO_WINDOW);
    match launcher.status() {
        Ok(s) if s.success() => Ok(()),
        _ => {
            let mut fallback = std::process::Command::new("explorer.exe");
            fallback.arg(url);
            fallback.status().context("cannot open the browser")?;
            Ok(())
        }
    }
}

fn exchange_code(
    creds: &Credentials,
    code: &str,
    redirect: &str,
    verifier: &str,
) -> Result<serde_json::Value> {
    http::post_form(
        TOKEN_ENDPOINT,
        &[
            ("code", code),
            ("client_id", &creds.client_id),
            ("client_secret", &creds.client_secret),
            ("redirect_uri", redirect),
            ("grant_type", "authorization_code"),
            ("code_verifier", verifier),
        ],
    )
    .context("Google token exchange failed")
}

/// Trades the Google ID token for a Firebase session on the same uid as the
/// phone, so both share one device list.
fn finish_sign_in(creds: &Credentials, tokens: &serde_json::Value) -> Result<Session> {
    let id_token = tokens["id_token"]
        .as_str()
        .context("Google returned no id_token")?;
    let refresh_token = String::new();
    let expires_in = expires_in(tokens);

    let url = format!(
        "https://identitytoolkit.googleapis.com/v1/accounts:signInWithIdp?key={}",
        creds.api_key
    );
    let body = serde_json::json!({
        "postBody": format!("id_token={}&providerId=google.com", id_token),
        "requestUri": "http://localhost",
        "returnSecureToken": true,
        "returnIdpCredential": true,
    });
    let answer =
        http::post_json(&url, &body.to_string()).context("Firebase rejected the Google token")?;
    let firebase_id = answer["idToken"].as_str().unwrap_or_default();
    let firebase_refresh = answer["refreshToken"].as_str().unwrap_or_default();
    if firebase_id.is_empty() || firebase_refresh.is_empty() {
        bail!("Firebase returned no session for this Google account");
    }

    Ok(Session {
        uid: answer["localId"].as_str().unwrap_or_default().to_string(),
        email: answer["email"].as_str().unwrap_or_default().to_string(),
        id_token: answer["idToken"].as_str().unwrap_or_default().to_string(),
        refresh_token: answer["refreshToken"]
            .as_str()
            .filter(|token| !token.is_empty())
            .map(str::to_string)
            .unwrap_or(refresh_token),
        expires_at: now_secs() + expires_in.saturating_sub(30),
        picture: claim(id_token, "picture").unwrap_or_default(),
        name: claim(id_token, "name").unwrap_or_default(),
    })
}

/// Seconds until the ID token expires. The token endpoint returns the number as
/// a JSON string, the sign-in endpoint as a number, so both are accepted.
fn expires_in(answer: &serde_json::Value) -> u64 {
    answer["expires_in"]
        .as_u64()
        .or_else(|| answer["expires_in"].as_str().and_then(|v| v.parse().ok()))
        .unwrap_or(3600)
}

/// Exchanges the stored refresh token for a fresh ID token.
pub fn refresh_session(session: &Session) -> Result<Session> {
    let creds = Credentials::load()?;
    let url = format!(
        "https://securetoken.googleapis.com/v1/token?key={}",
        creds.api_key
    );
    let answer = http::post_form(
        &url,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", &session.refresh_token),
        ],
    )
    .context("Firebase refresh failed")?;
    let id_token = answer["id_token"].as_str().unwrap_or_default();
    if id_token.is_empty() {
        bail!("Firebase refresh returned no token");
    }

    Ok(Session {
        uid: answer["user_id"]
            .as_str()
            .unwrap_or(&session.uid)
            .to_string(),
        email: session.email.clone(),
        id_token: answer["id_token"].as_str().unwrap_or_default().to_string(),
        refresh_token: answer["refresh_token"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| session.refresh_token.clone()),
        expires_at: now_secs()
            + expires_in(&answer).saturating_sub(30),
        picture: session.picture.clone(),
        name: session.name.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_code_out_of_a_redirect() {
        let line = "GET /?state=abc&code=4%2F0AeXYZ-_q%3D&scope=email HTTP/1.1";
        assert_eq!(
            code_from_request(line, "abc").as_deref(),
            Some("4/0AeXYZ-_q=")
        );
    }

    #[test]
    fn ignores_a_code_with_the_wrong_state() {
        let line = "GET /?state=evil&code=4%2F0AeXYZ HTTP/1.1";
        assert_eq!(code_from_request(line, "abc"), None);
        assert_eq!(code_from_request("GET /?code=x HTTP/1.1", "abc"), None);
    }

    #[test]
    fn pkce_challenge_matches_the_rfc_example() {
        // RFC 7636 appendix B.
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let digest = ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes());
        assert_eq!(
            base64url_encode(digest.as_ref()),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        assert_eq!(random_token().len(), 43);
    }

    #[test]
    fn ignores_a_request_without_a_code() {
        assert_eq!(code_from_request("GET /favicon.ico HTTP/1.1", "abc"), None);
    }

    #[test]
    fn reads_claims_out_of_an_id_token() {
        // {"picture":"http://x/y.png","name":"HoPollo"}
        let payload = "eyJwaWN0dXJlIjoiaHR0cDovL3gveS5wbmciLCJuYW1lIjoiSG9Qb2xsbyJ9";
        let token = format!("header.{payload}.signature");
        assert_eq!(claim(&token, "name").as_deref(), Some("HoPollo"));
        assert_eq!(claim(&token, "picture").as_deref(), Some("http://x/y.png"));
        assert_eq!(claim(&token, "missing"), None);
    }

    #[test]
    fn decodes_percent_escapes() {
        assert_eq!(percent_decode("a%2Fb%3Dc+d"), "a/b=c d");
    }

    #[test]
    fn a_saved_session_replaces_the_previous_file_without_leftovers() {
        let dir = std::env::temp_dir().join(format!("pd-session-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("account.json");
        let mut session = Session {
            uid: "uid-a".into(),
            email: "a@example.com".into(),
            id_token: "first".into(),
            refresh_token: "r1".into(),
            expires_at: 1,
            picture: String::new(),
            name: String::new(),
        };
        save_session_to(&path, &session).expect("first save");
        session.refresh_token = "r2".into();
        save_session_to(&path, &session).expect("second save");

        let loaded = load_session_from(&path).expect("session is readable");
        assert_eq!(loaded.refresh_token, "r2");
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .expect("dir")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(leftovers, vec!["account.json".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn token_lifetime_is_read_from_a_number_or_a_string() {
        assert_eq!(expires_in(&serde_json::json!({ "expires_in": 1800 })), 1800);
        // The securetoken endpoint answers with a string.
        assert_eq!(expires_in(&serde_json::json!({ "expires_in": "1800" })), 1800);
        assert_eq!(expires_in(&serde_json::json!({})), 3600);
    }

    #[test]
    fn profile_paths_keep_the_host_layout() {
        let profile = Path::new("C:/Users/Test");
        assert_eq!(
            session_path_for(Some(profile)),
            profile.join("AppData/Roaming/PlanetDesk/account.json")
        );
        assert_eq!(
            avatar_path_for(Some(profile)),
            profile.join("AppData/Local/PlanetDesk/avatar")
        );
    }
}
