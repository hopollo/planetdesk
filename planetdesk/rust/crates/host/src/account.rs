//! Host-side account glue.
//!
//! OAuth and token refresh live in `planetdesk-account`
//! so the desktop app can use the same code. This module only adds the host's
//! profile handling: the service runs as SYSTEM and must use the console user's
//! `account.json`, and it launches the browser with that user's token.

// The controller owns interactive sign-in now; the host keeps these helpers for
// the shared account library and its own profile hand-off.
#![allow(dead_code)]

use std::path::PathBuf;

use anyhow::Result;

use planetdesk_account::account as shared;
pub use planetdesk_account::account::{Credentials, Session};

/// `account.json` of the user who last signed in, or of the current user.
pub fn session_path() -> PathBuf {
    shared::session_path_for(crate::desktop::active_profile().as_deref())
}

/// Downloaded avatar of the same user.
pub fn avatar_path() -> PathBuf {
    shared::avatar_path_for(crate::desktop::active_profile().as_deref())
}

pub fn load_session() -> Option<Session> {
    shared::load_session_from(&session_path())
}

pub fn save_session(session: &Session) -> Result<()> {
    shared::save_session_to(&session_path(), session)
}

pub fn sign_out() {
    shared::sign_out_at(&session_path());
}

pub fn refresh_session(session: &Session) -> Result<Session> {
    shared::refresh_session(session)
}

/// Runs the browser flow. Blocking: call it from a worker thread.
pub fn sign_in_with_google() -> Result<Session> {
    shared::sign_in_with_google_with(open_in_browser)
}

fn open_in_browser(url: &str) -> Result<()> {
    // rundll32 avoids cmd.exe quoting rules entirely and never shows a console.
    // No cmd.exe fallback: `start` would split the URL at every '&'.
    //
    // The host may be LocalSystem (installed as a service); a browser started
    // by it would run as SYSTEM on the user's desktop, so it is launched with
    // the console user's token instead.
    #[cfg(windows)]
    if crate::desktop::is_system() {
        crate::desktop::launch_as_console_user(
            "rundll32.exe",
            &["url.dll,FileProtocolHandler", url],
        )
        .map_err(|e| anyhow::anyhow!("cannot open the browser: {e}"))?;
        return Ok(());
    }

    let mut launcher = std::process::Command::new("rundll32.exe");
    launcher.arg("url.dll,FileProtocolHandler").arg(url);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        launcher.creation_flags(crate::net::CREATE_NO_WINDOW);
    }
    match launcher.status() {
        Ok(s) if s.success() => Ok(()),
        _ => {
            let mut fallback = std::process::Command::new("explorer.exe");
            fallback.arg(url);
            fallback.status()?;
            Ok(())
        }
    }
}
