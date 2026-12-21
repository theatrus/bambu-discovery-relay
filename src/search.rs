//! Search relay: copy a device search from a client network to devices on
//! another network, keeping the client's address as the source.
//!
//! Many devices are found by question and answer rather than by
//! announcement: the app sends a search to a broadcast or multicast address
//! and each device answers the sender directly. A copy sent from the relay's
//! own address would draw the answer to the relay, and some apps take the
//! device's address from where the answer came from, so a relay that
//! answered on the device's behalf would point them at the relay. Instead
//! the copy carries the client's address and port, and the device answers
//! the client itself, through the router.
//!
//! Sending with a source address that is not the host's own takes a raw
//! socket, so this part needs CAP_NET_RAW.

use std::net::{Ipv4Addr, SocketAddrV4};

/// The largest search payload relayed: a 1500-byte frame less the IPv4 and
/// UDP headers.
pub const MAX_PAYLOAD: usize = 1472;

const IPV4_HEADER: usize = 20;
const UDP_HEADER: usize = 8;
const TTL: u8 = 64;
const PROTO_UDP: u8 = 17;

/// A port to listen for searches on, and the multicast group the searches
/// go to, if they are not broadcasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchSpec {
    pub port: u16,
    pub group: Option<Ipv4Addr>,
}

impl SearchSpec {
    /// `PORT` or `PORT@GROUP`, for example `32108` or `25353@239.0.1.251`.
    pub fn parse(s: &str) -> Result<SearchSpec, String> {
        let (port, group) = match s.split_once('@') {
            Some((p, g)) => (p, Some(g)),
            None => (s, None),
        };
        let port = port
            .parse::<u16>()
            .ok()
            .filter(|p| *p != 0)
            .ok_or_else(|| format!("bad port in --search {s:?}"))?;
        let group = match group {
            None => None,
            Some(g) => {
                let g: Ipv4Addr = g
                    .parse()
                    .map_err(|_| format!("bad group address in --search {s:?}"))?;
                if !g.is_multicast() {
                    return Err(format!("{g} in --search {s:?} is not a multicast group"));
                }
                Some(g)
            }
        };
        Ok(SearchSpec { port, group })
    }
}

impl std::fmt::Display for SearchSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.group {
            Some(g) => write!(f, "{}@{g}", self.port),
            None => write!(f, "{}", self.port),
        }
    }
}

/// Whether a search from `src` may be relayed: a real unicast host, and not
/// one of the devices (which would have it echo searches to itself).
pub fn source_ok(src: Ipv4Addr, devices: &[Ipv4Addr]) -> bool {
    !(src.is_unspecified()
        || src.is_broadcast()
        || src.is_multicast()
        || src.is_loopback()
        || devices.contains(&src))
}

/// Build an IPv4 UDP datagram from `src` to `dst`, for a raw socket with
/// the IP header included. The kernel fills in the header checksum and the
/// packet ID; the UDP checksum is computed here.
pub fn udp_datagram(src: SocketAddrV4, dst: SocketAddrV4, payload: &[u8]) -> Vec<u8> {
    let udp_len = UDP_HEADER + payload.len();
    let total = IPV4_HEADER + udp_len;
    assert!(total <= usize::from(u16::MAX));
    let mut p = Vec::with_capacity(total);
    // IPv4 header: version 4, 5 words, no options, DSCP 0.
    p.extend_from_slice(&[0x45, 0]);
    p.extend_from_slice(&(total as u16).to_be_bytes());
    p.extend_from_slice(&[0, 0]); // ID: filled in by the kernel
    p.extend_from_slice(&[0x40, 0]); // don't fragment
    p.extend_from_slice(&[TTL, PROTO_UDP]);
    p.extend_from_slice(&[0, 0]); // header checksum: filled in by the kernel
    p.extend_from_slice(&src.ip().octets());
    p.extend_from_slice(&dst.ip().octets());
    // UDP header.
    p.extend_from_slice(&src.port().to_be_bytes());
    p.extend_from_slice(&dst.port().to_be_bytes());
    p.extend_from_slice(&(udp_len as u16).to_be_bytes());
    p.extend_from_slice(&[0, 0]);
    p.extend_from_slice(payload);
    let sum = udp_checksum(*src.ip(), *dst.ip(), &p[IPV4_HEADER..]);
    p[IPV4_HEADER + 6..IPV4_HEADER + 8].copy_from_slice(&sum.to_be_bytes());
    p
}

/// The UDP checksum over the IPv4 pseudo-header and `segment` (header,
/// with a zero checksum field, and payload).
fn udp_checksum(src: Ipv4Addr, dst: Ipv4Addr, segment: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut add = |bytes: &[u8]| {
        for pair in bytes.chunks(2) {
            let word = match *pair {
                [hi, lo] => u16::from_be_bytes([hi, lo]),
                [hi] => u16::from_be_bytes([hi, 0]),
                _ => 0,
            };
            sum += u32::from(word);
        }
    };
    add(&src.octets());
    add(&dst.octets());
    add(&[0, PROTO_UDP]);
    add(&(segment.len() as u16).to_be_bytes());
    add(segment);
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    match !(sum as u16) {
        // In UDP a zero checksum means "none"; all ones is sent instead.
        0 => 0xffff,
        c => c,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_specs() {
        assert_eq!(
            SearchSpec::parse("32108").unwrap(),
            SearchSpec {
                port: 32108,
                group: None
            }
        );
        let s = SearchSpec::parse("25353@239.0.1.251").unwrap();
        assert_eq!(s.group, Some(Ipv4Addr::new(239, 0, 1, 251)));
        assert_eq!(s.to_string(), "25353@239.0.1.251");
        assert!(SearchSpec::parse("0").is_err());
        assert!(SearchSpec::parse("70000").is_err());
        assert!(SearchSpec::parse("25353@192.0.2.1").is_err());
        assert!(SearchSpec::parse("25353@").is_err());
        assert!(SearchSpec::parse("x@239.0.1.251").is_err());
    }

    #[test]
    fn source_checks() {
        let devices = [Ipv4Addr::new(192, 0, 2, 10)];
        assert!(source_ok(Ipv4Addr::new(198, 51, 100, 5), &devices));
        assert!(!source_ok(Ipv4Addr::new(192, 0, 2, 10), &devices));
        assert!(!source_ok(Ipv4Addr::UNSPECIFIED, &devices));
        assert!(!source_ok(Ipv4Addr::BROADCAST, &devices));
        assert!(!source_ok(Ipv4Addr::new(224, 0, 0, 251), &devices));
        assert!(!source_ok(Ipv4Addr::LOCALHOST, &devices));
    }

    #[test]
    fn builds_a_datagram() {
        let src = SocketAddrV4::new(Ipv4Addr::new(192, 168, 0, 6), 41279);
        let dst = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 103), 32108);
        let p = udp_datagram(src, dst, &[0xf1, 0x30, 0, 0]);
        assert_eq!(p.len(), 32);
        assert_eq!(&p[..4], &[0x45, 0, 0, 32]);
        assert_eq!(p[8], 64);
        assert_eq!(p[9], 17);
        assert_eq!(&p[12..16], &[192, 168, 0, 6]);
        assert_eq!(&p[16..20], &[192, 168, 1, 103]);
        assert_eq!(&p[20..22], &41279u16.to_be_bytes());
        assert_eq!(&p[22..24], &32108u16.to_be_bytes());
        assert_eq!(&p[24..26], &12u16.to_be_bytes());
        assert_eq!(&p[28..], &[0xf1, 0x30, 0, 0]);
        // A correct checksum makes the sum over pseudo-header and segment
        // come to all ones.
        let mut seg = p[20..].to_vec();
        let stored = u16::from_be_bytes([seg[6], seg[7]]);
        seg[6] = 0;
        seg[7] = 0;
        assert_eq!(udp_checksum(*src.ip(), *dst.ip(), &seg), stored);
        assert_ne!(stored, 0);
    }

    #[test]
    fn checksum_matches_a_known_value() {
        // Odd-length payload, checked against a hand computation.
        let src = Ipv4Addr::new(10, 0, 0, 1);
        let dst = Ipv4Addr::new(10, 0, 0, 2);
        let seg = [0x30, 0x39, 0x00, 0x35, 0x00, 0x09, 0x00, 0x00, 0x61];
        // pseudo: 0a00+0001+0a00+0002+0011+0009 = 0x141d
        // segment: 3039+0035+0009+0000+6100 = 0x9177
        // sum 0xa594 -> complement 0x5a6b
        assert_eq!(udp_checksum(src, dst, &seg), 0x5a6b);
    }
}
