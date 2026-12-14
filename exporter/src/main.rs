//! Prometheus exporter for Minecraft (Java Edition) servers.
//!
//! Each scrape of `/metrics` pings every configured server with the Server
//! List Ping protocol (player count, max, version, a *sample* of names). If a
//! query port is configured, the UDP Query protocol is used as well, which
//! returns the complete player list.
//!
//! Configuration:
//!   Servers come from a TOML config file (see the `mc-exporter-config` crate),
//!   by default `~/.config/minecraft-exporter/servers.toml`, or `$MC_CONFIG`.
//!   The file is re-read whenever it changes; no restart needed.
//!   MC_SERVERS   if set, used instead of the file (fixed list):
//!                comma-separated `name=host[:port][;query=port]`
//!   LISTEN_ADDR  default `0.0.0.0:9150`
//!   MC_TIMEOUT_MS  per-server network timeout, default 3000

use std::fmt::Write as _;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs, UdpSocket};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use std::{env, fs, process, thread};

use mc_exporter_config::{Config, Server as Target};

const MAX_PACKET: usize = 4 * 1024 * 1024;

#[derive(Debug, Default)]
struct Status {
    online: i64,
    max: i64,
    version: String,
    protocol: i64,
    players: Vec<String>,
    latency: Duration,
}

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

// ---------- config ----------

/// Where the server list comes from.
enum Source {
    /// `MC_SERVERS`: fixed for the life of the process.
    Fixed(Vec<Target>),
    /// Config file, re-read when its modification time or size changes.
    File { path: PathBuf, state: Mutex<FileState> },
}

#[derive(Default)]
struct FileState {
    stamp: Option<(SystemTime, u64)>,
    servers: Vec<Target>,
}

impl Source {
    fn file(path: PathBuf) -> Self {
        Source::File { path, state: Mutex::new(FileState::default()) }
    }

    /// Current server list. A missing file means no servers; a broken file
    /// keeps the last good list.
    fn servers(&self) -> Vec<Target> {
        let (path, state) = match self {
            Source::Fixed(s) => return s.clone(),
            Source::File { path, state } => (path, state),
        };
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        let stamp = fs::metadata(path).ok().and_then(|m| Some((m.modified().ok()?, m.len())));
        if stamp != st.stamp {
            match stamp {
                None => {
                    eprintln!("config {} is missing: no servers to watch", path.display());
                    st.servers.clear();
                }
                Some(_) => match Config::load(path) {
                    Ok(cfg) => {
                        eprintln!("config {} loaded: {} server(s)", path.display(), cfg.servers.len());
                        st.servers = cfg.servers;
                    }
                    Err(e) => eprintln!(
                        "config {} is invalid, keeping the previous {} server(s): {e}",
                        path.display(),
                        st.servers.len()
                    ),
                },
            }
            st.stamp = stamp;
        }
        st.servers.clone()
    }
}

// ---------- Server List Ping (TCP) ----------

fn write_varint(buf: &mut Vec<u8>, value: i32) {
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

fn read_varint(r: &mut impl Read) -> io::Result<i32> {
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

fn send_packet(w: &mut impl Write, body: &[u8]) -> io::Result<()> {
    let mut out = Vec::with_capacity(body.len() + 5);
    write_varint(&mut out, body.len() as i32);
    out.extend_from_slice(body);
    w.write_all(&out)
}

fn read_packet(r: &mut impl Read) -> io::Result<Vec<u8>> {
    let len = read_varint(r)? as usize;
    if len > MAX_PACKET {
        return Err(bad("packet too large"));
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    Ok(body)
}

fn ping(host: &str, port: u16, timeout: Duration) -> io::Result<Status> {
    let addr = (host, port)
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| bad("host did not resolve"))?;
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
    *cur = cur.get(n..).ok_or_else(|| bad("short query reply"))?;
    Ok(())
}

/// Full player list via the Query protocol.
fn query_players(host: &str, port: u16, timeout: Duration) -> io::Result<Vec<String>> {
    let addr = (host, port)
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| bad("host did not resolve"))?;
    let sock = UdpSocket::bind(if addr.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })?;
    sock.set_read_timeout(Some(timeout))?;
    sock.connect(addr)?;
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

// ---------- metrics ----------

struct Scrape {
    target: Target,
    status: Option<Status>,
    /// True when the name list is known to cover everyone online.
    complete: bool,
}

fn scrape(t: &Target, timeout: Duration) -> Scrape {
    let mut status = match ping(&t.host, t.port, timeout) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{}: ping {}:{} failed: {e}", t.name, t.host, t.port);
            return Scrape { target: t.clone(), status: None, complete: false };
        }
    };
    let mut complete = false;
    if let Some(qp) = t.query_port {
        match query_players(&t.host, qp, timeout) {
            Ok(p) => {
                status.players = p;
                complete = true;
            }
            Err(e) => eprintln!("{}: query {}:{qp} failed: {e}", t.name, t.host),
        }
    }
    status.players.retain(|p| !p.trim().is_empty());
    status.players.sort();
    status.players.dedup();
    complete |= status.players.len() as i64 >= status.online;
    Scrape { target: t.clone(), status: Some(status), complete }
}

fn esc(v: &str) -> String {
    v.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

fn render(scrapes: &[Scrape]) -> String {
    let mut o = String::new();
    let family = |o: &mut String, name: &str, help: &str, row: &dyn Fn(&Scrape, &mut String)| {
        let _ = writeln!(o, "# HELP {name} {help}\n# TYPE {name} gauge");
        for s in scrapes {
            row(s, o);
        }
    };
    family(&mut o, "minecraft_up", "1 if the server answered the status ping.", &|s, o| {
        let _ = writeln!(o, "minecraft_up{{server=\"{}\"}} {}", esc(&s.target.name), s.status.is_some() as u8);
    });
    macro_rules! simple {
        ($name:literal, $help:literal, $val:expr) => {
            family(&mut o, $name, $help, &|s, o| {
                if let Some(st) = &s.status {
                    let f: &dyn Fn(&Status, &Scrape) -> String = &$val;
                    let _ = writeln!(o, "{}{{server=\"{}\"}} {}", $name, esc(&s.target.name), f(st, s));
                }
            });
        };
    }
    simple!("minecraft_players_online", "Players currently connected.", |st, _| st.online.to_string());
    simple!("minecraft_players_max", "Player slots.", |st, _| st.max.to_string());
    simple!("minecraft_ping_latency_seconds", "Round-trip time of the status ping.", |st, _| st
        .latency
        .as_secs_f64()
        .to_string());
    simple!(
        "minecraft_player_list_complete",
        "1 if minecraft_player_online lists every connected player (0 = only the server's sample; enable query).",
        |_, s| (s.complete as u8).to_string()
    );
    family(&mut o, "minecraft_server_info", "Server version (value is always 1).", &|s, o| {
        if let Some(st) = &s.status {
            let _ = writeln!(
                o,
                "minecraft_server_info{{server=\"{}\",version=\"{}\",protocol=\"{}\"}} 1",
                esc(&s.target.name),
                esc(&st.version),
                st.protocol
            );
        }
    });
    family(&mut o, "minecraft_player_online", "1 for each player currently connected.", &|s, o| {
        for p in s.status.iter().flat_map(|st| &st.players) {
            let _ = writeln!(o, "minecraft_player_online{{server=\"{}\",player=\"{}\"}} 1", esc(&s.target.name), esc(p));
        }
    });
    o
}

fn collect(targets: &[Target], timeout: Duration) -> String {
    let scrapes: Vec<Scrape> = thread::scope(|sc| {
        let handles: Vec<_> = targets.iter().map(|t| sc.spawn(move || scrape(t, timeout))).collect();
        handles.into_iter().map(|h| h.join().expect("scrape thread")).collect()
    });
    render(&scrapes)
}

// ---------- http ----------

fn main() {
    let source = match env::var("MC_SERVERS").ok().filter(|v| !v.trim().is_empty()) {
        Some(spec) => match Config::from_env_spec(&spec) {
            Ok(cfg) => Source::Fixed(cfg.servers),
            Err(e) => {
                eprintln!("MC_SERVERS: {e}\nexample: MC_SERVERS='survival=mc.example.com:25565;query=25565'");
                process::exit(2);
            }
        },
        None => Source::file(mc_exporter_config::default_path()),
    };
    let source = Arc::new(source);
    let timeout = Duration::from_millis(
        env::var("MC_TIMEOUT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(3000),
    );
    let listen = env::var("LISTEN_ADDR").unwrap_or_else(|_| "0.0.0.0:9150".into());
    let server = match tiny_http::Server::http(&listen) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("cannot listen on {listen}: {e}");
            process::exit(1);
        }
    };
    eprintln!("minecraft-exporter listening on {listen}");
    source.servers(); // load (and log) the config once at start

    let workers: Vec<_> = (0..4)
        .map(|_| {
            let (server, source) = (server.clone(), source.clone());
            thread::spawn(move || {
                while let Ok(rq) = server.recv() {
                    let path = rq.url().split('?').next().unwrap_or("");
                    let (code, body) = match path {
                        "/metrics" => (200, collect(&source.servers(), timeout)),
                        "/" | "/healthz" => (200, "minecraft-exporter: see /metrics\n".to_string()),
                        _ => (404, "not found\n".to_string()),
                    };
                    let header = tiny_http::Header::from_bytes("Content-Type", "text/plain; version=0.0.4; charset=utf-8")
                        .expect("static header");
                    let _ = rq.respond(tiny_http::Response::from_string(body).with_status_code(code).with_header(header));
                }
            })
        })
        .collect();
    for w in workers {
        let _ = w.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    const T: Duration = Duration::from_secs(2);

    fn fake_server(json: &'static str) -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            read_packet(&mut s).unwrap(); // handshake
            assert_eq!(read_packet(&mut s).unwrap(), [0x00]);
            let mut body = vec![0x00];
            write_varint(&mut body, json.len() as i32);
            body.extend_from_slice(json.as_bytes());
            send_packet(&mut s, &body).unwrap();
            let ping = read_packet(&mut s).unwrap();
            send_packet(&mut s, &ping).unwrap();
        });
        port
    }

    fn fake_query(players: &'static [&'static str]) -> u16 {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = sock.local_addr().unwrap().port();
        thread::spawn(move || {
            let mut buf = [0u8; 64];
            let (n, peer) = sock.recv_from(&mut buf).unwrap();
            assert_eq!(&buf[..3], [0xfe, 0xfd, 0x09]);
            assert_eq!(n, 7);
            let mut r = vec![0x09];
            r.extend_from_slice(&buf[3..7]);
            r.extend_from_slice(b"9513307\0");
            sock.send_to(&r, peer).unwrap();

            let (n, peer) = sock.recv_from(&mut buf).unwrap();
            assert_eq!(n, 15);
            assert_eq!(&buf[7..11], 9513307i32.to_be_bytes());
            let mut r = vec![0x00];
            r.extend_from_slice(&buf[3..7]);
            r.extend_from_slice(b"splitnum\0\x80\0");
            r.extend_from_slice(b"hostname\0A Server\0numplayers\03\0\0");
            r.extend_from_slice(b"\x01player_\0\0");
            for p in players {
                r.extend_from_slice(p.as_bytes());
                r.push(0);
            }
            r.push(0);
            sock.send_to(&r, peer).unwrap();
        });
        port
    }

    #[test]
    fn varint_roundtrip() {
        for v in [0, 1, 127, 128, 255, 25565, i32::MAX, -1] {
            let mut b = Vec::new();
            write_varint(&mut b, v);
            assert_eq!(read_varint(&mut &b[..]).unwrap(), v);
        }
    }

    #[test]
    fn config_file_is_reloaded_on_change() {
        let dir = env::temp_dir().join(format!("mcx-exp-{}", process::id()));
        let path = dir.join("servers.toml");
        let src = Source::file(path.clone());
        assert!(src.servers().is_empty()); // missing file: nothing to watch

        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, "[[servers]]\nname = \"a\"\nhost = \"h\"\n").unwrap();
        assert_eq!(src.servers(), [Target { name: "a".into(), host: "h".into(), port: 25565, query_port: None }]);

        // A broken edit keeps the last good list.
        fs::write(&path, "[[servers]]\nname = 12 oops").unwrap();
        assert_eq!(src.servers().len(), 1);

        fs::write(&path, "[[servers]]\nname = \"a\"\nhost = \"h\"\n\n[[servers]]\nname = \"b\"\nhost = \"h2\"\nport = 7\n").unwrap();
        let names: Vec<_> = src.servers().into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["a", "b"]);

        fs::remove_dir_all(&dir).unwrap();
        assert!(src.servers().is_empty());
    }

    #[test]
    fn status_ping_only_reports_sample() {
        let port = fake_server(
            r#"{"version":{"name":"1.21.4","protocol":769},"description":{"text":"hi"},
                "players":{"max":20,"online":3,"sample":[{"name":"Steve","id":"x"},{"name":"Al\"ex","id":"y"}]}}"#,
        );
        let out = collect(&[Target { name: "s".into(), host: "127.0.0.1".into(), port, query_port: None }], T);
        assert!(out.contains("minecraft_up{server=\"s\"} 1\n"), "{out}");
        assert!(out.contains("minecraft_players_online{server=\"s\"} 3\n"));
        assert!(out.contains("minecraft_players_max{server=\"s\"} 20\n"));
        assert!(out.contains("minecraft_player_list_complete{server=\"s\"} 0\n"));
        assert!(out.contains("minecraft_server_info{server=\"s\",version=\"1.21.4\",protocol=\"769\"} 1\n"));
        assert!(out.contains("minecraft_player_online{server=\"s\",player=\"Steve\"} 1\n"));
        assert!(out.contains("minecraft_player_online{server=\"s\",player=\"Al\\\"ex\"} 1\n"));
    }

    #[test]
    fn query_gives_full_list() {
        let port = fake_server(r#"{"version":{"name":"1.21.4","protocol":769},"description":"hi","players":{"max":20,"online":3}}"#);
        let qp = fake_query(&["Steve", "Alex", "Notch"]);
        let out = collect(&[Target { name: "s".into(), host: "127.0.0.1".into(), port, query_port: Some(qp) }], T);
        assert!(out.contains("minecraft_player_list_complete{server=\"s\"} 1\n"), "{out}");
        for p in ["Steve", "Alex", "Notch"] {
            assert!(out.contains(&format!("minecraft_player_online{{server=\"s\",player=\"{p}\"}} 1\n")));
        }
    }

    #[test]
    fn down_server_reports_up_zero() {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port(); // closed again
        let out = collect(&[Target { name: "s".into(), host: "127.0.0.1".into(), port, query_port: None }], T);
        assert!(out.contains("minecraft_up{server=\"s\"} 0\n"), "{out}");
        assert!(!out.contains("minecraft_players_online{"));
    }
}
