# minecraft-exporter

A Prometheus exporter for Minecraft Java Edition servers: how many players are
online and who they are. It comes with a Grafana dashboard and a small desktop
editor for the list of servers.

- **`exporter/`** – the exporter. Runs on its own; reads a TOML config file and
  picks up changes without a restart.
- **`gui/`** – optional desktop editor (built with [GPUI](https://www.gpui.rs/))
  that only edits that config file. It can import servers from a Minecraft
  installation.
- **`config/`** – the config file format and the code that talks to a
  Minecraft server, shared by both.
- **`monitoring/`** – a Prometheus target file and a Grafana dashboard.

The exporter needs nothing installed on the Minecraft server and no admin
access to it.

## Metrics

| Metric | Labels | Meaning |
|---|---|---|
| `minecraft_up` | `server` | 1 if the server answered the status ping |
| `minecraft_players_online` | `server` | players connected |
| `minecraft_players_max` | `server` | player slots |
| `minecraft_player_online` | `server`, `player` | 1 per connected player |
| `minecraft_player_list_complete` | `server` | 1 if the names cover everyone online |
| `minecraft_ping_latency_seconds` | `server` | status ping round trip |
| `minecraft_probe_duration_seconds` | `server` | time spent contacting the server, including lookups and query |
| `minecraft_server_info` | `server`, `version`, `protocol` | always 1 |

About the exporter itself:

| Metric | Labels | Meaning |
|---|---|---|
| `minecraft_exporter_build_info` | `version` | always 1 |
| `minecraft_exporter_config_last_reload_successful` | | 0 while the config file is invalid and the previous list is in use |
| `minecraft_exporter_config_last_reload_success_timestamp_seconds` | | when the config file was last read successfully |
| `minecraft_exporter_config_servers` | | servers in the list in use |

A scrape of `/metrics` pings each configured server once (the same status
request a game client makes for its server list), so the scrape interval is
also the ping interval: point one Prometheus at it. `/healthz` answers without
contacting any server, which makes it the path for liveness probes.

Like the game client, the exporter follows a `_minecraft._tcp` SRV record when
a server is given as a hostname on the default port.

### Player names: sample or full list

The status ping works against any server, but it only returns a *sample* of
names (about 12, and some servers hide it). The count is always exact. For the
full list the server must have Query enabled (`server.properties`):

```
enable-query=true
query.port=25565
```

Then set `query_port` for that server in the config. Query is UDP and only has
to be reachable from the exporter.

## Config file

Default location: `~/.config/minecraft-exporter/servers.toml` (override with
`MC_CONFIG`). See [`servers.example.toml`](servers.example.toml).

```toml
[[servers]]
name = "survival"        # the "server" label in Prometheus / Grafana
host = "mc.example.com"
port = 25565             # optional, default 25565
query_port = 25565       # optional, see above
```

The exporter checks the file on every scrape and reloads it when it changed.
A missing file means "no servers"; a file with a mistake in it is ignored and
the last good list stays in use (the reason is logged, and
`minecraft_exporter_config_last_reload_successful` drops to 0).

Other settings (environment variables):

| Variable | Default | Meaning |
|---|---|---|
| `MC_CONFIG` | `~/.config/minecraft-exporter/servers.toml` | config file path |
| `LISTEN_ADDR` | `0.0.0.0:9150` | address for `/metrics` |
| `MC_TIMEOUT_MS` | `3000` | per-server network timeout |
| `MC_SERVERS` | unset | fixed list instead of the file: `name=host[:port][;query=port]`, comma-separated |

## Running the exporter

Directly:

```
cargo run --release -p minecraft-exporter
curl localhost:9150/metrics
```

In a container (Docker or Podman), joined to an existing external `monitoring`
network that Prometheus is on:

```
podman-compose up -d --build      # or: docker compose up -d --build
```

The compose file mounts `~/.config/minecraft-exporter` read-only into the
container (change the folder with `MC_CONFIG_DIR`, see `.env.example`).
Addresses in the config are resolved from inside the container: for a server on
the same machine use `host.containers.internal` (Podman) or
`host.docker.internal` (Docker), not `localhost`.

A published image is at `ghcr.io/xmarcinator/minecraft-exporter`. The exporter
stops promptly on SIGTERM, so container and pod restarts are quick.

## The editor

```
cd gui
cargo run --release
```

It opens the same default config file (or the path given as its first
argument). Add, change or remove servers and press **Save**; the exporter uses
the new list from its next scrape. The editor does not talk to the exporter and
does not need to be running.

Servers are listed on the left and the selected one is edited on the right.
Ticking **Get the full list with query** asks the server for every player name
on its game port; **Use a different query port** sets another one. A field with
a mistake says what is wrong underneath, and its server is marked in the list.

**Test connection** pings the server as typed and shows whether it answered,
the player count, version and latency, and whether query works. Ctrl+S saves,
Enter moves to the next field, and closing the window with unsaved changes
asks first.

**Import from Minecraft** works in two steps. First choose an installation: the
editor finds the vanilla launcher's `.minecraft`, Prism Launcher, MultiMC and
PolyMC instances (including Flatpak builds) that have saved servers, and
**Browse folder…** reads any other installation folder. Then add the servers
you want from that installation's multiplayer list. An imported server is named
after the installation (the pack / instance name), not after its label in the
in-game list.

The editor is a separate package with its own lockfile so the exporter never
depends on GUI libraries. GPUI needs Rust 1.100 or newer; `gui/rust-toolchain.toml`
pins it, and rustup installs it on first build. On Linux it needs the usual
Wayland/X11, Vulkan and fontconfig development libraries. The IBM Plex fonts
are bundled (`gui/assets/fonts`, SIL Open Font License).

## Prometheus and Grafana

- [`monitoring/prometheus/targets/minecraft.yml`](monitoring/prometheus/targets/minecraft.yml)
  is a `file_sd` target for `minecraft-exporter:9150`, scraped every 60 seconds.
- [`monitoring/grafana/dashboards/minecraft/minecraft-overview.json`](monitoring/grafana/dashboards/minecraft/minecraft-overview.json)
  is the dashboard: players online, slots, up/down, latency, a player-count
  graph, a table of who is online and a timeline of each player's sessions. It
  expects a Prometheus datasource with uid `prometheus`.

## Development

```
cargo test                 # config + exporter (uses fake Minecraft servers)
cargo run -p mc-exporter-config --example discover   # what the import would offer
cd gui && cargo build      # the editor
```

Java Edition only; Bedrock uses a different protocol.

## License

[MIT](LICENSE)
