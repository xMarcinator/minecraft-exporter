//! Import servers from a Minecraft installation's multiplayer list (`servers.dat`).
//!
//! The imported name is the *installation's* name (the Prism/MultiMC instance,
//! i.e. the pack), not the label the server has in the in-game list; the list
//! label is only appended when one installation has several servers.

use crate::{split_host_port, Server};
use std::path::{Path, PathBuf};
use std::{env, fs, io};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedServer {
    /// Label in the in-game multiplayer list.
    pub list_name: String,
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installation {
    /// Instance / pack name.
    pub name: String,
    pub path: PathBuf,
    pub servers: Vec<ListedServer>,
}

impl Installation {
    /// Config entries for this installation's servers, named after the installation.
    pub fn to_servers(&self) -> Vec<Server> {
        let single = self.servers.len() == 1;
        self.servers
            .iter()
            .map(|s| Server {
                name: if single || s.list_name.trim().is_empty() {
                    self.name.clone()
                } else {
                    format!("{} ({})", self.name, s.list_name.trim())
                },
                host: s.host.clone(),
                port: s.port,
                query_port: None,
            })
            .collect()
    }
}

/// Reads one installation. `dir` may be a launcher instance folder (Prism,
/// MultiMC: holds `instance.cfg` and a `minecraft/` or `.minecraft/` folder) or
/// a game folder that holds `servers.dat` directly.
pub fn read_installation(dir: &Path) -> io::Result<Installation> {
    let dat = ["servers.dat", "minecraft/servers.dat", ".minecraft/servers.dat"]
        .iter()
        .map(|p| dir.join(p))
        .find(|p| p.is_file())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no servers.dat in this folder"))?;
    let servers = parse_servers_dat(&fs::read(&dat)?)?;

    // Instance name: instance.cfg next to (or one level above) the game folder.
    let game_dir = dat.parent().unwrap_or(dir);
    let cfg_name = [dir.join("instance.cfg"), game_dir.join("../instance.cfg")]
        .iter()
        .filter_map(|p| fs::read_to_string(p).ok())
        .find_map(|text| {
            text.lines()
                .find_map(|l| l.strip_prefix("name=").map(|n| n.trim().to_string()))
                .filter(|n| !n.is_empty())
        });
    let name = cfg_name.unwrap_or_else(|| {
        let folder = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        match folder.as_str() {
            ".minecraft" | "minecraft" | "" => "Minecraft".to_string(),
            _ => folder,
        }
    });
    Ok(Installation { name, path: dir.to_path_buf(), servers })
}

/// Installations found in the usual places (vanilla launcher, Prism, MultiMC,
/// including Flatpak builds). Only those with at least one saved server.
pub fn discover() -> Vec<Installation> {
    let Some(home) = env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    let data = env::var_os("XDG_DATA_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share"));

    let mut dirs = vec![home.join(".minecraft"), home.join(".var/app/com.mojang.Minecraft/.minecraft")];
    let instance_roots = [
        data.join("PrismLauncher/instances"),
        home.join(".var/app/org.prismlauncher.PrismLauncher/data/PrismLauncher/instances"),
        data.join("multimc/instances"),
        data.join("MultiMC/instances"),
        data.join("PolyMC/instances"),
    ];
    for root in instance_roots {
        if let Ok(entries) = fs::read_dir(root) {
            let mut found: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
            found.sort();
            dirs.extend(found);
        }
    }
    dirs.iter()
        .filter_map(|d| read_installation(d).ok())
        .filter(|i| !i.servers.is_empty())
        .collect()
}

// ---------- minimal NBT reader (servers.dat is uncompressed NBT) ----------

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("servers.dat: {msg}"))
}

enum Nbt {
    Str(String),
    List(Vec<Nbt>),
    Compound(Vec<(String, Nbt)>),
    Other,
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if self.0.len() < n {
            return Err(bad("unexpected end of file"));
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }
    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn len32(&mut self) -> io::Result<usize> {
        let b = self.take(4)?;
        let n = i32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        usize::try_from(n).map_err(|_| bad("negative length"))
    }
    fn string(&mut self) -> io::Result<String> {
        let b = self.take(2)?;
        let len = u16::from_be_bytes([b[0], b[1]]) as usize;
        Ok(String::from_utf8_lossy(self.take(len)?).into_owned())
    }
    fn payload(&mut self, tag: u8, depth: u32) -> io::Result<Nbt> {
        if depth > 64 {
            return Err(bad("nested too deeply"));
        }
        Ok(match tag {
            1 => self.take(1).map(|_| Nbt::Other)?,
            2 => self.take(2).map(|_| Nbt::Other)?,
            3 | 5 => self.take(4).map(|_| Nbt::Other)?,
            4 | 6 => self.take(8).map(|_| Nbt::Other)?,
            7 => {
                let n = self.len32()?;
                self.take(n).map(|_| Nbt::Other)?
            }
            8 => Nbt::Str(self.string()?),
            9 => {
                let item = self.u8()?;
                let n = self.len32()?;
                if n > self.0.len() && item != 0 {
                    return Err(bad("list longer than file"));
                }
                let mut items = Vec::new();
                for _ in 0..n {
                    items.push(self.payload(item, depth + 1)?);
                }
                Nbt::List(items)
            }
            10 => {
                let mut fields = Vec::new();
                loop {
                    let t = self.u8()?;
                    if t == 0 {
                        break;
                    }
                    let name = self.string()?;
                    fields.push((name, self.payload(t, depth + 1)?));
                }
                Nbt::Compound(fields)
            }
            11 => {
                let n = self.len32()?;
                self.take(n.checked_mul(4).ok_or_else(|| bad("bad array"))?).map(|_| Nbt::Other)?
            }
            12 => {
                let n = self.len32()?;
                self.take(n.checked_mul(8).ok_or_else(|| bad("bad array"))?).map(|_| Nbt::Other)?
            }
            _ => return Err(bad("unknown tag")),
        })
    }
}

fn field<'a>(fields: &'a [(String, Nbt)], key: &str) -> Option<&'a Nbt> {
    fields.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

pub fn parse_servers_dat(bytes: &[u8]) -> io::Result<Vec<ListedServer>> {
    let mut r = Reader(bytes);
    if r.u8()? != 10 {
        return Err(bad("not an uncompressed NBT file"));
    }
    r.string()?; // root name
    let Nbt::Compound(root) = r.payload(10, 0)? else { unreachable!() };
    let Some(Nbt::List(list)) = field(&root, "servers") else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for entry in list {
        let Nbt::Compound(f) = entry else { continue };
        let Some(Nbt::Str(ip)) = field(f, "ip") else { continue };
        let Some((host, port)) = split_host_port(ip) else { continue };
        if host.is_empty() {
            continue;
        }
        let list_name = match field(f, "name") {
            Some(Nbt::Str(n)) => n.clone(),
            _ => String::new(),
        };
        out.push(ListedServer { list_name, host, port });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(out: &mut Vec<u8>, v: &str) {
        out.extend_from_slice(&(v.len() as u16).to_be_bytes());
        out.extend_from_slice(v.as_bytes());
    }

    /// Builds a servers.dat like the game writes it.
    fn dat(servers: &[(&str, &str)]) -> Vec<u8> {
        let mut o = vec![10];
        s(&mut o, "");
        o.push(9);
        s(&mut o, "servers");
        o.push(10);
        o.extend_from_slice(&(servers.len() as i32).to_be_bytes());
        for (name, ip) in servers {
            o.push(1); // a byte field the parser must skip
            s(&mut o, "hidden");
            o.push(0);
            o.push(8);
            s(&mut o, "ip");
            s(&mut o, ip);
            o.push(8);
            s(&mut o, "name");
            s(&mut o, name);
            o.push(0);
        }
        o.push(0);
        o
    }

    #[test]
    fn parses_server_list() {
        let got = parse_servers_dat(&dat(&[("My Server", "1.2.3.4"), ("Other", "mc.example.com:25570")])).unwrap();
        assert_eq!(got[0], ListedServer { list_name: "My Server".into(), host: "1.2.3.4".into(), port: 25565 });
        assert_eq!(got[1], ListedServer { list_name: "Other".into(), host: "mc.example.com".into(), port: 25570 });
        assert!(parse_servers_dat(&[1, 2, 3]).is_err());
        assert!(parse_servers_dat(&dat(&[("x", "h")])[..20]).is_err());
    }

    #[test]
    fn prism_instance_uses_instance_name() {
        let dir = env::temp_dir().join(format!("mcx-imp-{}", std::process::id()));
        let inst = dir.join("folder-name");
        fs::create_dir_all(inst.join("minecraft")).unwrap();
        fs::write(inst.join("instance.cfg"), "[General]\nConfigVersion=1.3\nname=Cool Pack\n").unwrap();
        fs::write(inst.join("minecraft/servers.dat"), dat(&[("list label", "9.9.9.9")])).unwrap();
        let i = read_installation(&inst).unwrap();
        assert_eq!(i.name, "Cool Pack");
        assert_eq!(i.to_servers(), vec![Server { name: "Cool Pack".into(), host: "9.9.9.9".into(), port: 25565, query_port: None }]);

        // Several servers: the list label disambiguates. No instance.cfg: folder name.
        let plain = dir.join("plain");
        fs::create_dir_all(&plain).unwrap();
        fs::write(plain.join("servers.dat"), dat(&[("A", "a"), ("B", "b:1")])).unwrap();
        let names: Vec<_> = read_installation(&plain).unwrap().to_servers().into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["plain (A)", "plain (B)"]);
        fs::remove_dir_all(dir).unwrap();
    }
}
