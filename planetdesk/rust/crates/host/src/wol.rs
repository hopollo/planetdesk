//! Wake-on-LAN details published with the device document.
//!
//! A phone that wants to wake this PC needs the NIC's MAC address and the
//! subnet's broadcast address, because the PC is off and has no address of its
//! own. The host publishes both at every heartbeat so the controller can build
//! a magic packet without asking the sleeping machine.

/// MAC and directed broadcast of the adapter used for the LAN.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WakeInfo {
    /// Colon-separated upper-case MAC, e.g. `AA:BB:CC:DD:EE:FF`.
    pub mac: String,
    /// Dotted IPv4 broadcast of the adapter's subnet.
    pub broadcast: String,
}

impl WakeInfo {
    /// `6 * 0xFF` followed by the MAC sixteen times: the standard magic packet.
    /// The host only advertises the address; the controller builds the packet,
    /// so this lives here for the tests that pin the wire format.
    #[cfg(test)]
    pub fn magic_packet(&self) -> Option<Vec<u8>> {
        let mac: Vec<u8> = self
            .mac
            .split(':')
            .map(|part| u8::from_str_radix(part, 16))
            .collect::<Result<_, _>>()
            .ok()?;
        if mac.len() != 6 {
            return None;
        }
        let mut packet = Vec::with_capacity(102);
        packet.extend_from_slice(&[0xFF; 6]);
        for _ in 0..16 {
            packet.extend_from_slice(&mac);
        }
        Some(packet)
    }
}

/// Best-effort details of the adapter that is up and carries a routable IPv4
/// address. Returns `None` when nothing suitable is connected, so the caller
/// simply omits the fields.
#[cfg(windows)]
pub fn wake_info() -> Option<WakeInfo> {
    use windows::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::AF_INET;

    const ERROR_BUFFER_OVERFLOW: u32 = 111;
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;

    // The struct needs 8-byte alignment; a u64 buffer provides it.
    let mut size: u32 = 16 * 1024;
    let mut buf: Vec<u64> = vec![0; (size as usize).div_ceil(8)];
    loop {
        let rc = unsafe {
            GetAdaptersAddresses(
                AF_INET.0 as u32,
                flags,
                None,
                Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut size,
            )
        };
        if rc == 0 {
            break;
        }
        if rc != ERROR_BUFFER_OVERFLOW {
            return None;
        }
        buf = vec![0; (size as usize).div_ceil(8)];
    }

    let mut adapter = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    while !adapter.is_null() {
        let a = unsafe { &*adapter };
        let next = a.Next;
        if a.OperStatus == IfOperStatusUp
            && a.PhysicalAddressLength == 6
            && !a.PhysicalAddress[..6].iter().all(|b| *b == 0)
        {
            if let Some((ip, prefix)) = first_ipv4(a.FirstUnicastAddress) {
                if is_private(ip) {
                    let mask = if prefix >= 32 {
                        u32::MAX
                    } else if prefix == 0 {
                        0
                    } else {
                        !((1u32 << (32 - prefix)) - 1)
                    };
                    let mac = a.PhysicalAddress[..6]
                        .iter()
                        .map(|b| format!("{b:02X}"))
                        .collect::<Vec<_>>()
                        .join(":");
                    let bc = ip | !mask;
                    return Some(WakeInfo {
                        mac,
                        broadcast: std::net::Ipv4Addr::from(bc).to_string(),
                    });
                }
            }
        }
        adapter = next;
    }
    None
}

#[cfg(windows)]
fn first_ipv4(
    mut unicast: *mut windows::Win32::NetworkManagement::IpHelper::IP_ADAPTER_UNICAST_ADDRESS_LH,
) -> Option<(u32, u8)> {
    use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR, SOCKADDR_IN};

    while !unicast.is_null() {
        let u = unsafe { &*unicast };
        if !u.Address.lpSockaddr.is_null()
            && u.Address.iSockaddrLength as usize >= std::mem::size_of::<SOCKADDR_IN>()
        {
            let sa = unsafe { &*(u.Address.lpSockaddr as *const SOCKADDR) };
            if sa.sa_family == AF_INET {
                let sin = unsafe { &*(u.Address.lpSockaddr as *const SOCKADDR_IN) };
                let octets = unsafe { sin.sin_addr.S_un.S_addr }.to_ne_bytes();
                let ip = u32::from_be_bytes(octets);
                if ip != 0 && !is_apipa(ip) && ip != u32::from(std::net::Ipv4Addr::LOCALHOST) {
                    return Some((ip, u.OnLinkPrefixLength));
                }
            }
        }
        unicast = u.Next;
    }
    None
}

#[cfg(windows)]
fn is_private(ip: u32) -> bool {
    let [a, b, _, _] = ip.to_be_bytes();
    a == 10 || (a == 192 && b == 168) || (a == 172 && (16..=31).contains(&b)) || is_apipa(ip)
}

#[cfg(windows)]
fn is_apipa(ip: u32) -> bool {
    let [a, b, _, _] = ip.to_be_bytes();
    a == 169 && b == 254
}

#[cfg(not(windows))]
pub fn wake_info() -> Option<WakeInfo> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magic_packet_shape() {
        let info = WakeInfo {
            mac: "AA:BB:CC:DD:EE:FF".into(),
            broadcast: "192.168.1.255".into(),
        };
        let packet = info.magic_packet().unwrap();
        assert_eq!(packet.len(), 102);
        assert_eq!(&packet[..6], &[0xFF; 6]);
        assert_eq!(&packet[6..12], &[0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);
        assert_eq!(&packet[96..], &[0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);
    }

    #[test]
    fn bad_mac_is_rejected() {
        let info = WakeInfo {
            mac: "nope".into(),
            broadcast: "255.255.255.255".into(),
        };
        assert!(info.magic_packet().is_none());
    }
}
