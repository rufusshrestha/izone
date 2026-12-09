// izone/src/discover.rs
//
// Find devices on the local network.
// - iZone controllers: broadcast "IASD" to UDP port 12107 and collect the replies, e.g.
//   "ASPort_12107,Mac_000000001,IP_192.168.1.50,iZoneV2,iLight,...". Only the IP is used.
//   If nothing answers, "IASD" is sent to each address of the local /24 network instead: a
//   firewall that blocks incoming connections (e.g. macOS "Block all incoming connections")
//   drops replies to a broadcast, because they come from an address that wasn't contacted,
//   but lets through a reply from the address that was asked.
// - Fronius inverters have no broadcast discovery, so each address of the local /24 network is
//   asked for the Solar API version (GET /solar_api/GetAPIVersion.cgi -> {"APIVersion": 1,
//   "BaseURL": "/solar_api/v1/"}), in parallel with short timeouts (a couple of seconds).

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream, UdpSocket};
use std::time::{Duration, Instant};

const DISCOVERY_PORT: u16 = 12107;
/// How long to keep collecting after the first reply (more than one controller is rare).
const AFTER_FIRST: Duration = Duration::from_millis(300);

/// A controller that answered.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub ip: Ipv4Addr,
    /// It says it speaks the V2 API this program uses.
    pub v2: bool,
}

impl Found {
    pub fn url(&self) -> String {
        format!("http://{}", self.ip)
    }
}

/// Parse one reply. None if it isn't an iZone discovery reply.
pub fn parse(reply: &str) -> Option<Found> {
    let parts: Vec<&str> = reply.trim().split(',').collect();
    if !parts.first()?.starts_with("ASPort_") {
        return None;
    }
    let ip = parts.iter().find_map(|p| p.strip_prefix("IP_"))?.parse().ok()?;
    Some(Found { ip, v2: parts.iter().any(|p| *p == "iZoneV2") })
}

/// Broadcast and collect replies for up to `wait` (returns soon after the first reply). If no
/// controller answers the broadcast, ask each address of the local network directly.
pub fn discover(wait: Duration) -> Result<Vec<Found>, String> {
    let sock = open_socket()?;
    let mut found: Vec<Found> = Vec::new();
    let broadcast = sock
        .set_broadcast(true)
        .and_then(|_| sock.send_to(b"IASD", (Ipv4Addr::BROADCAST, DISCOVERY_PORT)))
        .map_err(|e| format!("can't send the discovery broadcast: {}", e));
    // A failed broadcast (sending or receiving) isn't final: the fallback below may still find
    // the controller. The error is reported only if that finds nothing too.
    let broadcast = broadcast.and_then(|_| collect(&sock, wait, &mut found));
    if found.is_empty() {
        if let Some(base) = local_ipv4().filter(|ip| scannable(*ip)) {
            // A fresh socket: once a firewall has dropped a reply to the broadcast, it keeps
            // dropping replies to that socket (seen on macOS with incoming connections blocked).
            let sock = open_socket()?;
            let [a, b, c, _] = base.octets();
            let hosts: Vec<Ipv4Addr> = (1..=254u8).map(|d| Ipv4Addr::new(a, b, c, d)).filter(|ip| *ip != base).collect();
            // Up to two passes: the second (only if the first found nothing) covers the
            // occasional packet a busy network or firewall loses.
            for _ in 0..2 {
                send_to_each(&sock, &hosts, DISCOVERY_PORT)?;
                collect(&sock, wait, &mut found)?;
                if !found.is_empty() {
                    break;
                }
            }
        }
        if found.is_empty() {
            broadcast?;
        }
    }
    // Controllers that speak the V2 API first.
    found.sort_by_key(|f| !f.v2);
    Ok(found)
}

/// Send timeout: on macOS a send to an address with no device can block indefinitely while the
/// address is looked up, so sends must give up rather than hang the search.
const SEND_TIMEOUT: Duration = Duration::from_millis(200);
/// Time limit for sending "IASD" to every address of the network.
const SWEEP_BUDGET: Duration = Duration::from_secs(3);
/// Gap between sends. Each send to an unknown address makes the computer look it up on the
/// network, and macOS limits how fast it does that: a burst of ~250 sends can lose the
/// controller's packet. 1 ms apart is ~¼ s for the whole network.
const SWEEP_GAP: Duration = Duration::from_millis(1);

/// Send "IASD" to each address, SWEEP_GAP apart. Non-blocking: when the send buffer is full,
/// wait briefly and retry that address instead of dropping it or blocking indefinitely.
/// Gives up after SWEEP_BUDGET.
fn send_to_each(sock: &UdpSocket, hosts: &[Ipv4Addr], port: u16) -> Result<(), String> {
    sock.set_nonblocking(true).map_err(|e| format!("can't set up the network socket: {}", e))?;
    let deadline = Instant::now() + SWEEP_BUDGET;
    'hosts: for ip in hosts {
        loop {
            match sock.send_to(b"IASD", (*ip, port)) {
                Ok(_) => break,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        break 'hosts;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                // e.g. "host is down" for an address with no device: skip it.
                Err(_) => break,
            }
        }
        std::thread::sleep(SWEEP_GAP);
    }
    sock.set_nonblocking(false).map_err(|e| format!("can't set up the network socket: {}", e))?;
    Ok(())
}

fn open_socket() -> Result<UdpSocket, String> {
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).map_err(|e| format!("can't open a network socket: {}", e))?;
    sock.set_write_timeout(Some(SEND_TIMEOUT)).map_err(|e| format!("can't set up the network socket: {}", e))?;
    Ok(sock)
}

/// Collect discovery replies for up to `wait`, stopping soon after the first one.
fn collect(sock: &UdpSocket, wait: Duration, found: &mut Vec<Found>) -> Result<(), String> {
    let mut deadline = Instant::now() + wait;
    let mut buf = [0u8; 1024];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        sock.set_read_timeout(Some(left)).ok();
        match sock.recv_from(&mut buf) {
            Ok((n, _)) => {
                if let Some(f) = parse(&String::from_utf8_lossy(&buf[..n])) {
                    if !found.iter().any(|x| x.ip == f.ip) {
                        if found.is_empty() {
                            deadline = deadline.min(Instant::now() + AFTER_FIRST);
                        }
                        found.push(f);
                    }
                }
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => break,
            // Windows reports "port unreachable" from probed addresses as a reset; keep listening.
            Err(e) if matches!(e.kind(), std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionRefused) => continue,
            Err(e) => return Err(format!("discovery failed: {}", e)),
        }
    }
    Ok(())
}

// ----------------------------------------------------------------------------
// Fronius inverters
// ----------------------------------------------------------------------------

const PROBE_CONNECT: Duration = Duration::from_millis(400);
const PROBE_READ: Duration = Duration::from_millis(1500);
const PROBES_AT_ONCE: usize = 64;

/// This computer's address on the local network (no traffic is sent: connecting a UDP socket
/// only picks the route).
pub fn local_ipv4() -> Option<Ipv4Addr> {
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    s.connect((Ipv4Addr::new(1, 1, 1, 1), 53)).ok()?;
    match s.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

/// Only private home-network addresses are scanned.
fn scannable(ip: Ipv4Addr) -> bool {
    ip.is_private() && !ip.is_loopback()
}

/// Does this body look like Fronius Solar API v1's version reply?
pub fn is_fronius_version(body: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body.trim())
        .ok()
        .map_or(false, |v| v["APIVersion"].as_u64() == Some(1) && v["BaseURL"].as_str().map_or(false, |b| b.contains("solar_api")))
}

fn probe_fronius(ip: Ipv4Addr) -> bool {
    let Ok(mut s) = TcpStream::connect_timeout(&SocketAddrV4::new(ip, 80).into(), PROBE_CONNECT) else { return false };
    s.set_read_timeout(Some(PROBE_READ)).ok();
    s.set_write_timeout(Some(PROBE_READ)).ok();
    let req = format!("GET /solar_api/GetAPIVersion.cgi HTTP/1.0\r\nHost: {}\r\nUser-Agent: izone\r\nConnection: close\r\n\r\n", ip);
    if s.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = Vec::new();
    let _ = s.take(16 * 1024).read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf);
    let ok_status = text.lines().next().map_or(false, |l| l.contains(" 200"));
    ok_status && text.split_once("\r\n\r\n").map_or(false, |(_, body)| is_fronius_version(body))
}

/// Look for Fronius inverters on the /24 network of `near` (e.g. the iZone controller's address),
/// or of this computer. Returns addresses, lowest first.
pub fn find_fronius(near: Option<Ipv4Addr>) -> Result<Vec<Ipv4Addr>, String> {
    let base = near.filter(|ip| scannable(*ip)).or_else(|| local_ipv4().filter(|ip| scannable(*ip))).ok_or("couldn't work out the local network to search")?;
    let [a, b, c, _] = base.octets();
    let hosts: Vec<Ipv4Addr> = (1..=254u8).map(|d| Ipv4Addr::new(a, b, c, d)).collect();
    let mut found = Vec::new();
    for chunk in hosts.chunks(PROBES_AT_ONCE) {
        let hits: Vec<Ipv4Addr> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk.iter().map(|&ip| scope.spawn(move || probe_fronius(ip).then_some(ip))).collect();
            handles.into_iter().filter_map(|h| h.join().ok().flatten()).collect()
        });
        found.extend(hits);
    }
    found.sort();
    Ok(found)
}

/// `izone discover [--env]`. Exits 1 if nothing was found.
pub fn cli(env: bool) {
    use colored::Colorize;
    let izone = discover(Duration::from_secs(2)).unwrap_or_else(|e| {
        eprintln!("{}", format!("iZone search failed: {}", e).yellow());
        Vec::new()
    });
    if !env {
        eprintln!("Looking for a Fronius inverter on the network (a few seconds)…");
    }
    let near = izone.first().map(|f| f.ip);
    let solar = find_fronius(near).unwrap_or_else(|e| {
        eprintln!("{}", format!("Inverter search failed: {}", e).yellow());
        Vec::new()
    });
    if env {
        if let Some(f) = izone.first() {
            println!("IZONE_IP={}", f.url());
        }
        if let Some(ip) = solar.first() {
            println!("IZONE_SOLAR_IP={}", ip);
        }
    } else {
        match izone.as_slice() {
            [] => println!("iZone controller:  {}", "none found".dimmed()),
            list => {
                for f in list {
                    println!("iZone controller:  {}{}", f.url().green(), if f.v2 { "" } else { " (older API)" });
                }
            }
        }
        match solar.as_slice() {
            [] => println!("Fronius inverter:  {}", "none found (is its Solar API turned on?)".dimmed()),
            list => {
                for ip in list {
                    println!("Fronius inverter:  {}", ip.to_string().green());
                }
            }
        }
    }
    if izone.is_empty() && solar.is_empty() {
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies() {
        let f = parse("ASPort_12107,Mac_000000001,IP_192.168.1.50,iZoneV2,iLight,iDrate,iPower").unwrap();
        assert_eq!(f.ip, Ipv4Addr::new(192, 168, 1, 50));
        assert!(f.v2);
        assert_eq!(f.url(), "http://192.168.1.50");
        assert!(!parse("ASPort_12107,Mac_1,IP_10.0.0.5,iZone").unwrap().v2);
        assert_eq!(parse("IASD"), None, "our own broadcast");
        assert_eq!(parse("ASPort_12107,Mac_1,IP_not-an-ip"), None);
        assert_eq!(parse("hello,IP_10.0.0.5"), None);
    }

    /// A fake controller on this machine: answers each "IASD" with a discovery reply.
    fn fake_controller(reply: &'static str) -> u16 {
        let listener = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut buf = [0u8; 64];
            while let Ok((n, from)) = listener.recv_from(&mut buf) {
                if &buf[..n] == b"IASD" {
                    let _ = listener.send_to(reply.as_bytes(), from);
                }
            }
        });
        port
    }

    #[test]
    fn sweep_finds_a_controller_that_answers_directly() {
        let port = fake_controller("ASPort_12107,Mac_000000001,IP_192.168.1.50,iZoneV2,iLight");
        let sock = open_socket().unwrap();
        // Addresses with no device around the one that answers must not stop the sweep.
        let hosts = [Ipv4Addr::new(127, 0, 0, 2), Ipv4Addr::LOCALHOST, Ipv4Addr::new(127, 0, 0, 3)];
        send_to_each(&sock, &hosts, port).unwrap();
        let mut found = Vec::new();
        collect(&sock, Duration::from_secs(2), &mut found).unwrap();
        assert_eq!(found, vec![Found { ip: Ipv4Addr::new(192, 168, 1, 50), v2: true }]);
    }

    #[test]
    fn collect_ignores_other_traffic_and_times_out() {
        let port = fake_controller("not a discovery reply");
        let sock = open_socket().unwrap();
        send_to_each(&sock, &[Ipv4Addr::LOCALHOST], port).unwrap();
        let mut found = Vec::new();
        let started = Instant::now();
        collect(&sock, Duration::from_millis(500), &mut found).unwrap();
        assert!(found.is_empty());
        assert!(started.elapsed() < Duration::from_secs(2), "must give up after the wait");
    }

    #[test]
    fn sweep_has_a_time_limit() {
        // Sending to every address of a /24 network must finish well within its budget + gaps.
        let sock = open_socket().unwrap();
        let hosts: Vec<Ipv4Addr> = (1..=254u8).map(|d| Ipv4Addr::new(127, 0, 1, d)).collect();
        let started = Instant::now();
        send_to_each(&sock, &hosts, 9).unwrap();
        assert!(started.elapsed() < SWEEP_BUDGET + Duration::from_secs(1));
    }

    #[test]
    fn fronius_version_replies() {
        assert!(is_fronius_version(r#"{"APIVersion": 1, "BaseURL": "/solar_api/v1/", "CompatibilityRange": "1.5-9"}"#));
        assert!(!is_fronius_version(r#"{"APIVersion": 2, "BaseURL": "/solar_api/v2/"}"#));
        assert!(!is_fronius_version(r#"{"status": "ok"}"#));
        assert!(!is_fronius_version("<html>router login</html>"));
        assert!(scannable(Ipv4Addr::new(192, 168, 1, 1)) && scannable(Ipv4Addr::new(10, 0, 0, 1)));
        assert!(!scannable(Ipv4Addr::new(8, 8, 8, 8)) && !scannable(Ipv4Addr::new(127, 0, 0, 1)));
    }
}
