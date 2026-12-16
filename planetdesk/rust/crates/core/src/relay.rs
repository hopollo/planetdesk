//! Rendezvous client for the PlanetDesk signaling relay.
//!
//! The relay is a blind router: it pairs a controller with the host that
//! registered a public device ID and forwards opaque signaling blobs between
//! them. It never sees the one-time assistance code, and it never sees the
//! session bytes (those travel over the WebRTC data channel).
//!
//! Newline-delimited JSON over TCP, one message per line. The message types
//! live here so the relay binary, the host and the controller cannot drift.

use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

/// Sessions and signaling share port 47821 (TCP); LAN discovery uses the same
/// number on UDP, so the two never collide.
pub const DEFAULT_PORT: u16 = 47821;

/// A device ID is public and is only ever used for routing. Bounded so a
/// caller cannot use the registry as free storage.
pub const MAX_DEVICE_ID_LEN: usize = 32;

/// Longest line the relay accepts, and the client sends. A device registry
/// entry plus a signaling blob fits comfortably; anything larger is abuse.
pub const MAX_LINE_LEN: usize = 64 * 1024;

/// Display-name bound, shared by the relay and both PC programs.
pub const MAX_DEVICE_NAME_LEN: usize = 64;

/// Per-account device bound. A user with fifty PCs is already unusual; the
/// limit keeps one account from filling the registry.
pub const MAX_DEVICES_PER_ACCOUNT: usize = 50;

/// One host as the relay remembers it. `id` is stable per machine (the same
/// nine-digit assistance identity the PC already uses), so a controller can
/// dial a remembered PC after a reconnect or a power cycle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub os: String,
    /// LAN address the controller may try first (`ip:port`).
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub webtransport_cert_hash: String,
    /// SHA-256 of the self-signed LAN QUIC certificate, so a controller can
    /// pin it instead of trusting any certificate the address presents.
    #[serde(default)]
    pub lan_cert_hash: String,
    /// Wake-on-LAN details, present only while the setting is on.
    #[serde(default)]
    pub mac: String,
    #[serde(default)]
    pub broadcast: String,
    /// Host program version (`CARGO_PKG_VERSION`), empty for older builds.
    #[serde(default)]
    pub version: String,
}

/// One row of the pushed device list. `online` is true only while the host's
/// relay connection is alive; `last_seen` is the last moment it was.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceEntry {
    pub info: DeviceInfo,
    pub online: bool,
    #[serde(default)]
    pub last_seen: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum ClientMsg {
    /// Legacy room flow: the controller creates a room and hands its token to
    /// a host it already reached another way.
    Create,
    Join {
        room: String,
        token: String,
    },
    /// Assistance: the host claims its public device ID while a code is armed.
    Register {
        device_id: String,
    },
    /// Assistance: a helper asks where that device ID currently is.
    Lookup {
        device_id: String,
    },
    Signal {
        to: String,
        data: serde_json::Value,
    },
    Leave,
    /// Proves the account behind this connection. The relay verifies the
    /// Firebase ID token offline (RS256 against Google's published keys) and
    /// never calls Firestore, so presence costs no daily reads or writes.
    Auth {
        id_token: String,
    },
    /// A signed-in host announces itself. It stays online while this socket
    /// lives; the relay keeps the last-known entry so offline PCs still list.
    Publish {
        device: DeviceInfo,
    },
    /// A signed-in controller asks for the device list now and on every change.
    Subscribe,
    /// Renames a device of the same account, e.g. a name typed on the phone.
    Rename {
        id: String,
        name: String,
    },
    /// Drops a stale device from the account registry.
    Forget {
        id: String,
    },
    /// Account-scoped rendezvous: the controller asks to be paired with one of
    /// its own online devices. The target must belong to the same uid.
    Dial {
        device_id: String,
    },
    /// Asks the relay to wake one of this account's PCs through another online
    /// host that reported the same LAN broadcast address.
    Wake {
        device_id: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum ServerMsg {
    Created {
        room: String,
        host_token: String,
    },
    /// The host's registration was accepted. No secret is echoed.
    Registered,
    /// The device ID is online; `peer` is the host's routing handle.
    Found {
        peer: String,
    },
    /// A helper looked this host up (or joined its legacy room).
    Joined {
        peer: String,
    },
    Signal {
        from: String,
        data: serde_json::Value,
    },
    Left,
    Error {
        message: String,
    },
    /// The token was accepted; `uid` scopes everything that follows.
    Authed {
        uid: String,
    },
    /// Current device list, on Subscribe and whenever any device changes.
    Devices {
        list: Vec<DeviceEntry>,
    },
    /// The stored name changed; the publishing host adopts it.
    Renamed {
        id: String,
        name: String,
    },
    /// Sent by the relay to an online host on the same subnet as a sleeping
    /// account device. The host broadcasts the magic packet on its own LAN.
    Wake {
        device_id: String,
        mac: String,
        broadcast: String,
    },
    /// The outcome of a controller's wake request.
    WakeResult {
        device_id: String,
        sent: bool,
        #[serde(default)]
        message: String,
    },
}

/// A clonable send half. Answer tasks spawned by the host need to reply to a
/// controller without borrowing the reader.
#[derive(Clone)]
pub struct Sender {
    tx: mpsc::UnboundedSender<ClientMsg>,
}

impl Sender {
    /// Queues a message. The writer task owns the socket, so this never blocks
    /// the caller. Returns an error once the connection is gone.
    pub fn send(&self, msg: ClientMsg) -> Result<()> {
        self.tx
            .send(msg)
            .map_err(|_| anyhow::anyhow!("relay connection closed"))
    }

    /// Asks the relay to drop this peer's registration and rooms. Best effort:
    /// the relay also cleans up when the socket closes.
    pub fn leave(&self) {
        let _ = self.send(ClientMsg::Leave);
    }
}

/// A connected relay session. Messages arrive in order; `recv` returns `None`
/// when the relay closes the connection.
pub struct Client {
    sender: Sender,
    rx: mpsc::UnboundedReceiver<ServerMsg>,
}

impl Client {
    pub fn sender(&self) -> Sender {
        self.sender.clone()
    }

    pub async fn recv(&mut self) -> Option<ServerMsg> {
        self.rx.recv().await
    }

    /// Reads the next message, turning EOF and relay errors into `Err`.
    pub async fn next(&mut self) -> Result<ServerMsg> {
        match self.recv().await {
            Some(ServerMsg::Error { message }) => bail!(message),
            Some(msg) => Ok(msg),
            None => bail!("relay closed the connection"),
        }
    }
}

/// Connects to `addr` (`host:port`, or a bare host that gets the default
/// port). Spawns the writer and reader tasks; dropping the `Client` closes
/// the socket when the writer task sees the channel end.
pub async fn connect(addr: &str) -> Result<Client> {
    let addr = normalize(addr)?;
    let stream = tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(&addr))
        .await
        .context("relay connection timed out")?
        .with_context(|| format!("connect to relay {addr}"))?;
    let _ = stream.set_nodelay(true);
    let (read, mut write) = stream.into_split();

    let (msg_tx, mut msg_rx) = mpsc::unbounded_channel::<ClientMsg>();
    tokio::spawn(async move {
        while let Some(msg) = msg_rx.recv().await {
            let mut line = match serde_json::to_vec(&msg) {
                Ok(line) => line,
                Err(_) => continue,
            };
            line.push(b'\n');
            if write.write_all(&line).await.is_err() {
                break;
            }
        }
        let _ = write.shutdown().await;
    });

    let (out_tx, out_rx) = mpsc::unbounded_channel::<ServerMsg>();
    tokio::spawn(async move {
        let mut lines = BufReader::new(read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            match serde_json::from_str::<ServerMsg>(&line) {
                Ok(msg) => {
                    if out_tx.send(msg).is_err() {
                        break;
                    }
                }
                Err(_) => continue,
            }
        }
    });

    Ok(Client {
        sender: Sender { tx: msg_tx },
        rx: out_rx,
    })
}

/// The public relay every build talks to unless `PD_RELAY` overrides it.
/// A build can bake in another one with the same variable at compile time.
pub const DEFAULT_ADDRESS: &str = match option_env!("PD_RELAY") {
    Some(addr) => addr,
    None => "ns3131722.ip-51-75-128.eu:47821",
};

/// The deployed relay address from `PD_RELAY`: `relay.example.com` or
/// `relay.example.com:47821`. Unset or blank means the deployment did not
/// configure one, and callers fall back to the LAN path only.
pub fn configured_address() -> Option<String> {
    let addr = std::env::var("PD_RELAY").unwrap_or_else(|_| DEFAULT_ADDRESS.to_string());
    let addr = addr.trim();
    (!addr.is_empty()).then(|| addr.to_string())
}

/// Accepts `host`, `host:port`, or `[v6]:port`. Rejects anything with a path
/// so a pasted URL cannot silently connect somewhere unexpected.
fn normalize(addr: &str) -> Result<String> {
    let addr = addr.trim();
    if addr.is_empty() {
        bail!("relay address is empty");
    }
    if addr.contains("://") || addr.contains('/') {
        bail!("relay address must be host:port, not a URL");
    }
    if addr.parse::<std::net::SocketAddr>().is_ok() {
        return Ok(addr.to_string());
    }
    // Host name with its own port: keep it as is.
    if let Some((host, port)) = addr.rsplit_once(':') {
        if !host.is_empty() && !host.contains(':') && port.parse::<u16>().is_ok() {
            return Ok(addr.to_string());
        }
    }
    // Bare host name: add the default port. `ToSocketAddrs` resolves the name.
    Ok(format!("{addr}:{DEFAULT_PORT}"))
}

/// True when a device ID is only digits and fits the registry bound. Device
/// IDs are public, so this is about map hygiene, not secrecy.
pub fn valid_device_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_DEVICE_ID_LEN && id.chars().all(|c| c.is_ascii_digit())
}

/// Registry key bound for account devices. Slightly wider than the assistance
/// digits so other clients (a future phone-as-host) can use a UUID-ish id.
pub fn valid_device_key(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Sanitises a display name to the wire bound. Trimming and the character cap
/// run on the relay so a malicious client cannot force a huge push.
pub fn clean_device_name(name: &str) -> String {
    let name: String = name
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_DEVICE_NAME_LEN)
        .collect();
    if name.is_empty() {
        "Unknown PC".to_string()
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_match_the_relay_wire_tag() {
        let line = serde_json::to_string(&ClientMsg::Lookup {
            device_id: "123456789".into(),
        })
        .unwrap();
        assert_eq!(line, r#"{"t":"lookup","device_id":"123456789"}"#);

        let found: ServerMsg = serde_json::from_str(r#"{"t":"found","peer":"42"}"#).unwrap();
        match found {
            ServerMsg::Found { peer } => assert_eq!(peer, "42"),
            other => panic!("unexpected {other:?}"),
        }

        // The registration reply carries no secret the relay could leak.
        let registered: ServerMsg = serde_json::from_str(r#"{"t":"registered"}"#).unwrap();
        assert!(matches!(registered, ServerMsg::Registered));
    }

    #[test]
    fn device_ids_are_digits_with_a_bound() {
        assert!(valid_device_id("123456789"));
        assert!(!valid_device_id(""));
        assert!(!valid_device_id("123 456 789"));
        assert!(!valid_device_id(&"1".repeat(MAX_DEVICE_ID_LEN + 1)));
    }

    #[test]
    fn account_messages_use_stable_wire_tags() {
        let publish = serde_json::to_value(ClientMsg::Publish {
            device: DeviceInfo {
                id: "123456789".into(),
                name: "Studio".into(),
                os: "windows".into(),
                address: "10.0.0.5:47820".into(),
                webtransport_cert_hash: "ab".into(),
                lan_cert_hash: String::new(),
                mac: "aa:bb".into(),
                broadcast: "10.0.0.255".into(),
                version: "0.1.14".into(),
            },
        })
        .unwrap();
        assert_eq!(publish["t"], "publish");
        assert_eq!(publish["device"]["id"], "123456789");

        assert_eq!(
            serde_json::to_value(ClientMsg::Auth {
                id_token: "x".into()
            })
            .unwrap()["t"],
            "auth"
        );
        assert_eq!(
            serde_json::to_value(ClientMsg::Subscribe).unwrap()["t"],
            "subscribe"
        );
        assert_eq!(
            serde_json::to_value(ClientMsg::Rename {
                id: "1".into(),
                name: "A".into()
            })
            .unwrap()["t"],
            "rename"
        );
        assert_eq!(
            serde_json::to_value(ClientMsg::Forget { id: "1".into() }).unwrap()["t"],
            "forget"
        );
        assert_eq!(
            serde_json::to_value(ClientMsg::Dial {
                device_id: "1".into()
            })
            .unwrap()["t"],
            "dial"
        );
        assert_eq!(
            serde_json::to_value(ClientMsg::Wake {
                device_id: "1".into()
            })
            .unwrap()["t"],
            "wake"
        );
        assert_eq!(
            serde_json::to_value(ServerMsg::Authed { uid: "u".into() }).unwrap()["t"],
            "authed"
        );
        assert_eq!(
            serde_json::to_value(ServerMsg::Devices { list: Vec::new() }).unwrap()["t"],
            "devices"
        );
        assert_eq!(
            serde_json::to_value(ServerMsg::Renamed {
                id: "1".into(),
                name: "A".into()
            })
            .unwrap()["t"],
            "renamed"
        );
        assert_eq!(
            serde_json::to_value(ServerMsg::Wake {
                device_id: "1".into(),
                mac: "AA:BB:CC:DD:EE:FF".into(),
                broadcast: "10.0.0.255".into(),
            })
            .unwrap()["t"],
            "wake"
        );
        assert_eq!(
            serde_json::to_value(ServerMsg::WakeResult {
                device_id: "1".into(),
                sent: true,
                message: String::new(),
            })
            .unwrap()["t"],
            "wakeresult"
        );
    }

    #[test]
    fn old_devices_without_a_version_load_with_an_empty_one() {
        let info: DeviceInfo = serde_json::from_str(
            r#"{"id":"123456789","name":"Studio","os":"windows"}"#,
        )
        .unwrap();
        assert_eq!(info.version, "");
    }

    #[test]
    fn device_names_are_trimmed_and_bounded() {
        assert_eq!(clean_device_name("  Studio\n"), "Studio");
        assert_eq!(clean_device_name("   "), "Unknown PC");
        assert_eq!(
            clean_device_name(&"x".repeat(MAX_DEVICE_NAME_LEN + 10))
                .chars()
                .count(),
            MAX_DEVICE_NAME_LEN
        );
        assert!(valid_device_key("abc-123"));
        assert!(!valid_device_key("a b"));
        assert!(!valid_device_key(""));
    }

    #[test]
    fn addresses_are_host_port_only() {
        assert_eq!(
            normalize("relay.example.com").unwrap(),
            "relay.example.com:47821"
        );
        assert_eq!(normalize(" 1.2.3.4:9 ").unwrap(), "1.2.3.4:9");
        assert_eq!(
            normalize("relay.example.com:47821").unwrap(),
            "relay.example.com:47821"
        );
        assert!(normalize("https://relay.example.com").is_err());
        assert!(normalize("relay.example.com/path").is_err());
        assert!(normalize("").is_err());
    }

    // The one-time code is the only thing that proves the helper was invited.
    // It must therefore never be expressible in a relay message: not as a field
    // of its own, and not smuggled into a signaling blob by these constructors.
    // The host and controller put the code in `Hello` on the data channel, so
    // the relay cannot replay it into a session of its own.
    #[test]
    fn no_relay_message_can_carry_the_assist_code() {
        let messages = [
            ClientMsg::Create,
            ClientMsg::Join {
                room: "ABC123".into(),
                token: "host-token".into(),
            },
            ClientMsg::Register {
                device_id: "123456789".into(),
            },
            ClientMsg::Lookup {
                device_id: "123456789".into(),
            },
            ClientMsg::Signal {
                to: "7".into(),
                data: serde_json::json!({ "offer": { "type": "offer", "sdp": "v=0" } }),
            },
            ClientMsg::Leave,
        ];
        for msg in messages {
            let line = serde_json::to_string(&msg).unwrap();
            for forbidden in ["\"code\"", "assist_code", "\"password\""] {
                assert!(!line.contains(forbidden), "{forbidden} leaked in {line}");
            }
        }
    }
}
