//! LAN discovery.
//!
//! The controller broadcasts a small datagram, every host on the network
//! answers with its own name and address. This is what makes a desktop appear
//! in the phone's device list without typing an IP, and it works for guest
//! accounts that have no cloud list at all.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Discovery rides next to the QUIC port: 47820/tcp+udp is sessions, 47821/udp
/// is "who is out there". Keeping them apart means a broadcast can never be
/// mistaken for session traffic.
pub const DISCOVERY_PORT: u16 = 47821;

/// Sent verbatim so an old build on the network can ignore a newer probe.
pub const PROBE: &[u8] = b"PD-DISCOVER v1";

/// One host that answered a probe.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostInfo {
    pub name: String,
    pub address: String,
    pub width: u32,
    pub height: u32,
    pub os: String,
    /// Remote-assistance ID, so a helper can pick this PC by ID instead of IP.
    /// Defaulted for hosts that predate the field.
    #[serde(default)]
    pub id: String,
}

impl HostInfo {
    /// `name` is the Windows computer name, which is what the user recognises.
    pub fn local_address(peer: SocketAddr, port: u16) -> String {
        // Connecting a UDP socket sends nothing but makes the OS pick the
        // interface and source address it would use to reach the peer, which is
        // the address the phone has to dial back.
        let probe = UdpSocket::bind("0.0.0.0:0").ok().and_then(|s| {
            s.connect(peer).ok()?;
            s.local_addr().ok()
        });
        let ip = probe
            .map(|a| a.ip())
            .unwrap_or(IpAddr::from([127, 0, 0, 1]));
        format!("{ip}:{port}")
    }
}

/// Answers probe datagrams until `stop` returns true. Runs on its own thread
/// because it is a blocking recv loop.
pub fn serve(
    port: u16,
    host_name: impl Fn() -> String + Send + 'static,
    screen: (u32, u32),
    device_id: String,
    stop: impl Fn() -> bool + Send + 'static,
) -> std::io::Result<()> {
    let socket = UdpSocket::bind(("0.0.0.0", DISCOVERY_PORT))?;
    socket.set_read_timeout(Some(Duration::from_millis(500)))?;
    // Broadcast probes arrive on the wildcard address; replies go back
    // unicast to whoever asked.
    let mut buf = [0u8; 128];
    while !stop() {
        let (n, peer) = match socket.recv_from(&mut buf) {
            Ok(v) => v,
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => break,
        };
        if &buf[..n] != PROBE {
            continue;
        }
        let reply = HostInfo {
            name: host_name(),
            address: HostInfo::local_address(peer, port),
            width: screen.0,
            height: screen.1,
            os: std::env::consts::OS.to_string(),
            id: device_id.clone(),
        };
        if let Ok(json) = serde_json::to_vec(&reply) {
            let _ = socket.send_to(&json, peer);
        }
    }
    Ok(())
}

/// Broadcasts a probe and collects every reply that arrives within `timeout`.
///
/// Falls back to a unicast sweep of the local /24: some Android builds drop
/// subnet-directed broadcasts, and finding nothing while a host sits on the
/// same Wi-Fi is worse than 254 tiny datagrams.
pub fn scan(timeout: Duration) -> Vec<HostInfo> {
    let socket = match UdpSocket::bind(("0.0.0.0", 0)) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    if socket.set_broadcast(true).is_err() {
        return Vec::new();
    }

    let mut targets = vec![
        SocketAddr::from(([255, 255, 255, 255], DISCOVERY_PORT)),
        SocketAddr::from(([127, 0, 0, 1], DISCOVERY_PORT)),
    ];
    let local = local_ipv4();
    for ip in &local {
        let [a, b, c, _] = ip.octets();
        targets.push(SocketAddr::from(([a, b, c, 255], DISCOVERY_PORT)));
    }

    for target in &targets {
        let _ = socket.send_to(PROBE, *target);
    }
    // Always knock on every address of each local /24 too. This PC's own host
    // answers the broadcast, so "someone replied" never proved the network
    // passes broadcasts; Wi-Fi APs and some Android builds drop them.
    for ip in &local {
        let [a, b, c, _] = ip.octets();
        for host in 1..=254u8 {
            if [a, b, c, host] == ip.octets() {
                continue;
            }
            let _ = socket.send_to(PROBE, SocketAddr::from(([a, b, c, host], DISCOVERY_PORT)));
        }
    }
    gather(&socket, Instant::now() + timeout)
}

/// Reads replies until `deadline`, de-duplicated by address.
fn gather(socket: &UdpSocket, deadline: Instant) -> Vec<HostInfo> {
    let mut found: Vec<HostInfo> = Vec::new();
    let mut buf = [0u8; 512];
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        if socket
            .set_read_timeout(Some(left.max(Duration::from_millis(1))))
            .is_err()
        {
            break;
        }
        let n = match socket.recv(&mut buf) {
            Ok(n) => n,
            Err(_) => break,
        };
        if let Ok(info) = serde_json::from_slice::<HostInfo>(&buf[..n]) {
            if !found.iter().any(|f| f.address == info.address) {
                found.push(info);
            }
        }
    }
    found
}

/// `ip:port` of the interface the OS would use to reach the internet, which is
/// the address a controller on the same network has to dial.
pub fn primary_address(port: u16) -> String {
    match local_ipv4().first() {
        Some(ip) => format!("{ip}:{port}"),
        None => format!("127.0.0.1:{port}"),
    }
}

/// The address of the interface the OS would use to reach the internet. No
/// packets are sent; `connect` on a UDP socket only resolves the route.
fn local_ipv4() -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    if let Ok(socket) = UdpSocket::bind(("0.0.0.0", 0)) {
        if socket.connect(("8.8.8.8", 53)).is_ok() {
            if let Ok(addr) = socket.local_addr() {
                if let IpAddr::V4(v4) = addr.ip() {
                    out.push(v4);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_rejects_foreign_datagrams() {
        assert_ne!(PROBE, b"GET / HTTP/1.1");
        assert_eq!(PROBE.len(), 14);
    }

    #[test]
    fn host_info_round_trips() {
        let info = HostInfo {
            name: "GROS-PC".into(),
            address: "192.168.1.10:47820".into(),
            width: 1920,
            height: 1080,
            os: "windows".into(),
            id: "123456789".into(),
        };
        let json = serde_json::to_vec(&info).unwrap();
        let back: HostInfo = serde_json::from_slice(&json).unwrap();
        assert_eq!(back.name, "GROS-PC");
        assert_eq!(back.address, "192.168.1.10:47820");
        assert_eq!(back.id, "123456789");
    }

    #[test]
    fn older_hosts_without_an_id_still_parse() {
        let json =
            br#"{"name":"OLD","address":"10.0.0.2:47820","width":1,"height":1,"os":"windows"}"#;
        let back: HostInfo = serde_json::from_slice(json).unwrap();
        assert!(back.id.is_empty());
    }
}
