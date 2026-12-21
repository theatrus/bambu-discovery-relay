//! Parsing and checking of Bambu Lab printer announcements.
//!
//! A printer broadcasts an SSDP-style `NOTIFY` to UDP port 2021 every few
//! seconds. The `Location` header carries the printer's own IPv4 address, and
//! that is what a slicer connects to; the packet's source address is not used.
//! Because of that, a relay must check that `Location` names the sender, or
//! any device on the listening network could point slicers at another host.

use std::fmt;
use std::net::Ipv4Addr;

/// The `NT` header value Bambu Lab printers announce.
pub const NT_PRINTER: &str = "urn:bambulab-com:device:3dprinter:1";

/// Largest packet the relay accepts. Real announcements are about 450 bytes.
pub const MAX_PACKET: usize = 2048;

/// What a valid announcement says about the printer, for logging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Announcement {
    pub serial: String,
    pub name: String,
    pub model: String,
    pub location: Ipv4Addr,
}

/// Why a packet was not relayed.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Reject {
    TooLarge(usize),
    NotText,
    NotNotify,
    NotBambuPrinter,
    NoLocation,
    BadLocation,
    LocationMismatch(Ipv4Addr),
}

impl fmt::Display for Reject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reject::TooLarge(n) => write!(f, "packet too large ({n} bytes)"),
            Reject::NotText => write!(f, "not ASCII text"),
            Reject::NotNotify => write!(f, "not an SSDP NOTIFY"),
            Reject::NotBambuPrinter => write!(f, "NT is not {NT_PRINTER}"),
            Reject::NoLocation => write!(f, "no Location header"),
            Reject::BadLocation => write!(f, "Location is not an IPv4 address"),
            Reject::LocationMismatch(loc) => {
                write!(f, "Location {loc} is not the sender's address")
            }
        }
    }
}

impl Reject {
    /// A short, stable label for each kind of rejection, used to log each
    /// kind once per source.
    pub fn kind(&self) -> &'static str {
        match self {
            Reject::TooLarge(_) => "too-large",
            Reject::NotText => "not-text",
            Reject::NotNotify => "not-notify",
            Reject::NotBambuPrinter => "not-bambu",
            Reject::NoLocation => "no-location",
            Reject::BadLocation => "bad-location",
            Reject::LocationMismatch(_) => "location-mismatch",
        }
    }
}

/// Check that `packet`, received from `source`, is a Bambu Lab printer
/// announcement for `source` itself.
pub fn check(packet: &[u8], source: Ipv4Addr) -> Result<Announcement, Reject> {
    if packet.len() > MAX_PACKET {
        return Err(Reject::TooLarge(packet.len()));
    }
    if !packet.is_ascii() {
        return Err(Reject::NotText);
    }
    // ASCII is always valid UTF-8.
    let text = std::str::from_utf8(packet).map_err(|_| Reject::NotText)?;

    let mut lines = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
    if lines.next().map(str::trim) != Some("NOTIFY * HTTP/1.1") {
        return Err(Reject::NotNotify);
    }

    let mut nt = None;
    let mut location = None;
    let mut serial = String::new();
    let mut name = String::new();
    let mut model = String::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "nt" => nt = Some(value),
            "location" => location = Some(value),
            "usn" => serial = value.to_string(),
            "devname.bambu.com" => name = value.to_string(),
            "devmodel.bambu.com" => model = value.to_string(),
            _ => {}
        }
    }

    if nt != Some(NT_PRINTER) {
        return Err(Reject::NotBambuPrinter);
    }
    let location: Ipv4Addr = location
        .ok_or(Reject::NoLocation)?
        .parse()
        .map_err(|_| Reject::BadLocation)?;
    if location != source {
        return Err(Reject::LocationMismatch(location));
    }
    Ok(Announcement {
        serial,
        name,
        model,
        location,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(location: &str) -> String {
        format!(
            "NOTIFY * HTTP/1.1\r\n\
             Host: 239.255.255.250:1990\r\n\
             Server: UPnP/1.0\r\n\
             Location: {location}\r\n\
             NT: urn:bambulab-com:device:3dprinter:1\r\n\
             NTS: ssdp:alive\r\n\
             USN: 00M00A000000001\r\n\
             Cache-Control: max-age=1800\r\n\
             DevModel.bambu.com: BL-P001\r\n\
             DevName.bambu.com: Workshop X1\r\n\
             DevConnect.bambu.com: lan\r\n\
             DevVersion.bambu.com: 01.09.00.00\r\n\r\n"
        )
    }

    const SRC: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 10);

    #[test]
    fn accepts_a_printer_announcing_itself() {
        let a = check(sample("192.0.2.10").as_bytes(), SRC).unwrap();
        assert_eq!(a.serial, "00M00A000000001");
        assert_eq!(a.name, "Workshop X1");
        assert_eq!(a.model, "BL-P001");
        assert_eq!(a.location, SRC);
    }

    #[test]
    fn accepts_bare_newlines_and_any_header_case() {
        let p = sample("192.0.2.10")
            .replace("\r\n", "\n")
            .replace("Location:", "LOCATION:");
        assert!(check(p.as_bytes(), SRC).is_ok());
    }

    #[test]
    fn rejects_a_location_that_is_not_the_sender() {
        assert_eq!(
            check(sample("192.0.2.99").as_bytes(), SRC),
            Err(Reject::LocationMismatch(Ipv4Addr::new(192, 0, 2, 99)))
        );
    }

    #[test]
    fn rejects_a_hostname_location() {
        assert_eq!(
            check(sample("printer.example").as_bytes(), SRC),
            Err(Reject::BadLocation)
        );
    }

    #[test]
    fn rejects_other_ssdp_devices() {
        let p = sample("192.0.2.10").replace(NT_PRINTER, "upnp:rootdevice");
        assert_eq!(check(p.as_bytes(), SRC), Err(Reject::NotBambuPrinter));
    }

    #[test]
    fn rejects_search_requests() {
        let p = sample("192.0.2.10").replace("NOTIFY * HTTP/1.1", "M-SEARCH * HTTP/1.1");
        assert_eq!(check(p.as_bytes(), SRC), Err(Reject::NotNotify));
    }

    #[test]
    fn rejects_missing_location() {
        let p = sample("192.0.2.10").replace("Location: 192.0.2.10\r\n", "");
        assert_eq!(check(p.as_bytes(), SRC), Err(Reject::NoLocation));
    }

    #[test]
    fn rejects_binary_and_oversized_packets() {
        assert_eq!(check(&[0xff, 0xfe, 0x00], SRC), Err(Reject::NotText));
        let big = vec![b'A'; MAX_PACKET + 1];
        assert_eq!(check(&big, SRC), Err(Reject::TooLarge(MAX_PACKET + 1)));
    }

    #[test]
    fn headers_after_the_blank_line_are_ignored() {
        let p = "NOTIFY * HTTP/1.1\r\nNT: urn:bambulab-com:device:3dprinter:1\r\n\r\nLocation: 192.0.2.10\r\n";
        assert_eq!(check(p.as_bytes(), SRC), Err(Reject::NoLocation));
    }
}
