//! bambu-discovery-relay: copy Bambu Lab printer discovery broadcasts from
//! one network interface to others, so a slicer on one network finds
//! printers on another (an IoT VLAN, say).
//!
//! Only announcements that name their sender as the printer's address are
//! relayed, each source is rate limited, and nothing is relayed back the
//! other way.

mod announcement;
mod config;

use std::collections::{HashMap, HashSet};
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use socket2::{Domain, Protocol, Socket, Type};

use announcement::{MAX_PACKET, check};
use config::{Config, Parsed};

/// How often to check that the interfaces are still the ones the sockets
/// were bound to. A VLAN or bridge that is deleted and created again gets a
/// new index, and a socket bound to the old one hears nothing; exiting lets
/// the service manager start the relay again.
const INTERFACE_CHECK: Duration = Duration::from_secs(30);

/// Per-source rate limit: printers announce about once every five seconds.
const RATE_PER_SEC: f64 = 1.0;
const BURST: f64 = 5.0;

/// Bound on the per-source tables, so a flood of spoofed sources cannot grow
/// memory without limit.
const MAX_TRACKED: usize = 1024;

fn main() -> ExitCode {
    let config = match config::parse(std::env::args().skip(1)) {
        Ok(Parsed::Run(c)) => c,
        Ok(Parsed::Help) => {
            print!("{}", config::USAGE);
            return ExitCode::SUCCESS;
        }
        Ok(Parsed::Version) => {
            println!("bambu-discovery-relay {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("error: {e}\n\n{}", config::USAGE);
            return ExitCode::from(2);
        }
    };
    match run(&config) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn ifindex(name: &str) -> io::Result<u32> {
    let path = format!("/sys/class/net/{name}/ifindex");
    std::fs::read_to_string(&path)
        .map_err(|e| io::Error::new(e.kind(), format!("interface {name}: {e}")))?
        .trim()
        .parse()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, format!("bad {path}")))
}

fn listen_socket(iface: &str, port: u16) -> io::Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    s.bind_device(Some(iface.as_bytes()))
        .map_err(|e| io::Error::new(e.kind(), format!("bind to {iface}: {e}")))?;
    s.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port).into())
        .map_err(|e| io::Error::new(e.kind(), format!("listen on {iface} port {port}: {e}")))?;
    let s: UdpSocket = s.into();
    s.set_read_timeout(Some(INTERFACE_CHECK))?;
    Ok(s)
}

fn forward_socket(iface: &str) -> io::Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_broadcast(true)?;
    s.bind_device(Some(iface.as_bytes()))
        .map_err(|e| io::Error::new(e.kind(), format!("bind to {iface}: {e}")))?;
    // An ephemeral source port: slicers only care about the destination port.
    s.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0).into())?;
    Ok(s.into())
}

struct RateLimiter {
    buckets: HashMap<Ipv4Addr, (f64, Instant)>,
}

impl RateLimiter {
    fn new() -> Self {
        RateLimiter {
            buckets: HashMap::new(),
        }
    }

    fn allow(&mut self, ip: Ipv4Addr, now: Instant) -> bool {
        if self.buckets.len() >= MAX_TRACKED && !self.buckets.contains_key(&ip) {
            self.buckets.clear();
        }
        let (tokens, last) = self.buckets.entry(ip).or_insert((BURST, now));
        let refill = now.saturating_duration_since(*last).as_secs_f64() * RATE_PER_SEC;
        *tokens = (*tokens + refill).min(BURST);
        *last = now;
        if *tokens >= 1.0 {
            *tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

struct Forward {
    iface: String,
    socket: UdpSocket,
    last_error_log: Option<Instant>,
}

fn run(config: &Config) -> io::Result<()> {
    let mut watched: Vec<(String, u32)> = Vec::new();
    for iface in std::iter::once(&config.listen).chain(&config.forward) {
        watched.push((iface.clone(), ifindex(iface)?));
    }

    let rx = listen_socket(&config.listen, config.port)?;
    let mut forwards = config
        .forward
        .iter()
        .map(|iface| {
            Ok(Forward {
                iface: iface.clone(),
                socket: forward_socket(iface)?,
                last_error_log: None,
            })
        })
        .collect::<io::Result<Vec<_>>>()?;
    let destination = SocketAddrV4::new(Ipv4Addr::BROADCAST, config.port);

    let allow = if config.allow.is_empty() {
        "any source".to_string()
    } else {
        config
            .allow
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    };
    eprintln!(
        "relaying Bambu printer discovery on UDP {} from {} to {} (allowed: {allow})",
        config.port,
        config.listen,
        config.forward.join(", ")
    );

    let mut buf = vec![0u8; MAX_PACKET + 1];
    let mut limiter = RateLimiter::new();
    // serial -> (address, name) last logged, so a printer is logged when it
    // first appears and when it moves or is renamed, not every few seconds.
    let mut seen: HashMap<String, (Ipv4Addr, String)> = HashMap::new();
    // (source, kind) of rejections already logged.
    let mut rejected: HashSet<(Ipv4Addr, &'static str)> = HashSet::new();
    let mut last_check = Instant::now();

    loop {
        match rx.recv_from(&mut buf) {
            Ok((n, SocketAddr::V4(from))) => {
                let now = Instant::now();
                let src = *from.ip();
                let packet = &buf[..n];

                if !config.allows(src) {
                    if config.verbose || note(&mut rejected, src, "not-allowed") {
                        eprintln!("dropped from {src}: source not in --allow");
                    }
                } else if !limiter.allow(src, now) {
                    if config.verbose || note(&mut rejected, src, "rate") {
                        eprintln!("dropped from {src}: over the rate limit");
                    }
                } else {
                    match check(packet, src) {
                        Err(reason) => {
                            if config.verbose || note(&mut rejected, src, reason.kind()) {
                                eprintln!("dropped from {src}: {reason}");
                            }
                        }
                        Ok(a) => {
                            let current = (a.location, a.name.clone());
                            if seen.get(&a.serial) != Some(&current) {
                                if seen.len() >= MAX_TRACKED {
                                    seen.clear();
                                }
                                eprintln!(
                                    "printer {} {:?} ({}) at {}",
                                    a.serial.escape_debug(),
                                    a.name,
                                    a.model.escape_debug(),
                                    a.location
                                );
                                seen.insert(a.serial.clone(), current);
                            }
                            for f in &mut forwards {
                                match f.socket.send_to(packet, destination) {
                                    Ok(_) => {
                                        if config.verbose {
                                            eprintln!(
                                                "relayed {n} bytes from {src} to {}",
                                                f.iface
                                            );
                                        }
                                    }
                                    Err(e) => {
                                        let quiet = f.last_error_log.is_some_and(|t| {
                                            now.saturating_duration_since(t)
                                                < Duration::from_secs(60)
                                        });
                                        if !quiet {
                                            eprintln!("send on {} failed: {e}", f.iface);
                                            f.last_error_log = Some(now);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Ok(_) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(io::Error::new(e.kind(), format!("receive: {e}"))),
        }

        if last_check.elapsed() >= INTERFACE_CHECK {
            last_check = Instant::now();
            for (iface, index) in &watched {
                let now_index = ifindex(iface)?;
                if now_index != *index {
                    return Err(io::Error::other(format!(
                        "interface {iface} was replaced (index {index} -> {now_index}); \
                         exiting so the service manager restarts the relay"
                    )));
                }
            }
            if rejected.len() >= MAX_TRACKED {
                rejected.clear();
            }
        }
    }
}

/// Record a rejection; true if it is the first of its kind from `src`.
fn note(seen: &mut HashSet<(Ipv4Addr, &'static str)>, src: Ipv4Addr, kind: &'static str) -> bool {
    seen.insert((src, kind))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limiter_allows_a_burst_then_one_a_second() {
        let mut r = RateLimiter::new();
        let ip = Ipv4Addr::new(192, 0, 2, 1);
        let t0 = Instant::now();
        for _ in 0..5 {
            assert!(r.allow(ip, t0));
        }
        assert!(!r.allow(ip, t0));
        assert!(r.allow(ip, t0 + Duration::from_millis(1100)));
        assert!(!r.allow(ip, t0 + Duration::from_millis(1200)));
        // Another source has its own bucket.
        assert!(r.allow(Ipv4Addr::new(192, 0, 2, 2), t0));
    }

    #[test]
    fn rate_limiter_table_is_bounded() {
        let mut r = RateLimiter::new();
        let t0 = Instant::now();
        for i in 0..(MAX_TRACKED as u32 + 10) {
            r.allow(Ipv4Addr::from(0x0a00_0000 + i), t0);
        }
        assert!(r.buckets.len() <= MAX_TRACKED);
    }
}
