//! The local control pipe the desktop controller talks to.
//!
//! The service (or a `--console` host) owns this server; the tray window only
//! ever reads and writes through it, so the controller can run in the user's
//! session while the host body runs as SYSTEM.

use planetdesk_ipc::{Request, Response, SettingsPatch, SettingsView, Status};

/// Starts the pipe server on a background thread. Errors are logged, not fatal:
/// the host stays useful even if the controller cannot reach it.
pub fn start() {
    if let Err(e) = std::thread::Builder::new()
        .name("pd-control".into())
        .spawn(|| {
            if let Err(e) = planetdesk_ipc::serve(handle) {
                tracing::warn!(error = %e, "local control pipe unavailable");
            }
        })
    {
        tracing::warn!(error = %e, "local control thread unavailable");
    }
}

fn handle(request: Request) -> Response {
    match request {
        Request::Status => Response::Status(status()),
        Request::SetSettings { patch } => {
            apply(patch);
            Response::Ok
        }
        Request::SetPassword { password } => {
            let password = password
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty());
            crate::settings::set_password(password);
            Response::Ok
        }
        Request::StartCode => {
            crate::assist::start();
            Response::Ok
        }
        Request::StopCode => {
            crate::assist::stop();
            Response::Ok
        }
    }
}

fn apply(patch: SettingsPatch) {
    if patch.is_empty() {
        return;
    }
    let renamed = patch.device_name.is_some();
    let update_mode_changed = patch.update_mode.is_some();
    crate::settings::update(|settings| {
        if let Some(value) = patch.allow_remote_control {
            settings.allow_remote_control = value;
        }
        if let Some(value) = patch.allow_file_transfer {
            settings.allow_file_transfer = value;
        }
        if let Some(value) = patch.multi_viewer {
            settings.multi_viewer = value;
        }
        if let Some(value) = patch.auto_lock {
            settings.auto_lock = value;
        }
        if let Some(value) = patch.allow_power_control {
            settings.allow_power_control = value;
        }
        if let Some(value) = patch.prevent_sleep {
            settings.prevent_sleep = value;
        }
        if let Some(value) = patch.close_to_tray {
            settings.close_to_tray = value;
        }
        if let Some(value) = patch.allow_remote_boot {
            settings.allow_remote_boot = value;
        }
        if let Some(value) = patch.download_dir {
            settings.download_dir = value.trim().to_string();
        }
        if let Some(value) = patch.device_name {
            settings.device_name = value.trim().chars().take(64).collect();
        }
        if let Some(value) = patch.language {
            settings.language = match value.as_str() {
                "en" | "fr" => value,
                _ => "auto".to_string(),
            };
        }
        if let Some(value) = patch.update_mode {
            settings.update_mode = crate::settings::normalize_update_mode(&value);
        }
    });
    if renamed {
        crate::state::rename(crate::hostname());
        crate::cloud::republish();
    }
    if update_mode_changed {
        crate::github_update::nudge();
    }
}

fn status() -> Status {
    let assist = crate::assist::snapshot();
    let settings = crate::settings::snapshot();
    let update = crate::github_update::snapshot();
    let (controller, controller_session) = crate::multi::hub().controller().unwrap_or_default();
    Status {
        controller,
        controller_session,
        device_id: crate::assist::format_id(&crate::assist::id()),
        host_name: crate::hostname(),
        address: planetdesk_core::discovery::primary_address(crate::server::DEFAULT_PORT),
        version: env!("CARGO_PKG_VERSION").to_string(),
        assist_active: assist.active,
        assist_code: assist.code,
        assist_seconds: assist.remaining_secs,
        settings: SettingsView {
            allow_remote_control: settings.allow_remote_control,
            allow_file_transfer: settings.allow_file_transfer,
            multi_viewer: settings.multi_viewer,
            auto_lock: settings.auto_lock,
            allow_power_control: settings.allow_power_control,
            prevent_sleep: settings.prevent_sleep,
            close_to_tray: settings.close_to_tray,
            allow_remote_boot: settings.allow_remote_boot,
            download_dir: settings.download_dir,
            language: settings.language,
            has_password: !settings.password_hash.is_empty(),
            update_mode: crate::settings::normalize_update_mode(&settings.update_mode),
        },
        update: planetdesk_ipc::UpdateView {
            state: update.state,
            version: update.version,
            percent: update.percent,
            message: update.message,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_never_leaks_the_password_hash() {
        let Status { settings, .. } = status();
        let serialized = serde_json::to_string(&settings).unwrap();
        assert!(!serialized.contains("password_hash"));
        let hash = crate::settings::snapshot().password_hash;
        if !hash.is_empty() {
            assert!(!serialized.contains(&hash));
        }
    }

    #[test]
    fn empty_patch_keeps_the_saved_settings() {
        let before = crate::settings::snapshot();
        apply(SettingsPatch::default());
        let after = crate::settings::snapshot();
        assert_eq!(before.allow_remote_control, after.allow_remote_control);
        assert_eq!(before.password_hash, after.password_hash);
    }

    #[test]
    fn status_reports_the_update_mode() {
        let Status { settings, update, .. } = status();
        assert!(matches!(settings.update_mode.as_str(), "auto" | "notify" | "off"));
        assert!(matches!(
            update.state.as_str(),
            "idle" | "checking" | "downloading" | "ready" | "installing" | "error"
        ));
        assert!(update.percent <= 100);
    }
}
