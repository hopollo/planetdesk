//! In-memory device registry with a debounced JSON file behind it.
//!
//! The relay owns presence now, so the Firestore read/write budget is zero for
//! PCs. The registry is plain data and knows nothing about sockets: the server
//! tells it which peer holds a device, and every lookup is already scoped by
//! the account uid, so one account can never see or dial another's devices.
//!
//! Persistence keeps the *last known* state of devices that are currently
//! offline. That is what lets the controller list a sleeping PC and wake it
//! instead of losing it the moment the host disconnects.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use planetdesk_core::relay::{
    clean_device_name, valid_device_key, DeviceEntry, DeviceInfo, MAX_DEVICES_PER_ACCOUNT,
};

/// One device as the relay tracks it. `online_peer` is the routing id of the
/// TCP connection that published it, and is never persisted.
#[derive(Debug, Clone)]
struct Entry {
    info: DeviceInfo,
    last_seen: u64,
    online_peer: Option<String>,
}

#[derive(Debug, Default)]
pub struct Registry {
    accounts: HashMap<String, HashMap<String, Entry>>,
    path: Option<PathBuf>,
    dirty: bool,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct Persisted {
    #[serde(default)]
    accounts: HashMap<String, Vec<PersistedDevice>>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct PersistedDevice {
    #[serde(flatten)]
    info: DeviceInfo,
    last_seen: u64,
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Registry {
    /// Opens the registry, loading `path` when it exists. A corrupt file is
    /// ignored (with a warning) rather than stopping the relay, because stale
    /// presence data is not worth an outage.
    pub fn open(path: Option<PathBuf>) -> Self {
        let mut registry = Self {
            path,
            ..Default::default()
        };
        if let Some(path) = registry.path.clone() {
            match std::fs::read_to_string(&path) {
                Ok(text) => match serde_json::from_str::<Persisted>(&text) {
                    Ok(saved) => registry.load(saved),
                    Err(e) => tracing::warn!(path = %path.display(), error = %e, "ignoring corrupt relay state"),
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => tracing::warn!(path = %path.display(), error = %e, "relay state unreadable"),
            }
        }
        registry
    }

    fn load(&mut self, saved: Persisted) {
        for (uid, devices) in saved.accounts {
            let mut map = HashMap::new();
            for device in devices {
                map.insert(
                    device.info.id.clone(),
                    Entry {
                        info: device.info,
                        last_seen: device.last_seen,
                        online_peer: None,
                    },
                );
            }
            if !map.is_empty() {
                self.accounts.insert(uid, map);
            }
        }
    }

    /// A host announced itself on `peer`. Returns the accepted info.
    pub fn publish(
        &mut self,
        uid: &str,
        peer: &str,
        mut info: DeviceInfo,
    ) -> Result<DeviceInfo, String> {
        if !valid_device_key(&info.id) {
            return Err("invalid device id".into());
        }
        info.name = clean_device_name(&info.name);
        info.os = info.os.trim().chars().take(32).collect();
        info.address = info.address.trim().chars().take(64).collect();
        info.webtransport_cert_hash = info.webtransport_cert_hash.trim().chars().take(128).collect();
        // Only a real fingerprint is republished: a host that sends anything
        // else simply has no LAN pin, and controllers take the relay path.
        info.lan_cert_hash = match planetdesk_core::quic::parse_hash(&info.lan_cert_hash) {
            Some(digest) => planetdesk_core::quic::hash_hex(&digest),
            None => String::new(),
        };
        info.mac = info.mac.trim().chars().take(32).collect();
        info.broadcast = info.broadcast.trim().chars().take(64).collect();

        let devices = self.accounts.entry(uid.to_string()).or_default();
        if let Some(entry) = devices.get(&info.id) {
            if let Some(owner) = &entry.online_peer {
                if owner != peer {
                    return Err("this device is online from another connection".into());
                }
            }
        } else if devices.len() >= MAX_DEVICES_PER_ACCOUNT {
            return Err(format!(
                "this account already has {MAX_DEVICES_PER_ACCOUNT} devices"
            ));
        }
        devices.insert(
            info.id.clone(),
            Entry {
                info: info.clone(),
                last_seen: now_secs(),
                online_peer: Some(peer.to_string()),
            },
        );
        self.dirty = true;
        Ok(info)
    }

    /// The publishing connection went away. The device stays listed, offline.
    pub fn unpublish(&mut self, uid: &str, peer: &str, device_id: &str) {
        let Some(devices) = self.accounts.get_mut(uid) else {
            return;
        };
        if let Some(entry) = devices.get_mut(device_id) {
            if entry.online_peer.as_deref() == Some(peer) {
                entry.online_peer = None;
                entry.last_seen = now_secs();
                self.dirty = true;
            }
        }
    }

    pub fn rename(&mut self, uid: &str, device_id: &str, name: &str) -> Result<String, String> {
        let entry = self
            .accounts
            .get_mut(uid)
            .and_then(|devices| devices.get_mut(device_id))
            .ok_or_else(|| "no such device".to_string())?;
        let name = clean_device_name(name);
        entry.info.name = name.clone();
        self.dirty = true;
        Ok(name)
    }

    /// Removes an offline device. A live one must be renamed or left alone:
    /// deleting it would only make the next Publish reappear.
    pub fn forget(&mut self, uid: &str, device_id: &str) -> Result<bool, String> {
        let Some(devices) = self.accounts.get_mut(uid) else {
            return Ok(false);
        };
        match devices.get(device_id) {
            Some(entry) if entry.online_peer.is_some() => {
                Err("the device is online; stop it before forgetting it".into())
            }
            Some(_) => {
                devices.remove(device_id);
                if devices.is_empty() {
                    self.accounts.remove(uid);
                }
                self.dirty = true;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    pub fn list(&self, uid: &str) -> Vec<DeviceEntry> {
        let Some(devices) = self.accounts.get(uid) else {
            return Vec::new();
        };
        let mut rows: Vec<DeviceEntry> = devices
            .values()
            .map(|entry| DeviceEntry {
                info: entry.info.clone(),
                online: entry.online_peer.is_some(),
                last_seen: entry.last_seen,
            })
            .collect();
        rows.sort_by(|a, b| {
            b.online.cmp(&a.online).then_with(|| {
                a.info
                    .name
                    .to_lowercase()
                    .cmp(&b.info.name.to_lowercase())
            })
        });
        rows
    }

    /// Resolves a dial inside one account only. Returns the device and the
    /// peer id of its live connection.
    pub fn dial(&self, uid: &str, device_id: &str) -> Option<(DeviceInfo, String)> {
        let entry = self.accounts.get(uid)?.get(device_id)?;
        let peer = entry.online_peer.clone()?;
        Some((entry.info.clone(), peer))
    }

    /// Writes the file if anything changed. Called from a slow timer so a
    /// burst of publishes costs one write, not one per message.
    pub fn save_if_dirty(&mut self) -> std::io::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        let Some(path) = self.path.clone() else {
            self.dirty = false;
            return Ok(());
        };
        let mut saved = Persisted::default();
        for (uid, devices) in &self.accounts {
            saved.accounts.insert(
                uid.clone(),
                devices
                    .values()
                    .map(|entry| PersistedDevice {
                        info: entry.info.clone(),
                        last_seen: entry.last_seen,
                    })
                    .collect(),
            );
        }
        let text = serde_json::to_string_pretty(&saved).map_err(std::io::Error::other)?;
        write_atomic(&path, text.as_bytes())?;
        self.dirty = false;
        Ok(())
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir)?;
        }
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    // Windows rename fails when the target exists, so remove it first; the
    // short window without a state file is harmless because the relay keeps
    // the authoritative copy in memory.
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, name: &str) -> DeviceInfo {
        DeviceInfo {
            id: id.into(),
            name: name.into(),
            os: "windows".into(),
            address: "10.0.0.5:47820".into(),
            webtransport_cert_hash: String::new(),
            lan_cert_hash: String::new(),
            mac: String::new(),
            broadcast: String::new(),
        }
    }

    fn temp_state() -> PathBuf {
        std::env::temp_dir().join(format!("pd-relay-test-{}.json", rand::random::<u64>()))
    }

    #[test]
    fn publish_subscribe_and_offline_after_disconnect() {
        let mut registry = Registry::open(None);
        registry
            .publish("uid-a", "peer-1", device("111111111", " Studio "))
            .unwrap();
        let rows = registry.list("uid-a");
        assert_eq!(rows.len(), 1);
        assert!(rows[0].online);
        assert_eq!(rows[0].info.name, "Studio");

        registry.unpublish("uid-a", "peer-1", "111111111");
        let rows = registry.list("uid-a");
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].online);
        assert!(rows[0].last_seen > 0);
    }

    #[test]
    fn another_connection_cannot_take_a_live_device() {
        let mut registry = Registry::open(None);
        registry
            .publish("uid-a", "peer-1", device("111111111", "Studio"))
            .unwrap();
        let err = registry
            .publish("uid-a", "peer-2", device("111111111", "Squatter"))
            .unwrap_err();
        assert!(err.contains("another connection"), "{err}");
        // The same connection may refresh its own entry.
        registry
            .publish("uid-a", "peer-1", device("111111111", "Renamed"))
            .unwrap();
    }

    #[test]
    fn one_uid_never_sees_or_dials_another_uids_device() {
        let mut registry = Registry::open(None);
        registry
            .publish("uid-a", "peer-a", device("111111111", "A"))
            .unwrap();
        registry
            .publish("uid-b", "peer-b", device("222222222", "B"))
            .unwrap();

        let a = registry.list("uid-a");
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].info.id, "111111111");
        assert!(registry.dial("uid-a", "222222222").is_none());
        assert!(registry.dial("uid-b", "111111111").is_none());
        assert_eq!(registry.dial("uid-a", "111111111").unwrap().1, "peer-a");

        // Renaming across accounts is refused too.
        assert!(registry.rename("uid-a", "222222222", "hijack").is_err());
        assert!(!registry.forget("uid-a", "222222222").unwrap());
        assert_eq!(registry.list("uid-b")[0].info.name, "B");
    }

    #[test]
    fn dial_requires_an_online_device() {
        let mut registry = Registry::open(None);
        registry
            .publish("uid-a", "peer-a", device("111111111", "A"))
            .unwrap();
        registry.unpublish("uid-a", "peer-a", "111111111");
        assert!(registry.dial("uid-a", "111111111").is_none());
    }

    #[test]
    fn rename_is_pushed_as_the_cleaned_name() {
        let mut registry = Registry::open(None);
        registry
            .publish("uid-a", "peer-a", device("111111111", "A"))
            .unwrap();
        let name = registry.rename("uid-a", "111111111", "  Living room\n").unwrap();
        assert_eq!(name, "Living room");
        assert_eq!(registry.list("uid-a")[0].info.name, "Living room");
    }

    #[test]
    fn forget_removes_only_offline_devices() {
        let mut registry = Registry::open(None);
        registry
            .publish("uid-a", "peer-a", device("111111111", "A"))
            .unwrap();
        assert!(registry.forget("uid-a", "111111111").is_err());
        registry.unpublish("uid-a", "peer-a", "111111111");
        assert!(registry.forget("uid-a", "111111111").unwrap());
        assert!(registry.list("uid-a").is_empty());
    }

    #[test]
    fn state_survives_a_restart_and_comes_back_offline() {
        let path = temp_state();
        let mut registry = Registry::open(Some(path.clone()));
        registry
            .publish("uid-a", "peer-a", device("111111111", "Studio"))
            .unwrap();
        registry.save_if_dirty().unwrap();
        drop(registry);

        let reloaded = Registry::open(Some(path.clone()));
        let rows = reloaded.list("uid-a");
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].online);
        assert_eq!(rows[0].info.name, "Studio");
        assert!(rows[0].last_seen > 0);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn the_per_account_device_cap_is_enforced() {
        let mut registry = Registry::open(None);
        for i in 0..MAX_DEVICES_PER_ACCOUNT {
            registry
                .publish("uid-a", "peer-a", device(&format!("10000000{i:02}"), "PC"))
                .unwrap();
        }
        let err = registry
            .publish("uid-a", "peer-a", device("999999999", "One too many"))
            .unwrap_err();
        assert!(err.contains("already has"), "{err}");
    }
}
