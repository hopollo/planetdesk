//! Local nicknames for other PCs.
//!
//! Renaming a card in the device list only changes what this window shows.
//! Stored in `%APPDATA%\PlanetDesk\aliases.json`, keyed by the name the PC
//! announces (lowercase), so nothing is published to the LAN or the account.

use std::collections::HashMap;
use std::path::PathBuf;

fn path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(base).join("PlanetDesk").join("aliases.json"))
}

pub fn key(name: &str) -> String {
    name.trim().to_lowercase()
}

pub fn load() -> HashMap<String, String> {
    path()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn save(aliases: &HashMap<String, String>) {
    let Some(path) = path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    match serde_json::to_vec_pretty(aliases) {
        Ok(bytes) => {
            if let Err(e) = std::fs::write(&path, bytes) {
                tracing::warn!(error = %e, "could not save device nicknames");
            }
        }
        Err(e) => tracing::warn!(error = %e, "could not encode device nicknames"),
    }
}
