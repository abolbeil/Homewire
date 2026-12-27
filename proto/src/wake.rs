//! Wake-on-LAN: a broadcast that a sleeping computer's network card listens
//! for. It carries no secret and can do nothing but switch the computer on.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use crate::net::{lan_interfaces, udp_socket, LinkKind, Mac};

/// Six bytes of FF, then the address sixteen times.
pub fn packet(mac: &Mac) -> [u8; 102] {
    let mut p = [0xff; 102];
    for c in p[6..].as_chunks_mut::<6>().0 {
        *c = *mac;
    }
    p
}

pub fn parse_mac(s: &str) -> Option<Mac> {
    let mut m = [0; 6];
    let mut parts = s.split([':', '-']);
    for b in &mut m {
        let p = parts.next()?;
        if p.len() != 2 {
            return None;
        }
        *b = u8::from_str_radix(p, 16).ok()?;
    }
    (parts.next().is_none() && m != [0; 6]).then_some(m)
}

pub fn format_mac(m: &Mac) -> String {
    m.map(|b| format!("{b:02X}")).join("-")
}

/// This computer's cards that a laptop could wake, cable first. Virtual
/// adapters are left out.
pub fn own_macs() -> Vec<Mac> {
    let mut v = Vec::new();
    for want in [LinkKind::Ethernet, LinkKind::WiFi] {
        for i in lan_interfaces(false) {
            if let Some(m) = i.mac.filter(|m| i.link.kind == want && !v.contains(m)) {
                v.push(m);
            }
        }
    }
    v.truncate(4);
    v
}

/// Sends the wake-up signal on every LAN interface. Returns how many packets
/// went out. `last_ip` helps with switches that still remember the desktop.
pub fn send(macs: &[Mac], last_ip: Option<IpAddr>, loopback: bool) -> usize {
    let mut sent = 0;
    for i in lan_interfaces(loopback) {
        let Ok(s) = udp_socket(SocketAddr::new(i.ip, 0)) else { continue };
        if s.set_broadcast(true).is_err() {
            continue;
        }
        let mut to: Vec<IpAddr> = vec![Ipv4Addr::BROADCAST.into()];
        to.extend(i.broadcast.map(IpAddr::V4));
        to.extend(last_ip.filter(|a| crate::net::is_lan(*a)));
        for m in macs {
            let p = packet(m);
            for a in &to {
                for port in [9, 7] {
                    sent += usize::from(s.send_to(&p, SocketAddr::new(*a, port)).is_ok());
                }
            }
        }
    }
    sent
}

/// Whether the computer at its last known address runs, even if Homewire does
/// not. An accepted or refused connection is proof; silence proves nothing,
/// because firewalls are silent too.
pub async fn is_on(ip: Option<IpAddr>) -> bool {
    let Some(ip) = ip.filter(|a| crate::net::is_lan(*a) && !a.is_loopback()) else { return false };
    // File sharing and network discovery, which Windows offers at home.
    let (a, b) = tokio::join!(answers(SocketAddr::new(ip, 445)), answers(SocketAddr::new(ip, 5357)));
    a || b
}

async fn answers(a: SocketAddr) -> bool {
    // Windows tries a refused connection again for two seconds before it says so.
    match tokio::time::timeout(Duration::from_millis(3500), tokio::net::TcpStream::connect(a)).await {
        Ok(Ok(_)) => true,
        Ok(Err(e)) => e.kind() == std::io::ErrorKind::ConnectionRefused,
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_layout() {
        let m = [1, 2, 3, 4, 5, 6];
        let p = packet(&m);
        assert_eq!(p[..6], [0xff; 6]);
        assert!(p[6..].chunks(6).all(|c| c == m));
        assert_eq!(p[6..].len() / 6, 16);
    }

    #[tokio::test]
    async fn a_refused_connection_means_on() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let a = l.local_addr().unwrap();
        assert!(answers(a).await);
        drop(l);
        assert!(answers(a).await);
        assert!(!is_on(None).await);
        assert!(!is_on("8.8.8.8".parse().ok()).await);
    }

    #[test]
    fn mac_text() {
        let m = parse_mac("00-1A-2b-3C:4d:5E").unwrap();
        assert_eq!(format_mac(&m), "00-1A-2B-3C-4D-5E");
        assert_eq!(parse_mac(&format_mac(&m)), Some(m));
        for bad in ["", "00:00:00:00:00:00", "1:2:3:4:5:6", "00-1A-2B-3C-4D", "00-1A-2B-3C-4D-5E-6F", "zz-1A-2B-3C-4D-5E"] {
            assert_eq!(parse_mac(bad), None, "{bad}");
        }
    }
}
