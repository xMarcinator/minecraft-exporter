//! Desktop editor for the minecraft-exporter config file.
//!
//! It only reads and writes the TOML file; the exporter notices the change on
//! its next scrape. Usage: `minecraft-exporter-config [path/to/servers.toml]`.

use std::path::PathBuf;

use gpui_kit::component::button::*;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::*;
use gpui_kit::*;
use mc_exporter_config::import::{self, Installation};
use mc_exporter_config::{Config, Server, DEFAULT_PORT};

struct Row {
    id: usize,
    name: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    query: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

enum Status {
    None,
    Info(String),
    Error(String),
}

struct Editor {
    path: PathBuf,
    rows: Vec<Row>,
    next_id: usize,
    /// What is on disk, to tell whether there are unsaved changes.
    saved: Config,
    status: Status,
    /// Installations offered in the import panel; `None` when the panel is closed.
    import: Option<Vec<Installation>>,
}

impl Editor {
    fn new(path: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (saved, status) = match Config::load(&path) {
            Ok(cfg) => (cfg, Status::None),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (
                Config::default(),
                Status::Info("No config file yet. Add a server and press Save to create it.".into()),
            ),
            Err(e) => (
                Config::default(),
                Status::Error(format!("Could not read the existing file ({e}). Saving will replace it.")),
            ),
        };
        let mut this = Editor { path, rows: Vec::new(), next_id: 0, saved: saved.clone(), status, import: None };
        for server in &saved.servers {
            this.add_row(Some(server), window, cx);
        }
        this
    }

    fn add_row(&mut self, server: Option<&Server>, window: &mut Window, cx: &mut Context<Self>) {
        let mut subscriptions = Vec::new();
        let mut field = |placeholder: &'static str, value: String, cx: &mut Context<Self>| {
            let state = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(value));
            // Re-render on every edit so the "unsaved changes" hint stays current.
            subscriptions.push(cx.subscribe(&state, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }));
            state
        };
        let name = field("Name shown in Grafana", server.map(|s| s.name.clone()).unwrap_or_default(), cx);
        let host = field("IP or hostname", server.map(|s| s.host.clone()).unwrap_or_default(), cx);
        let port = field("25565", server.filter(|s| s.port != DEFAULT_PORT).map(|s| s.port.to_string()).unwrap_or_default(), cx);
        let query = field("off", server.and_then(|s| s.query_port).map(|p| p.to_string()).unwrap_or_default(), cx);
        self.rows.push(Row { id: self.next_id, name, host, port, query, _subscriptions: subscriptions });
        self.next_id += 1;
    }

    /// The config as currently typed, or what is wrong with it.
    fn collect(&self, cx: &App) -> Result<Config, String> {
        let mut servers = Vec::new();
        for (i, row) in self.rows.iter().enumerate() {
            let text = |state: &Entity<InputState>| state.read(cx).value().trim().to_string();
            let name = text(&row.name);
            let label = if name.is_empty() { format!("Server {}", i + 1) } else { name.clone() };
            let port = match text(&row.port).as_str() {
                "" => DEFAULT_PORT,
                p => p.parse().map_err(|_| format!("{label}: port must be a number from 1 to 65535"))?,
            };
            let query_port = match text(&row.query).as_str() {
                "" => None,
                p => Some(p.parse().map_err(|_| format!("{label}: query port must be a number from 1 to 65535"))?),
            };
            servers.push(Server { name, host: text(&row.host), port, query_port });
        }
        let cfg = Config { servers };
        cfg.validate()?;
        Ok(cfg)
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        self.status = match self.collect(cx) {
            Err(e) => Status::Error(e),
            Ok(cfg) => match cfg.save(&self.path) {
                Ok(()) => {
                    self.saved = cfg;
                    Status::Info("Saved. The exporter picks it up on its next scrape.".into())
                }
                Err(e) => Status::Error(format!("Could not save: {e}")),
            },
        };
        cx.notify();
    }

    fn has_server(&self, server: &Server, cx: &App) -> bool {
        self.rows.iter().any(|row| {
            let port = row.port.read(cx).value().trim().parse().unwrap_or(DEFAULT_PORT);
            row.host.read(cx).value().trim().eq_ignore_ascii_case(&server.host) && port == server.port
        })
    }

    fn browse_for_installation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose a Minecraft installation folder".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else { return };
            let Some(dir) = paths.into_iter().next() else { return };
            this.update(cx, |this, cx| {
                match import::read_installation(&dir) {
                    Ok(inst) if inst.servers.is_empty() => {
                        this.status = Status::Error(format!("{} has no saved servers.", inst.name));
                    }
                    Ok(inst) => {
                        let list = this.import.get_or_insert_with(Vec::new);
                        list.retain(|i| i.path != inst.path);
                        list.insert(0, inst);
                        this.status = Status::None;
                    }
                    Err(e) => this.status = Status::Error(format!("{}: {e}", dir.display())),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn render_import(&self, installations: &[Installation], cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let mut panel = v_flex()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Import from a Minecraft installation"))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Button::new("browse").small().outline().label("Browse folder…").on_click(
                                cx.listener(|this, _, window, cx| this.browse_for_installation(window, cx)),
                            ))
                            .child(Button::new("close-import").small().ghost().label("Close").on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.import = None;
                                    cx.notify();
                                },
                            ))),
                    ),
            )
            .child(div().text_sm().text_color(muted).child(
                "Servers are named after the installation (the pack), not their label in the in-game list.",
            ));
        if installations.is_empty() {
            panel = panel.child(div().text_sm().text_color(muted).child(
                "No installations with saved servers were found. Use Browse folder… to pick one.",
            ));
        }
        let mut n = 0usize;
        for inst in installations {
            for (server, listed) in inst.to_servers().into_iter().zip(&inst.servers) {
                n += 1;
                let present = self.has_server(&server, cx);
                let detail = format!("{}:{}   ·   in-game label: {}", server.host, server.port, listed.list_name);
                let label = server.name.clone();
                panel = panel.child(
                    h_flex()
                        .gap_3()
                        .items_center()
                        .child(
                            v_flex()
                                .flex_1()
                                .child(div().child(label))
                                .child(div().text_sm().text_color(muted).child(detail)),
                        )
                        .child(if present {
                            div().text_sm().text_color(muted).child("Already in the list").into_any_element()
                        } else {
                            Button::new(("import", n))
                                .small()
                                .primary()
                                .label("Add")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.add_row(Some(&server), window, cx);
                                    this.status = Status::None;
                                    cx.notify();
                                }))
                                .into_any_element()
                        }),
                );
            }
        }
        panel
    }
}

impl Render for Editor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let current = self.collect(cx);
        let dirty = current.as_ref().map(|c| *c != self.saved).unwrap_or(true);

        let column = |text: &'static str| div().text_sm().text_color(muted).child(text);
        let header = h_flex()
            .gap_2()
            .child(column("Name").flex_1())
            .child(column("Host").flex_1())
            .child(column("Port").w(px(90.)))
            .child(column("Query port").w(px(110.)))
            .child(div().w(px(84.)));

        let mut rows = v_flex().gap_2();
        for row in &self.rows {
            let id = row.id;
            rows = rows.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().child(Input::new(&row.name)))
                    .child(div().flex_1().child(Input::new(&row.host)))
                    .child(div().w(px(90.)).child(Input::new(&row.port)))
                    .child(div().w(px(110.)).child(Input::new(&row.query)))
                    .child(div().w(px(84.)).child(Button::new(("remove", id)).ghost().label("Remove").on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.rows.retain(|r| r.id != id);
                            cx.notify();
                        }),
                    ))),
            );
        }
        if self.rows.is_empty() {
            rows = rows.child(div().py_4().text_color(muted).child("No servers yet."));
        }

        let (status_text, status_color) = match (&self.status, &current) {
            (Status::Error(e), _) => (e.clone(), cx.theme().danger),
            (_, Err(e)) if dirty => (e.clone(), cx.theme().danger),
            (Status::Info(s), _) if !dirty => (s.clone(), muted),
            (Status::Info(s), _) if self.rows.is_empty() => (s.clone(), muted),
            _ if dirty => ("Unsaved changes.".to_string(), muted),
            _ => (String::new(), muted),
        };

        let import_panel = self.import.clone().map(|list| self.render_import(&list, cx));

        v_flex()
            .size_full()
            .p_4()
            .gap_3()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                v_flex()
                    .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("Minecraft exporter servers"))
                    .child(div().text_sm().text_color(muted).child(self.path.display().to_string())),
            )
            .child(header)
            .child(div().id("rows").flex_1().min_h_0().overflow_y_scroll().child(rows))
            .children(import_panel)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(Button::new("add").outline().label("Add server").on_click(cx.listener(
                        |this, _, window, cx| {
                            this.add_row(None, window, cx);
                            this.status = Status::None;
                            cx.notify();
                        },
                    )))
                    .child(Button::new("import").outline().label("Import from Minecraft…").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.import = Some(import::discover());
                            cx.notify();
                        },
                    )))
                    .child(div().flex_1().text_sm().text_color(status_color).child(status_text))
                    .child(Button::new("save").primary().label("Save").on_click(cx.listener(|this, _, _, cx| this.save(cx)))),
            )
    }
}

fn main() {
    let path = std::env::args_os().nth(1).map(PathBuf::from).unwrap_or_else(mc_exporter_config::default_path);
    gpui_kit::application().run(move |cx| {
        gpui_kit::init(cx);
        let bounds = Bounds::centered(None, size(px(820.), px(520.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions { title: Some("Minecraft exporter servers".into()), ..Default::default() }),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| Editor::new(path, window, cx)))
            .detach_and_log_err(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
    });
}
