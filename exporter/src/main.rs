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
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{env, fs, process, thread};

use mc_exporter_config::probe::{probe, Probe, Status};
use mc_exporter_config::{Config, Server as Target};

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
    health: ConfigHealth,
}

/// How the last attempt to read the config went, for the exporter's own metrics.
#[derive(Clone, Copy)]
struct ConfigHealth {
    /// False while the file on disk is invalid and an older list is in use.
    ok: bool,
    /// When a config was last read successfully.
    loaded_at: Option<SystemTime>,
}

impl Default for ConfigHealth {
    fn default() -> Self {
        ConfigHealth { ok: true, loaded_at: None }
    }
}

impl Source {
    fn file(path: PathBuf) -> Self {
        Source::File { path, state: Mutex::new(FileState::default()) }
    }

    /// Current server list. A missing file means no servers; a broken file
    /// keeps the last good list.
    fn servers(&self) -> Vec<Target> {
        self.current().0
    }

    fn current(&self) -> (Vec<Target>, ConfigHealth) {
        let (path, state) = match self {
            Source::Fixed(s) => return (s.clone(), ConfigHealth::default()),
            Source::File { path, state } => (path, state),
        };
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        let stamp = fs::metadata(path).ok().and_then(|m| Some((m.modified().ok()?, m.len())));
        if stamp != st.stamp {
            match stamp {
                None => {
                    eprintln!("config {} is missing: no servers to watch", path.display());
                    st.servers.clear();
                    st.health.ok = true;
                }
                Some(_) => match Config::load(path) {
                    Ok(cfg) => {
                        eprintln!("config {} loaded: {} server(s)", path.display(), cfg.servers.len());
                        st.servers = cfg.servers;
                        st.health = ConfigHealth { ok: true, loaded_at: Some(SystemTime::now()) };
                    }
                    Err(e) => {
                        eprintln!(
                            "config {} is invalid, keeping the previous {} server(s): {e}",
                            path.display(),
                            st.servers.len()
                        );
                        st.health.ok = false;
                    }
                },
            }
            st.stamp = stamp;
        }
        (st.servers.clone(), st.health)
    }
}

// ---------- metrics ----------

struct Scrape {
    target: Target,
    probe: Probe,
}

fn scrape(t: &Target, timeout: Duration) -> Scrape {
    let probe = probe(t, timeout);
    if let Some(e) = &probe.error {
        eprintln!("{}: ping {}:{} failed: {e}", t.name, probe.endpoint.0, probe.endpoint.1);
    }
    if let (Some(e), Some(qp)) = (&probe.query_error, t.query_port) {
        eprintln!("{}: query {}:{qp} failed: {e}", t.name, probe.endpoint.0);
    }
    Scrape { target: t.clone(), probe }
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
        let _ = writeln!(o, "minecraft_up{{server=\"{}\"}} {}", esc(&s.target.name), s.probe.status.is_some() as u8);
    });
    macro_rules! simple {
        ($name:literal, $help:literal, $val:expr) => {
            family(&mut o, $name, $help, &|s, o| {
                if let Some(st) = &s.probe.status {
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
        |_, s| (s.probe.complete as u8).to_string()
    );
    family(
        &mut o,
        "minecraft_probe_duration_seconds",
        "Time the exporter spent contacting the server, including lookups and query.",
        &|s, o| {
            let _ = writeln!(
                o,
                "minecraft_probe_duration_seconds{{server=\"{}\"}} {}",
                esc(&s.target.name),
                s.probe.duration.as_secs_f64()
            );
        },
    );
    family(&mut o, "minecraft_server_info", "Server version (value is always 1).", &|s, o| {
        if let Some(st) = &s.probe.status {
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
        for p in s.probe.status.iter().flat_map(|st| &st.players) {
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

/// Metrics about the exporter itself.
fn render_self(servers: usize, health: ConfigHealth) -> String {
    let mut o = String::new();
    let mut gauge = |name: &str, help: &str, labels: &str, value: String| {
        let _ = writeln!(o, "# HELP {name} {help}\n# TYPE {name} gauge\n{name}{labels} {value}");
    };
    gauge(
        "minecraft_exporter_build_info",
        "Version of the running exporter (value is always 1).",
        concat!("{version=\"", env!("CARGO_PKG_VERSION"), "\"}"),
        "1".into(),
    );
    gauge(
        "minecraft_exporter_config_last_reload_successful",
        "0 while the config file is invalid and the previous server list is still in use.",
        "",
        (health.ok as u8).to_string(),
    );
    let loaded = health.loaded_at.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0.0, |d| d.as_secs_f64());
    gauge(
        "minecraft_exporter_config_last_reload_success_timestamp_seconds",
        "When the config file was last read successfully (0 = never, or servers come from MC_SERVERS).",
        "",
        loaded.to_string(),
    );
    gauge("minecraft_exporter_config_servers", "Servers in the list currently in use.", "", servers.to_string());
    o
}

// ---------- http ----------

fn main() {
    // Stop promptly when asked to (as PID 1 in a container the default is to ignore SIGTERM).
    let _ = ctrlc::set_handler(|| {
        eprintln!("minecraft-exporter stopping");
        process::exit(0);
    });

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
    eprintln!("minecraft-exporter {} listening on {listen}", env!("CARGO_PKG_VERSION"));
    source.servers(); // load (and log) the config once at start

    let workers: Vec<_> = (0..4)
        .map(|_| {
            let (server, source) = (server.clone(), source.clone());
            thread::spawn(move || {
                while let Ok(rq) = server.recv() {
                    let path = rq.url().split('?').next().unwrap_or("");
                    let (code, body) = match path {
                        "/metrics" => {
                            let (servers, health) = source.current();
                            let mut body = collect(&servers, timeout);
                            body.push_str(&render_self(servers.len(), health));
                            (200, body)
                        }
                        // Liveness: never contacts the Minecraft servers.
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
    use mc_exporter_config::probe::{read_packet, send_packet, write_varint};
    use std::net::{TcpListener, UdpSocket};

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
    fn config_file_is_reloaded_on_change() {
        let dir = env::temp_dir().join(format!("mcx-exp-{}", process::id()));
        let path = dir.join("servers.toml");
        let src = Source::file(path.clone());
        assert!(src.servers().is_empty()); // missing file: nothing to watch

        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, "[[servers]]\nname = \"a\"\nhost = \"h\"\n").unwrap();
        assert_eq!(src.servers(), [Target { name: "a".into(), host: "h".into(), port: 25565, query_port: None }]);

        // A broken edit keeps the last good list and is reported.
        fs::write(&path, "[[servers]]\nname = 12 oops").unwrap();
        let (servers, health) = src.current();
        assert_eq!(servers.len(), 1);
        assert!(!health.ok && health.loaded_at.is_some());
        assert!(render_self(1, health).contains("minecraft_exporter_config_last_reload_successful 0\n"));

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
