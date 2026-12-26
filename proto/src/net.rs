//! LAN-only address policy, interface enumeration and link type detection.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum LinkKind {
    Ethernet,
    WiFi,
    Loopback,
    #[default]
    Other,
}

impl LinkKind {
    pub fn label(self) -> &'static str {
        match self {
            LinkKind::Ethernet => "Ethernet",
            LinkKind::WiFi => "Wi-Fi",
            LinkKind::Loopback => "Loopback",
            LinkKind::Other => "Other",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Link {
    pub name: String,
    pub kind: LinkKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interface {
    pub link: Link,
    pub ip: IpAddr,
    /// Hardware address, where there is one.
    pub mac: Option<Mac>,
    /// Where a message to everyone on this network goes.
    pub broadcast: Option<Ipv4Addr>,
}

pub type Mac = [u8; 6];

/// True for addresses that cannot be reached from the internet.
pub fn is_lan(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => a.is_private() || a.is_link_local() || a.is_loopback(),
        IpAddr::V6(a) => match a.to_ipv4_mapped() {
            Some(m) => is_lan(IpAddr::V4(m)),
            None => {
                a.is_loopback() || (a.segments()[0] & 0xfe00) == 0xfc00 || (a.segments()[0] & 0xffc0) == 0xfe80
            }
        },
    }
}

/// IPv4 LAN addresses of interfaces that are up. Home LANs always carry IPv4,
/// and staying with one family keeps firewall rules and roaming simple.
pub fn lan_interfaces(include_loopback: bool) -> Vec<Interface> {
    let mut v: Vec<Interface> = enumerate()
        .into_iter()
        .filter(|i| i.ip.is_ipv4() && is_lan(i.ip) && (include_loopback || !i.ip.is_loopback()))
        .collect();
    v.sort_by_key(|i| (i.link.kind != LinkKind::Ethernet, i.ip));
    v.dedup_by_key(|i| i.ip);
    v
}

/// The local address the operating system would use to reach `peer` right now.
/// No packet is sent.
pub fn route_source(peer: SocketAddr) -> Option<IpAddr> {
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    s.connect(peer).ok()?;
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_unspecified()).then_some(ip)
}

pub fn link_for(ip: IpAddr) -> Link {
    enumerate()
        .into_iter()
        .find(|i| i.ip == ip)
        .map(|i| i.link)
        .unwrap_or_default()
}

/// A UDP socket with buffers large enough for keyframe bursts.
pub fn udp_socket(bind: SocketAddr) -> Result<UdpSocket> {
    if !bind.ip().is_unspecified() && !is_lan(bind.ip()) {
        bail!("{} is not a LAN address; refusing to bind", bind.ip());
    }
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::for_address(bind), Type::DGRAM, Some(Protocol::UDP))?;
    // Best effort: the system may cap these.
    let _ = s.set_recv_buffer_size(4 << 20);
    let _ = s.set_send_buffer_size(4 << 20);
    s.bind(&bind.into())?;
    Ok(s.into())
}

#[cfg(not(windows))]
fn enumerate() -> Vec<Interface> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| oper_up(&i.name))
        .map(|i| Interface {
            ip: i.ip(),
            mac: std::fs::read_to_string(format!("/sys/class/net/{}/address", i.name))
                .ok()
                .and_then(|m| crate::wake::parse_mac(m.trim())),
            broadcast: match &i.addr {
                if_addrs::IfAddr::V4(a) => a.broadcast,
                if_addrs::IfAddr::V6(_) => None,
            },
            link: Link {
                kind: unix_kind(&i.name, i.is_loopback()),
                name: i.name,
            },
        })
        .collect()
}

#[cfg(not(windows))]
fn oper_up(name: &str) -> bool {
    std::fs::read_to_string(format!("/sys/class/net/{name}/operstate"))
        .map(|s| !matches!(s.trim(), "down" | "lowerlayerdown"))
        .unwrap_or(true)
}

#[cfg(not(windows))]
fn unix_kind(name: &str, loopback: bool) -> LinkKind {
    if loopback {
        LinkKind::Loopback
    } else if name.starts_with("wl")
        || std::path::Path::new(&format!("/sys/class/net/{name}/wireless")).exists()
    {
        LinkKind::WiFi
    } else if name.starts_with("en") || name.starts_with("eth") {
        LinkKind::Ethernet
    } else {
        LinkKind::Other
    }
}

#[cfg(windows)]
fn enumerate() -> Vec<Interface> {
    use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS};
    use windows::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::{AF_INET, AF_UNSPEC, SOCKADDR_IN};

    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut len = 32 * 1024u32;
    for _ in 0..4 {
        // u64 elements give the buffer the alignment the structure needs.
        let mut buf = vec![0u64; len as usize / 8 + 1];
        let head = buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: `head` points at `len` writable bytes.
        let rc = unsafe {
            GetAdaptersAddresses(u32::from(AF_UNSPEC.0), flags, None, Some(head), &mut len)
        };
        if rc == ERROR_BUFFER_OVERFLOW.0 {
            continue;
        }
        if rc != ERROR_SUCCESS.0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut p: *const IP_ADAPTER_ADDRESSES_LH = head;
        // SAFETY: the API filled a linked list that lives inside `buf`.
        unsafe {
            while let Some(a) = p.as_ref() {
                p = a.Next;
                if a.OperStatus != IfOperStatusUp {
                    continue;
                }
                let link = Link {
                    name: a.FriendlyName.to_string().unwrap_or_default(),
                    kind: match a.IfType {
                        6 => LinkKind::Ethernet,
                        71 => LinkKind::WiFi,
                        24 => LinkKind::Loopback,
                        _ => LinkKind::Other,
                    },
                };
                let mac = (a.PhysicalAddressLength == 6)
                    .then(|| <Mac>::try_from(&a.PhysicalAddress[..6]).ok())
                    .flatten()
                    .filter(|m| *m != [0; 6]);
                let mut u = a.FirstUnicastAddress.cast_const();
                while let Some(ua) = u.as_ref() {
                    u = ua.Next.cast_const();
                    let sa = ua.Address.lpSockaddr;
                    if sa.is_null() || (*sa).sa_family != AF_INET {
                        continue;
                    }
                    let v4 = &*sa.cast::<SOCKADDR_IN>();
                    let ip = Ipv4Addr::from(u32::from_be(v4.sin_addr.S_un.S_addr));
                    out.push(Interface {
                        ip: IpAddr::V4(ip),
                        link: link.clone(),
                        mac,
                        broadcast: broadcast(ip, ua.OnLinkPrefixLength),
                    });
                }
            }
        }
        return out;
    }
    Vec::new()
}

/// The last address of the network that `ip` belongs to.
pub fn broadcast(ip: Ipv4Addr, prefix: u8) -> Option<Ipv4Addr> {
    let host = u32::MAX.checked_shr(prefix.into())?;
    (prefix > 0 && prefix < 31).then(|| Ipv4Addr::from(u32::from(ip) | host))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_policy() {
        for a in ["192.168.1.2", "10.0.0.1", "172.16.0.9", "169.254.3.3", "127.0.0.1", "fe80::1", "fd00::1", "::1", "::ffff:10.0.0.1"] {
            assert!(is_lan(a.parse().unwrap()), "{a}");
        }
        for a in ["8.8.8.8", "172.32.0.1", "100.64.0.1", "2001:db8::1", "0.0.0.0", "::ffff:8.8.8.8"] {
            assert!(!is_lan(a.parse().unwrap()), "{a}");
        }
    }

    #[test]
    fn broadcast_addresses() {
        let ip = "192.168.1.20".parse().unwrap();
        assert_eq!(broadcast(ip, 24), Some("192.168.1.255".parse().unwrap()));
        assert_eq!(broadcast(ip, 22), Some("192.168.3.255".parse().unwrap()));
        assert_eq!(broadcast(ip, 32), None);
        assert_eq!(broadcast(ip, 0), None);
    }

    #[test]
    fn refuses_public_bind() {
        assert!(udp_socket("8.8.8.8:0".parse().unwrap()).is_err());
        assert!(udp_socket("127.0.0.1:0".parse().unwrap()).is_ok());
    }

    #[test]
    fn loopback_is_listed_only_on_request() {
        assert!(lan_interfaces(true).iter().any(|i| i.ip.is_loopback()));
        assert!(lan_interfaces(false).iter().all(|i| !i.ip.is_loopback()));
        assert_eq!(route_source("127.0.0.1:9".parse().unwrap()), Some("127.0.0.1".parse().unwrap()));
    }
}
