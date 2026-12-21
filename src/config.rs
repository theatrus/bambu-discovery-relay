//! Command-line options.

use std::net::Ipv4Addr;

use crate::search::SearchSpec;

pub const DEFAULT_PORT: u16 = 2021;

pub const USAGE: &str = "\
Relay Bambu Lab printer discovery broadcasts from one network to others.

Usage: bambu-discovery-relay --listen <IFACE> --forward <IFACE> [options]

Options:
  --listen <IFACE>    Interface the printers are on (required)
  --forward <IFACE>   Interface to rebroadcast on; repeat for more than one
                      (at least one required)
  --allow <CIDR>      Only relay announcements from these IPv4 sources; repeat
                      for more than one (default: any source)
  --port <PORT>       Discovery port (default: 2021)
  --verbose           Log every packet relayed or dropped
  -h, --help          Show this help
  -V, --version       Show the version

Search relay (needs CAP_NET_RAW):
  --search <PORT>[@<GROUP>]
                      Copy searches sent to UDP PORT on a --forward interface
                      (as broadcasts, or to multicast GROUP) to each --device,
                      keeping the sender's address so the device answers it
                      directly; repeat for more than one
  --device <IPv4>     A device on the --listen network to copy searches to;
                      repeat for more than one (required with --search)
";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    net: u32,
    mask: u32,
    prefix: u8,
}

impl Cidr {
    pub fn parse(s: &str) -> Result<Cidr, String> {
        let (addr, prefix) = match s.split_once('/') {
            Some((a, p)) => (
                a,
                p.parse::<u8>()
                    .map_err(|_| format!("bad prefix length in {s:?}"))?,
            ),
            None => (s, 32),
        };
        if prefix > 32 {
            return Err(format!("prefix length over 32 in {s:?}"));
        }
        let addr: Ipv4Addr = addr
            .parse()
            .map_err(|_| format!("bad IPv4 address in {s:?}"))?;
        let mask = if prefix == 0 {
            0
        } else {
            u32::MAX << (32 - prefix)
        };
        Ok(Cidr {
            net: u32::from(addr) & mask,
            mask,
            prefix,
        })
    }

    pub fn contains(&self, ip: Ipv4Addr) -> bool {
        u32::from(ip) & self.mask == self.net
    }
}

impl std::fmt::Display for Cidr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", Ipv4Addr::from(self.net), self.prefix)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub listen: String,
    pub forward: Vec<String>,
    pub allow: Vec<Cidr>,
    pub port: u16,
    pub verbose: bool,
    pub searches: Vec<SearchSpec>,
    pub devices: Vec<Ipv4Addr>,
}

impl Config {
    pub fn allows(&self, ip: Ipv4Addr) -> bool {
        self.allow.is_empty() || self.allow.iter().any(|c| c.contains(ip))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Parsed {
    Run(Config),
    Help,
    Version,
}

fn interface(name: String) -> Result<String, String> {
    // IFNAMSIZ is 16 including the terminating NUL.
    if name.is_empty() || name.len() > 15 || name.contains('/') || name.contains('\0') {
        return Err(format!("bad interface name {name:?}"));
    }
    Ok(name)
}

pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Parsed, String> {
    let mut listen = None;
    let mut forward = Vec::new();
    let mut allow = Vec::new();
    let mut port = DEFAULT_PORT;
    let mut verbose = false;
    let mut searches = Vec::new();
    let mut devices = Vec::new();

    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (arg, None),
        };
        let mut value = |name: &str| {
            inline
                .clone()
                .or_else(|| args.next())
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match flag.as_str() {
            "--listen" => listen = Some(interface(value("--listen")?)?),
            "--forward" => forward.push(interface(value("--forward")?)?),
            "--allow" => allow.push(Cidr::parse(&value("--allow")?)?),
            "--port" => {
                port = value("--port")?
                    .parse()
                    .ok()
                    .filter(|p| *p != 0)
                    .ok_or("--port must be 1-65535")?
            }
            "--verbose" => verbose = true,
            "--search" => searches.push(SearchSpec::parse(&value("--search")?)?),
            "--device" => {
                let v = value("--device")?;
                let ip: Ipv4Addr = v
                    .parse()
                    .map_err(|_| format!("bad IPv4 address in --device {v:?}"))?;
                if ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() || ip.is_loopback()
                {
                    return Err(format!("--device {ip} is not a unicast address"));
                }
                devices.push(ip);
            }
            "-h" | "--help" => return Ok(Parsed::Help),
            "-V" | "--version" => return Ok(Parsed::Version),
            other => return Err(format!("unknown option {other:?}")),
        }
    }

    let listen = listen.ok_or("--listen is required")?;
    if forward.is_empty() {
        return Err("at least one --forward is required".into());
    }
    if forward.contains(&listen) {
        return Err(format!(
            "{listen} is both --listen and --forward; that would loop"
        ));
    }
    forward.sort();
    forward.dedup();
    if searches.is_empty() != devices.is_empty() {
        return Err("--search and --device go together".into());
    }
    devices.sort();
    devices.dedup();
    let mut ports: Vec<u16> = searches.iter().map(|s: &SearchSpec| s.port).collect();
    ports.sort();
    if ports.windows(2).any(|w| w[0] == w[1]) {
        return Err("each --search needs its own port".into());
    }
    Ok(Parsed::Run(Config {
        listen,
        forward,
        allow,
        port,
        verbose,
        searches,
        devices,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn parses_a_full_command_line() {
        let Parsed::Run(c) = parse(args(
            "--listen iot0 --forward lan0 --forward=wifi0 --allow 192.0.2.0/24 --allow 198.51.100.7 --port 2021 --verbose",
        ))
        .unwrap() else {
            panic!("expected Run");
        };
        assert_eq!(c.listen, "iot0");
        assert_eq!(c.forward, vec!["lan0", "wifi0"]);
        assert_eq!(c.allow.len(), 2);
        assert!(c.verbose);
        assert!(c.allows(Ipv4Addr::new(192, 0, 2, 200)));
        assert!(c.allows(Ipv4Addr::new(198, 51, 100, 7)));
        assert!(!c.allows(Ipv4Addr::new(198, 51, 100, 8)));
    }

    #[test]
    fn no_allow_means_any_source() {
        let Parsed::Run(c) = parse(args("--listen iot0 --forward lan0")).unwrap() else {
            panic!("expected Run");
        };
        assert!(c.allows(Ipv4Addr::new(203, 0, 113, 1)));
        assert_eq!(c.port, DEFAULT_PORT);
    }

    #[test]
    fn refuses_loops_and_missing_options() {
        assert!(parse(args("--listen iot0 --forward iot0")).is_err());
        assert!(parse(args("--listen iot0")).is_err());
        assert!(parse(args("--forward lan0")).is_err());
        assert!(parse(args("--listen")).is_err());
        assert!(parse(args("--listen iot0 --forward lan0 --port 0")).is_err());
        assert!(parse(args("--listen iot0 --forward lan0 --bogus")).is_err());
        assert!(parse(args("--listen a/b --forward lan0")).is_err());
        assert!(parse(args("--listen abcdefghijklmnop --forward lan0")).is_err());
    }

    #[test]
    fn parses_searches() {
        let Parsed::Run(c) = parse(args(
            "--listen iot0 --forward lan0 --search 32108 --search=25353@239.0.1.251 \
             --device 192.0.2.20 --device 192.0.2.10 --device 192.0.2.20",
        ))
        .unwrap() else {
            panic!("expected Run");
        };
        assert_eq!(c.searches.len(), 2);
        assert_eq!(
            c.devices,
            vec![Ipv4Addr::new(192, 0, 2, 10), Ipv4Addr::new(192, 0, 2, 20)]
        );
        let Parsed::Run(c) = parse(args("--listen iot0 --forward lan0")).unwrap() else {
            panic!("expected Run");
        };
        assert!(c.searches.is_empty());
    }

    #[test]
    fn refuses_bad_searches() {
        let base = "--listen iot0 --forward lan0";
        for extra in [
            "--search 32108",
            "--device 192.0.2.10",
            "--search 32108 --search 32108@239.0.1.1 --device 192.0.2.10",
            "--search 32108 --device 255.255.255.255",
            "--search 32108 --device 239.0.1.251",
            "--search 32108 --device 192.0.2",
        ] {
            assert!(parse(args(&format!("{base} {extra}"))).is_err(), "{extra}");
        }
    }

    #[test]
    fn help_and_version() {
        assert_eq!(parse(args("--help")).unwrap(), Parsed::Help);
        assert_eq!(parse(args("-V")).unwrap(), Parsed::Version);
    }

    #[test]
    fn cidr_parsing() {
        let c = Cidr::parse("192.0.2.77/26").unwrap();
        assert_eq!(c.to_string(), "192.0.2.64/26");
        assert!(c.contains(Ipv4Addr::new(192, 0, 2, 127)));
        assert!(!c.contains(Ipv4Addr::new(192, 0, 2, 128)));
        assert!(
            Cidr::parse("0.0.0.0/0")
                .unwrap()
                .contains(Ipv4Addr::BROADCAST)
        );
        assert!(Cidr::parse("192.0.2.1/33").is_err());
        assert!(Cidr::parse("192.0.2/24").is_err());
        assert!(Cidr::parse("192.0.2.1/x").is_err());
    }
}
