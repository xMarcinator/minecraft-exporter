//! The exporter's config file: a list of Minecraft servers to watch.
//!
//! ```toml
//! [[servers]]
//! name = "survival"               # the "server" label in Prometheus
//! host = "mc.example.com"
//! port = 25565                    # optional, default 25565
//! query_port = 25565              # optional, needs enable-query=true
//! ```

pub mod import;
pub mod probe;

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::{env, fs, io};

pub const DEFAULT_PORT: u16 = 25565;

fn default_port() -> u16 {
    DEFAULT_PORT
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Server {
    pub name: String,
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query_port: Option<u16>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub servers: Vec<Server>,
}

fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

impl Config {
    /// Names must be non-empty and unique (they become a Prometheus label), hosts non-empty.
    pub fn validate(&self) -> Result<(), String> {
        let mut seen = HashSet::new();
        for (i, s) in self.servers.iter().enumerate() {
            if s.name.trim().is_empty() {
                return Err(format!("server {}: name is empty", i + 1));
            }
            if s.host.trim().is_empty() {
                return Err(format!("{}: host is empty", s.name));
            }
            if s.host.chars().any(char::is_whitespace) {
                return Err(format!("{}: host contains spaces", s.name));
            }
            if !seen.insert(s.name.as_str()) {
                return Err(format!("two servers are named \"{}\"", s.name));
            }
        }
        Ok(())
    }

    pub fn from_toml(text: &str) -> io::Result<Self> {
        let cfg: Config = toml::from_str(text).map_err(|e| invalid(e.to_string()))?;
        cfg.validate().map_err(invalid)?;
        Ok(cfg)
    }

    pub fn load(path: &Path) -> io::Result<Self> {
        Self::from_toml(&fs::read_to_string(path)?)
    }

    /// Validates, then writes via a temp file + rename so a reader never sees half a file.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        self.validate().map_err(invalid)?;
        let text = toml::to_string_pretty(self).map_err(|e| invalid(e.to_string()))?;
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("toml.tmp");
        fs::write(&tmp, text)?;
        fs::rename(&tmp, path)
    }

    /// Parses the legacy `MC_SERVERS` form: `name=host[:port][;query=port]`, comma-separated.
    pub fn from_env_spec(spec: &str) -> Result<Self, String> {
        let mut servers = Vec::new();
        for entry in spec.split(',').map(str::trim).filter(|e| !e.is_empty()) {
            let mut parts = entry.split(';');
            let main = parts.next().unwrap();
            let (name, addr) = main
                .split_once('=')
                .ok_or_else(|| format!("`{entry}`: expected name=host[:port]"))?;
            let (host, port) = split_host_port(addr).ok_or_else(|| format!("`{entry}`: bad port"))?;
            let mut query_port = None;
            for opt in parts {
                match opt.trim().split_once('=') {
                    Some(("query", p)) => {
                        query_port = Some(p.parse().map_err(|_| format!("`{entry}`: bad query port"))?)
                    }
                    _ => return Err(format!("`{entry}`: unknown option `{opt}`")),
                }
            }
            servers.push(Server { name: name.into(), host, port, query_port });
        }
        let cfg = Config { servers };
        if cfg.servers.is_empty() {
            return Err("no servers configured".into());
        }
        cfg.validate()?;
        Ok(cfg)
    }
}

/// `host`, `host:port` or `[v6]:port` -> (host, port). `None` if the port is not a number.
pub fn split_host_port(addr: &str) -> Option<(String, u16)> {
    let addr = addr.trim();
    if let Some(rest) = addr.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        return match tail.strip_prefix(':') {
            Some(p) => Some((host.into(), p.parse().ok()?)),
            None => Some((host.into(), DEFAULT_PORT)),
        };
    }
    match addr.rsplit_once(':') {
        // More than one colon without brackets: a bare IPv6 address.
        Some((h, _)) if h.contains(':') => Some((addr.into(), DEFAULT_PORT)),
        Some((h, p)) => Some((h.into(), p.parse().ok()?)),
        None => Some((addr.into(), DEFAULT_PORT)),
    }
}

/// `$MC_CONFIG`, else `$XDG_CONFIG_HOME/minecraft-exporter/servers.toml`
/// (`~/.config/...` when unset).
pub fn default_path() -> PathBuf {
    if let Some(p) = env::var_os("MC_CONFIG").filter(|p| !p.is_empty()) {
        return p.into();
    }
    let base = env::var_os("XDG_CONFIG_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("minecraft-exporter").join("servers.toml")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_roundtrip_and_defaults() {
        let cfg = Config::from_toml("[[servers]]\nname = \"a\"\nhost = \"mc\"\n\n[[servers]]\nname = \"b\"\nhost = \"h\"\nport = 1\nquery_port = 2\n").unwrap();
        assert_eq!(cfg.servers[0], Server { name: "a".into(), host: "mc".into(), port: 25565, query_port: None });
        assert_eq!(cfg.servers[1].query_port, Some(2));
        let text = toml::to_string_pretty(&cfg).unwrap();
        assert_eq!(Config::from_toml(&text).unwrap(), cfg);
        assert_eq!(Config::from_toml("").unwrap(), Config::default());
    }

    #[test]
    fn rejects_duplicates_and_blanks() {
        let s = |n: &str, h: &str| Server { name: n.into(), host: h.into(), port: 1, query_port: None };
        assert!(Config { servers: vec![s("a", "h"), s("a", "h2")] }.validate().is_err());
        assert!(Config { servers: vec![s("", "h")] }.validate().is_err());
        assert!(Config { servers: vec![s("a", " ")] }.validate().is_err());
    }

    #[test]
    fn env_spec() {
        let c = Config::from_env_spec("a=mc:25570;query=25571, b=10.0.0.5").unwrap();
        assert_eq!(c.servers[0], Server { name: "a".into(), host: "mc".into(), port: 25570, query_port: Some(25571) });
        assert_eq!(c.servers[1].port, 25565);
        assert!(Config::from_env_spec("").is_err());
        assert!(Config::from_env_spec("nohost").is_err());
    }

    #[test]
    fn host_port_forms() {
        assert_eq!(split_host_port("mc.example.com"), Some(("mc.example.com".into(), 25565)));
        assert_eq!(split_host_port("1.2.3.4:1234"), Some(("1.2.3.4".into(), 1234)));
        assert_eq!(split_host_port("[::1]:99"), Some(("::1".into(), 99)));
        assert_eq!(split_host_port("fe80::1"), Some(("fe80::1".into(), 25565)));
        assert_eq!(split_host_port("mc:abc"), None);
    }

    #[test]
    fn save_is_readable_back() {
        let dir = env::temp_dir().join(format!("mcx-cfg-{}", std::process::id()));
        let path = dir.join("servers.toml");
        let cfg = Config { servers: vec![Server { name: "a".into(), host: "h".into(), port: 25565, query_port: None }] };
        cfg.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), cfg);
        fs::remove_dir_all(dir).unwrap();
    }
}
