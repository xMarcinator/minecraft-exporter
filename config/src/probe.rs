//! Talking to a Minecraft (Java Edition) server: the Server List Ping (TCP),
//! the optional Query protocol (UDP) and the `_minecraft._tcp` SRV lookup the
//! game client does for a bare domain. Used by the exporter on every scrape and
//! by the editor's "Test connection".

use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};
use std::{fs, process};

use crate::{Server, DEFAULT_PORT};

const MAX_PACKET: usize = 4 * 1024 * 1024;

/// What a server said about itself.
#[derive(Debug, Default, Clone)]
pub struct Status {
    pub online: i64,
    pub max: i64,
    pub version: String,
    pub protocol: i64,
    pub players: Vec<String>,
    pub latency: Duration,
}

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

// ---------- Server List Ping (TCP) ----------

pub fn write_varint(buf: &mut Vec<u8>, value: i32) {
    let mut v = value as u32;
    loop {
        if v & !0x7f == 0 {
            buf.push(v as u8);
            return;
        }
        buf.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
}

pub fn read_varint(r: &mut impl Read) -> io::Result<i32> {
    let mut result = 0u32;
    for i in 0..5 {
        let mut b = [0u8];
        r.read_exact(&mut b)?;
        result |= ((b[0] & 0x7f) as u32) << (7 * i);
        if b[0] & 0x80 == 0 {
            return Ok(result as i32);
        }
    }
    Err(bad("varint too long"))
}

pub fn send_packet(w: &mut impl Write, body: &[u8]) -> io::Result<()> {
    let mut out = Vec::with_capacity(body.len() + 5);
    write_varint(&mut out, body.len() as i32);
    out.extend_from_slice(body);
    w.write_all(&out)
}

pub fn read_packet(r: &mut impl Read) -> io::Result<Vec<u8>> {
    let len = read_varint(r)? as usize;
    if len > MAX_PACKET {
        return Err(bad("packet too large"));
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    Ok(body)
}

fn resolve(host: &str, port: u16) -> io::Result<SocketAddr> {
    (host, port).to_socket_addrs()?.next().ok_or_else(|| bad("host did not resolve"))
}

pub fn ping(host: &str, port: u16, timeout: Duration) -> io::Result<Status> {
    let addr = resolve(host, port)?;
    let mut s = TcpStream::connect_timeout(&addr, timeout)?;
    s.set_read_timeout(Some(timeout))?;
    s.set_write_timeout(Some(timeout))?;
    s.set_nodelay(true)?;

    // Handshake (next state = status), then status request.
    let mut hs = vec![0x00];
    write_varint(&mut hs, -1);
    write_varint(&mut hs, host.len() as i32);
    hs.extend_from_slice(host.as_bytes());
    hs.extend_from_slice(&port.to_be_bytes());
    write_varint(&mut hs, 1);
    send_packet(&mut s, &hs)?;
    let start = Instant::now();
    send_packet(&mut s, &[0x00])?;

    let body = read_packet(&mut s)?;
    let mut latency = start.elapsed();
    let mut cur = &body[..];
    if read_varint(&mut cur)? != 0 {
        return Err(bad("unexpected packet id"));
    }
    let len = read_varint(&mut cur)? as usize;
    let json: serde_json::Value = serde_json::from_slice(cur.get(..len).ok_or_else(|| bad("short status"))?)
        .map_err(|e| bad(e.to_string()))?;

    // Ping/pong gives a cleaner latency figure; keep the status timing if the server skips it.
    let mut ping = vec![0x01];
    ping.extend_from_slice(&0x4d43u64.to_be_bytes());
    let t = Instant::now();
    if send_packet(&mut s, &ping).is_ok() && read_packet(&mut s).is_ok() {
        latency = t.elapsed();
    }

    let players = &json["players"];
    Ok(Status {
        online: players["online"].as_i64().unwrap_or(0),
        max: players["max"].as_i64().unwrap_or(0),
        version: json["version"]["name"].as_str().unwrap_or("").to_string(),
        protocol: json["version"]["protocol"].as_i64().unwrap_or(0),
        players: players["sample"]
            .as_array()
            .map(|a| a.iter().filter_map(|p| p["name"].as_str().map(String::from)).collect())
            .unwrap_or_default(),
        latency,
    })
}

// ---------- Query (UDP, needs enable-query=true) ----------

fn cstr<'a>(cur: &mut &'a [u8]) -> io::Result<&'a [u8]> {
    let end = cur.iter().position(|&b| b == 0).ok_or_else(|| bad("unterminated string"))?;
    let (s, rest) = cur.split_at(end);
    *cur = &rest[1..];
    Ok(s)
}

fn skip(cur: &mut &[u8], n: usize) -> io::Result<()> {
    *cur = cur.get(n..).ok_or_else(|| bad("short reply"))?;
    Ok(())
}

fn udp_to(addr: SocketAddr, timeout: Duration) -> io::Result<UdpSocket> {
    let sock = UdpSocket::bind(if addr.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })?;
    sock.set_read_timeout(Some(timeout))?;
    sock.connect(addr)?;
    Ok(sock)
}

/// Full player list via the Query protocol.
pub fn query_players(host: &str, port: u16, timeout: Duration) -> io::Result<Vec<String>> {
    let sock = udp_to(resolve(host, port)?, timeout)?;
    const SID: [u8; 4] = [0x01, 0x02, 0x03, 0x04];
    let mut buf = vec![0u8; 65535];

    let mut req = vec![0xfe, 0xfd, 0x09];
    req.extend_from_slice(&SID);
    sock.send(&req)?;
    let n = sock.recv(&mut buf)?;
    let mut cur = &buf[..n];
    skip(&mut cur, 5)?;
    let token: i32 = String::from_utf8_lossy(cstr(&mut cur)?)
        .trim()
        .parse()
        .map_err(|_| bad("bad challenge token"))?;

    let mut req = vec![0xfe, 0xfd, 0x00];
    req.extend_from_slice(&SID);
    req.extend_from_slice(&token.to_be_bytes());
    req.extend_from_slice(&[0; 4]); // padding => full stat
    sock.send(&req)?;
    let n = sock.recv(&mut buf)?;
    let mut cur = &buf[..n];
    skip(&mut cur, 5 + 11)?;
    while !cstr(&mut cur)?.is_empty() {
        cstr(&mut cur)?; // value
    }
    skip(&mut cur, 10)?; // "\x01player_\0\0"
    let mut players = Vec::new();
    loop {
        let name = cstr(&mut cur)?;
        if name.is_empty() {
            return Ok(players);
        }
        players.push(String::from_utf8_lossy(name).into_owned());
    }
}

// ---------- SRV lookup (DNS over UDP) ----------

/// Reads a possibly compressed DNS name starting at `pos`; returns it and the
/// offset just past it in the original position.
fn dns_name(msg: &[u8], mut pos: usize) -> io::Result<(String, usize)> {
    let mut name = String::new();
    let mut end = None;
    for _ in 0..64 {
        let len = *msg.get(pos).ok_or_else(|| bad("short DNS name"))? as usize;
        if len & 0xc0 == 0xc0 {
            let low = *msg.get(pos + 1).ok_or_else(|| bad("short DNS name"))? as usize;
            end.get_or_insert(pos + 2);
            pos = (len & 0x3f) << 8 | low;
        } else if len == 0 {
            return Ok((name, end.unwrap_or(pos + 1)));
        } else {
            let label = msg.get(pos + 1..pos + 1 + len).ok_or_else(|| bad("short DNS name"))?;
            if !name.is_empty() {
                name.push('.');
            }
            name.push_str(&String::from_utf8_lossy(label));
            pos += 1 + len;
        }
    }
    Err(bad("DNS name loops"))
}

/// Asks one nameserver for the `_minecraft._tcp.<host>` SRV record and returns
/// the preferred target, if there is one.
pub fn srv_lookup_at(nameserver: SocketAddr, host: &str, timeout: Duration) -> io::Result<Option<(String, u16)>> {
    let id = (process::id() as u16) ^ (Instant::now().elapsed().subsec_nanos() as u16) ^ 0x4d43;
    let mut req = Vec::with_capacity(64);
    req.extend_from_slice(&id.to_be_bytes());
    req.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]); // recursion desired, one question
    for label in format!("_minecraft._tcp.{}", host.trim_end_matches('.')).split('.') {
        if label.is_empty() || label.len() > 63 {
            return Ok(None);
        }
        req.push(label.len() as u8);
        req.extend_from_slice(label.as_bytes());
    }
    req.extend_from_slice(&[0, 0, 33, 0, 1]); // root, type SRV, class IN

    let sock = udp_to(nameserver, timeout)?;
    sock.send(&req)?;
    let mut buf = [0u8; 4096];
    let n = sock.recv(&mut buf)?;
    let msg = &buf[..n];
    if n < 12 || msg[..2] != id.to_be_bytes() {
        return Err(bad("unexpected DNS reply"));
    }
    let u16_at = |pos: usize| -> io::Result<u16> {
        msg.get(pos..pos + 2).map(|b| u16::from_be_bytes([b[0], b[1]])).ok_or_else(|| bad("short DNS reply"))
    };
    let (questions, answers) = (u16_at(4)?, u16_at(6)?);
    let mut pos = 12;
    for _ in 0..questions {
        pos = dns_name(msg, pos)?.1 + 4;
    }
    // Lowest priority wins; among equals take the heaviest.
    let mut best: Option<(u16, u16, String, u16)> = None;
    for _ in 0..answers {
        pos = dns_name(msg, pos)?.1;
        let (kind, len) = (u16_at(pos)?, u16_at(pos + 8)? as usize);
        let data = pos + 10;
        if kind == 33 {
            let (priority, weight, port) = (u16_at(data)?, u16_at(data + 2)?, u16_at(data + 4)?);
            let target = dns_name(msg, data + 6)?.0;
            let better = best.as_ref().is_none_or(|b| (priority, u16::MAX - weight) < (b.0, u16::MAX - b.1));
            if better && !target.is_empty() {
                best = Some((priority, weight, target, port));
            }
        }
        pos = data + len;
    }
    Ok(best.map(|(_, _, target, port)| (target, port)))
}

fn nameservers() -> Vec<SocketAddr> {
    fs::read_to_string("/etc/resolv.conf")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().strip_prefix("nameserver"))
        .filter_map(|ip| ip.trim().split('%').next()?.parse::<IpAddr>().ok())
        .map(|ip| SocketAddr::new(ip, 53))
        .collect()
}

/// Where the game client would really connect: like the client, a host given
/// with the default port is first looked up as a `_minecraft._tcp` SRV record.
/// Anything else, or no such record, is used as it is.
pub fn resolve_endpoint(host: &str, port: u16, timeout: Duration) -> (String, u16) {
    if port == DEFAULT_PORT && host.parse::<IpAddr>().is_err() && host.contains('.') {
        // DNS answers fast or not at all; do not spend the whole budget on it.
        let wait = timeout.min(Duration::from_millis(1500));
        for ns in nameservers().into_iter().take(2) {
            match srv_lookup_at(ns, host, wait) {
                Ok(Some(target)) => return target,
                Ok(None) => break,
                Err(_) => continue,
            }
        }
    }
    (host.to_string(), port)
}

// ---------- one full probe ----------

/// The result of probing one configured server.
#[derive(Debug, Clone)]
pub struct Probe {
    /// `None` when the status ping failed.
    pub status: Option<Status>,
    /// True when the name list is known to cover everyone online.
    pub complete: bool,
    /// Why the status ping failed.
    pub error: Option<String>,
    /// Why the query failed, when one was configured and the ping worked.
    pub query_error: Option<String>,
    /// The address actually contacted, after any SRV redirect.
    pub endpoint: (String, u16),
    /// How long the whole probe took.
    pub duration: Duration,
}

pub fn probe(server: &Server, timeout: Duration) -> Probe {
    let start = Instant::now();
    let endpoint = resolve_endpoint(&server.host, server.port, timeout);
    let mut out = Probe { status: None, complete: false, error: None, query_error: None, endpoint, duration: Duration::ZERO };
    match ping(&out.endpoint.0, out.endpoint.1, timeout) {
        Ok(mut status) => {
            if let Some(port) = server.query_port {
                // Query lives on the machine the game runs on, so follow an SRV redirect for the host.
                match query_players(&out.endpoint.0, port, timeout) {
                    Ok(players) => {
                        status.players = players;
                        out.complete = true;
                    }
                    Err(e) => out.query_error = Some(e.to_string()),
                }
            }
            status.players.retain(|p| !p.trim().is_empty());
            status.players.sort();
            status.players.dedup();
            out.complete |= status.players.len() as i64 >= status.online;
            out.status = Some(status);
        }
        Err(e) => out.error = Some(e.to_string()),
    }
    out.duration = start.elapsed();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    const T: Duration = Duration::from_secs(2);

    #[test]
    fn varint_roundtrip() {
        for v in [0, 1, 127, 128, 255, 25565, i32::MAX, -1] {
            let mut b = Vec::new();
            write_varint(&mut b, v);
            assert_eq!(read_varint(&mut &b[..]).unwrap(), v);
        }
    }

    /// A DNS server that answers one question with the given SRV records.
    fn fake_dns(records: &'static [(u16, u16, u16, &'static str)]) -> SocketAddr {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = sock.local_addr().unwrap();
        thread::spawn(move || {
            let mut buf = [0u8; 512];
            let (n, peer) = sock.recv_from(&mut buf).unwrap();
            let mut r = buf[..n].to_vec();
            r[2] = 0x81;
            r[3] = 0x80;
            r[7] = records.len() as u8;
            for (priority, weight, port, target) in records {
                r.extend_from_slice(&[0xc0, 12, 0, 33, 0, 1, 0, 0, 0, 60]); // name = pointer to the question
                let mut data = Vec::new();
                for v in [priority, weight, port] {
                    data.extend_from_slice(&v.to_be_bytes());
                }
                for label in target.split('.') {
                    data.push(label.len() as u8);
                    data.extend_from_slice(label.as_bytes());
                }
                data.push(0);
                r.extend_from_slice(&(data.len() as u16).to_be_bytes());
                r.extend_from_slice(&data);
            }
            sock.send_to(&r, peer).unwrap();
        });
        addr
    }

    #[test]
    fn srv_picks_the_lowest_priority() {
        let ns = fake_dns(&[(10, 5, 25570, "backup.example.org"), (1, 5, 25580, "play.example.org")]);
        assert_eq!(srv_lookup_at(ns, "example.org", T).unwrap(), Some(("play.example.org".to_string(), 25580)));
    }

    #[test]
    fn no_srv_record_means_no_redirect() {
        let ns = fake_dns(&[]);
        assert_eq!(srv_lookup_at(ns, "example.org", T).unwrap(), None);
    }

    #[test]
    fn ip_addresses_and_custom_ports_skip_the_lookup() {
        assert_eq!(resolve_endpoint("192.0.2.1", 25565, T), ("192.0.2.1".to_string(), 25565));
        assert_eq!(resolve_endpoint("mc.example.org", 7777, T), ("mc.example.org".to_string(), 7777));
    }
}
