//! Desktop editor for the minecraft-exporter config file.
//!
//! It only reads and writes the TOML file; the exporter notices the change on
//! its next scrape. Usage: `minecraft-exporter-config [path/to/servers.toml]`.

mod style;

use std::path::PathBuf;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::*;
use gpui_kit::*;
use mc_exporter_config::import::{self, Installation};
use mc_exporter_config::{Config, Server, DEFAULT_PORT};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use style::{button, color, pill, Kind};

struct Row {
    id: usize,
    name: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    /// Whether to ask the server for the full player list (the Query protocol).
    query_on: bool,
    /// A query port from the config file that differs from the game port; kept as it is.
    query_custom: Option<u16>,
    _subscriptions: Vec<Subscription>,
}

enum Status {
    None,
    Info(String),
    Error(String),
}

/// The import dialog is two steps: pick an installation, then pick its servers.
#[derive(Clone)]
enum ImportStep {
    /// Choosing among the installations found on this computer.
    Pick(Vec<Installation>),
    /// Choosing which servers of one installation to add.
    Servers(Installation),
}

struct Editor {
    path: PathBuf,
    rows: Vec<Row>,
    next_id: usize,
    /// What is on disk, to tell whether there are unsaved changes.
    saved: Config,
    status: Status,
    /// The import dialog's current step; `None` when it is closed.
    import: Option<ImportStep>,
    /// A problem with the folder picked in the import dialog, shown inside it.
    import_error: Option<String>,
    /// Id of the row shown in the detail pane.
    selected: Option<usize>,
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
        // The theme is (re)loaded when a window opens, so the palette is applied here.
        style::apply(cx);
        let mut this = Editor { path, rows: Vec::new(), next_id: 0, saved: saved.clone(), status, import: None, import_error: None, selected: None };
        for server in &saved.servers {
            this.add_row(Some(server), window, cx);
        }
        this.selected = this.rows.first().map(|r| r.id);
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
        let query_on = server.is_some_and(|s| s.query_port.is_some());
        let query_custom = server.and_then(|s| s.query_port.filter(|q| *q != s.port));
        self.rows.push(Row { id: self.next_id, name, host, port, query_on, query_custom, _subscriptions: subscriptions });
        self.selected = Some(self.next_id);
        self.next_id += 1;
    }

    /// Adds an empty server, shows it and puts the cursor in its name field.
    fn add_blank(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.add_row(None, window, cx);
        self.status = Status::None;
        if let Some(row) = self.rows.last() {
            row.name.update(cx, |state, cx| state.focus(window, cx));
        }
        cx.notify();
    }

    fn remove(&mut self, id: usize, cx: &mut Context<Self>) {
        let Some(index) = self.rows.iter().position(|r| r.id == id) else { return };
        self.rows.remove(index);
        // Keep a neighbour selected so the detail pane does not go blank.
        self.selected = self.rows.get(index).or(self.rows.last()).map(|r| r.id);
        cx.notify();
    }

    fn close_import(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.import = None;
        self.import_error = None;
        cx.notify();
    }

    fn open_import(&mut self, cx: &mut Context<Self>) {
        self.import = Some(ImportStep::Pick(import::discover()));
        self.import_error = None;
        cx.notify();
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
            let query_port = row.query_on.then(|| row.query_custom.unwrap_or(port));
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
                if this.import.is_none() {
                    return; // the dialog was closed while the folder picker was open
                }
                match import::read_installation(&dir) {
                    Ok(inst) if inst.servers.is_empty() => {
                        this.import_error = Some(format!("{} has no saved servers.", dir.display()));
                    }
                    Ok(inst) => {
                        this.import = Some(ImportStep::Servers(inst));
                        this.import_error = None;
                    }
                    Err(e) => this.import_error = Some(format!("{}: {e}", dir.display())),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The import dialog: a card over a dimmed window, one step at a time.
    fn render_import(&self, step: &ImportStep, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = color(style::TEXT_MUTED);
        let soft = color(style::TEXT_SOFT);
        let line = color(style::BORDER);
        let row = || h_flex().gap_3().items_center().px(px(18.)).py_3().border_t_1().border_color(line);
        let note = |text: &'static str| row().py_5().text_color(muted).child(text);
        let home = std::env::var("HOME").unwrap_or_default();
        let short = |path: &std::path::Path| {
            let full = path.display().to_string();
            match full.strip_prefix(&home) {
                Some(rest) if !home.is_empty() && rest.starts_with('/') => format!("~{rest}"),
                _ => full,
            }
        };

        let mut list = v_flex();
        let (step_label, title, path, intro) = match step {
            ImportStep::Pick(installations) => {
                for (n, inst) in installations.iter().enumerate() {
                    let count = match inst.servers.len() {
                        1 => "1 server".to_string(),
                        n => format!("{n} servers"),
                    };
                    let chosen = inst.clone();
                    list = list.child(
                        row()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(2.))
                                    .child(div().font_weight(FontWeight::SEMIBOLD).child(inst.name.clone()))
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .font_family(style::mono(cx))
                                            .text_color(soft)
                                            .child(short(&inst.path)),
                                    ),
                            )
                            .child(div().flex_none().text_size(px(12.)).text_color(muted).child(count))
                            .child(button(("choose", n), "Choose", Kind::Accent, cx).on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.import = Some(ImportStep::Servers(chosen.clone()));
                                    this.import_error = None;
                                    cx.notify();
                                },
                            ))),
                    );
                }
                if installations.is_empty() {
                    list = list.child(note("No installations with saved servers were found. Browse to the installation folder instead."));
                }
                (
                    "Import from Minecraft · step 1 of 2",
                    "Choose an installation".to_string(),
                    None,
                    "Pick the Minecraft installation to import from. You choose which of its servers to add next.",
                )
            }
            ImportStep::Servers(inst) => {
                for (n, (server, listed)) in inst.to_servers().into_iter().zip(&inst.servers).enumerate() {
                    let present = self.has_server(&server, cx);
                    let address = format!("{}:{}", server.host, server.port);
                    let source = format!("In-game label: {}", listed.list_name);
                    list = list.child(
                        row()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(2.))
                                    .child(div().font_weight(FontWeight::SEMIBOLD).child(server.name.clone()))
                                    .child(
                                        h_flex()
                                            .gap_3()
                                            .text_size(px(12.))
                                            .child(div().font_family(style::mono(cx)).text_color(soft).child(address))
                                            .child(div().text_color(muted).child(source)),
                                    ),
                            )
                            .child(if present {
                                pill("In the list", style::INFO_TEXT, style::INFO_TINT).into_any_element()
                            } else {
                                button(("import", n), "Add", Kind::Accent, cx)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.add_row(Some(&server), window, cx);
                                        this.status = Status::None;
                                        cx.notify();
                                    }))
                                    .into_any_element()
                            }),
                    );
                }
                (
                    "Import from Minecraft · step 2 of 2",
                    inst.name.clone(),
                    Some(short(&inst.path)),
                    "Add the servers you want. Each is named after the installation, not only its label in the game.",
                )
            }
        };
        if let Some(error) = &self.import_error {
            list = list.child(row().text_size(px(13.)).text_color(color(style::DANGER)).child(error.clone()));
        }

        let mut heading = v_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(div().text_size(px(12.)).text_color(muted).child(step_label))
            .child(div().truncate().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).child(title));
        if let Some(path) = path {
            heading = heading.child(div().text_size(px(12.)).font_family(style::mono(cx)).text_color(soft).child(path));
        }
        heading = heading.child(div().text_size(px(13.)).text_color(soft).child(intro));

        let footer = h_flex().flex_none().gap_2().items_center().px(px(18.)).pt_3().pb_4().border_t_1().border_color(line);
        let footer = match step {
            ImportStep::Pick(_) => footer
                .child(button("browse", "Browse folder…", Kind::Secondary, cx).icon(IconName::FolderOpen).on_click(
                    cx.listener(|this, _, window, cx| this.browse_for_installation(window, cx)),
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(13.))
                        .text_color(muted)
                        .child("Not listed? Pick the installation folder yourself."),
                ),
            ImportStep::Servers(_) => footer
                .child(
                    button("back", "Other installation", Kind::Secondary, cx)
                        .icon(IconName::ChevronLeft)
                        .on_click(cx.listener(|this, _, _, cx| this.open_import(cx))),
                )
                .child(div().flex_1())
                .child(button("done-import", "Done", Kind::Primary, cx).on_click(cx.listener(Self::close_import))),
        };

        let dialog = v_flex()
            .w(px(640.))
            .max_w_full()
            .max_h_full()
            .bg(color(style::SURFACE))
            .border_1()
            .border_color(line)
            .rounded(px(16.))
            .shadow_lg()
            .overflow_hidden()
            .child(
                h_flex().flex_none().items_start().gap_2().pl(px(18.)).pr(px(10.)).pt_4().pb(px(14.)).child(heading).child(
                    Button::new("close-import")
                        .ghost()
                        .icon(IconName::Close)
                        .tooltip("Close")
                        .on_click(cx.listener(Self::close_import)),
                ),
            )
            .child(div().id("import-list").flex_1().min_h_0().overflow_y_scroll().child(list))
            .child(footer);

        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .p_6()
            .bg(gpui_kit::black().opacity(0.6))
            .child(dialog)
    }

    /// Left column: the list of servers and the actions that add one.
    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let text = |state: &Entity<InputState>| state.read(cx).value().trim().to_string();
        let mut list = v_flex().gap_2();
        for row in &self.rows {
            let id = row.id;
            let selected = self.selected == Some(id);
            let name = text(&row.name);
            let host = text(&row.host);
            let port = text(&row.port);
            let address = match (host.is_empty(), port.is_empty()) {
                (true, _) => "No host yet".to_string(),
                (false, true) => format!("{host}:{DEFAULT_PORT}"),
                (false, false) => format!("{host}:{port}"),
            };
            let has_query = row.query_on;
            let item = div()
                .id(("server", id))
                .flex()
                .flex_col()
                .justify_center()
                .gap(px(2.))
                .min_h(px(56.))
                .px_3()
                .py_2()
                .rounded(px(style::CARD_RADIUS))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.selected = Some(id);
                    cx.notify();
                }));
            let item = if selected {
                item.border_2().border_color(color(style::ACCENT)).bg(color(style::ACCENT_TINT)).text_color(color(style::ACCENT_TEXT))
            } else {
                item.border_1()
                    .border_color(color(style::BORDER_STRONG))
                    .hover(|s| s.bg(color(style::SURFACE_HOVER)))
            };
            let title = if name.is_empty() { "New server".to_string() } else { name };
            let mut heading = h_flex().gap_2().items_center().child(
                div().flex_1().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(title),
            );
            if has_query {
                heading = heading.child(pill("Query", style::INFO_TEXT, style::INFO_TINT));
            }
            list = list.child(item.child(heading).child(
                div()
                    .truncate()
                    .text_size(px(12.))
                    .font_family(style::mono(cx))
                    .text_color(color(style::TEXT_SOFT))
                    .child(address),
            ));
        }
        if self.rows.is_empty() {
            list = list.child(div().px_1().text_size(px(13.)).text_color(color(style::TEXT_MUTED)).child("Nothing here yet."));
        }

        v_flex()
            .flex_none()
            .w(px(280.))
            .h_full()
            .gap(px(14.))
            .px(px(14.))
            .pt_5()
            .pb(px(14.))
            .bg(color(style::SURFACE))
            .border_r_1()
            .border_color(color(style::BORDER))
            .child(
                h_flex()
                    .flex_none()
                    .gap_2()
                    .items_center()
                    .px_1()
                    .child(div().flex_1().text_size(px(22.)).font_weight(FontWeight::SEMIBOLD).child("Servers"))
                    .child(pill(self.rows.len().to_string(), style::INFO_TEXT, style::INFO_TINT)),
            )
            .child(div().id("server-list").flex_1().min_h_0().overflow_y_scroll().child(list))
            .child(
                v_flex()
                    .flex_none()
                    .gap_2()
                    .child(
                        button("add", "Add server", Kind::Secondary, cx)
                            .icon(IconName::Plus)
                            .on_click(cx.listener(|this, _, window, cx| this.add_blank(window, cx))),
                    )
                    .child(
                        button("import", "Import from Minecraft", Kind::Secondary, cx)
                            .icon(IconName::ArrowDown)
                            .on_click(cx.listener(|this, _, _, cx| this.open_import(cx))),
                    ),
            )
    }

    /// Right column: the selected server's fields, or the empty state.
    fn render_detail(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = color(style::TEXT_MUTED);
        let Some(row) = self.rows.iter().find(|r| Some(r.id) == self.selected) else {
            return v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .items_center()
                .justify_center()
                .gap(px(10.))
                .p_6()
                .child(
                    div()
                        .size(px(48.))
                        .rounded(px(style::CARD_RADIUS))
                        .bg(color(style::ACCENT_TINT))
                        .text_color(color(style::ACCENT_TEXT))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(Icon::new(IconName::HardDrive).size_6()),
                )
                .child(div().mt_1().text_size(px(22.)).font_weight(FontWeight::SEMIBOLD).child("No servers yet"))
                .child(div().max_w(px(420.)).text_center().text_color(color(style::TEXT_SOFT)).child(
                    "Add a server by hand, or import one from a Minecraft installation on this computer. The exporter starts watching it once you save.",
                ))
                .child(
                    h_flex()
                        .mt_2()
                        .gap_2()
                        .child(
                            button("empty-add", "Add server", Kind::Primary, cx)
                                .on_click(cx.listener(|this, _, window, cx| this.add_blank(window, cx))),
                        )
                        .child(
                            button("empty-import", "Import from Minecraft", Kind::Secondary, cx)
                                .on_click(cx.listener(|this, _, _, cx| this.open_import(cx))),
                        ),
                )
                .into_any_element();
        };

        let id = row.id;
        let name = row.name.read(cx).value().trim().to_string();
        let title = if name.is_empty() { "New server".to_string() } else { name };
        let query_hint = match row.query_custom.filter(|_| row.query_on) {
            Some(port) => format!("Uses query port {port} from the config file. The server needs enable-query=true."),
            None => "Off: only a sample of about 12 names. On: the server needs enable-query=true.".to_string(),
        };
        let field = |label: &'static str, state: &Entity<InputState>, hint: &'static str, mono: bool| {
            let input = div().child(Input::new(state).h_10().bg(color(style::SURFACE)));
            let input = if mono { input.font_family(style::mono(cx)) } else { input };
            v_flex()
                .gap_1()
                .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(color(style::TEXT_SOFT)).child(label))
                .child(input)
                .child(div().text_size(px(13.)).text_color(muted).child(hint))
        };

        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                div().id("detail").flex_1().min_h_0().overflow_y_scroll().child(
                    v_flex()
                        .gap(px(18.))
                        .px(px(28.))
                        .py_6()
                        .child(
                            v_flex()
                                .gap(px(2.))
                                .child(div().text_size(px(12.)).text_color(muted).child("Server"))
                                .child(div().truncate().text_size(px(26.)).font_weight(FontWeight::SEMIBOLD).child(title)),
                        )
                        .child(field("Name", &row.name, "Shown as the server label in Prometheus and Grafana.", false))
                        .child(field("Host", &row.host, "IP address or hostname of the Minecraft server.", true))
                        .child(
                            h_flex()
                                .gap_4()
                                .items_start()
                                .child(field("Port", &row.port, "The game port. Default 25565.", true).flex_1().min_w_0())
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_size(px(13.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(color(style::TEXT_SOFT))
                                                .child("Player names"),
                                        )
                                        .child(
                                            h_flex().h_10().items_center().child(
                                                Checkbox::new("query")
                                                    .label("Get the full list with query")
                                                    .checked(row.query_on)
                                                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                                        if let Some(row) = this.rows.iter_mut().find(|r| r.id == id) {
                                                            row.query_on = *checked;
                                                        }
                                                        cx.notify();
                                                    })),
                                            ),
                                        )
                                        .child(div().text_size(px(13.)).text_color(muted).child(query_hint)),
                                ),
                        ),
                ),
            )
            .child(
                h_flex().flex_none().px(px(28.)).pb_5().child(
                    button("remove", "Remove server", Kind::Danger, cx)
                        .icon(IconName::Delete)
                        .on_click(cx.listener(move |this, _, _, cx| this.remove(id, cx))),
                ),
            )
            .into_any_element()
    }
}

impl Render for Editor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.collect(cx);
        let dirty = current.as_ref().map(|c| *c != self.saved).unwrap_or(true);

        let (status_text, status_color) = match (&self.status, &current) {
            (Status::Error(e), _) => (e.clone(), style::DANGER),
            (_, Err(e)) if dirty => (e.clone(), style::DANGER),
            (Status::Info(s), _) if !dirty => (s.clone(), style::ACCENT_TEXT),
            (Status::Info(s), _) if self.rows.is_empty() => (s.clone(), style::TEXT_MUTED),
            _ if dirty => ("Unsaved changes".to_string(), style::WARN_TEXT),
            _ => (String::new(), style::TEXT_MUTED),
        };
        let mut status = h_flex().flex_none().gap_2().items_center().text_size(px(13.)).text_color(color(status_color));
        if !status_text.is_empty() {
            status = status.child(div().flex_none().size(px(8.)).rounded_full().bg(color(status_color))).child(status_text);
        }

        let import_dialog = self.import.clone().map(|step| self.render_import(&step, cx));

        v_flex()
            .relative()
            .size_full()
            .bg(color(style::GROUND))
            .text_color(color(style::TEXT))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .child(self.render_sidebar(cx))
                    .child(self.render_detail(cx)),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap_3()
                    .items_center()
                    .px_5()
                    .py_3()
                    .border_t_1()
                    .border_color(color(style::BORDER))
                    .bg(color(style::SURFACE))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .font_family(style::mono(cx))
                            .text_color(color(style::TEXT_MUTED))
                            .child(self.path.display().to_string()),
                    )
                    .child(status)
                    .child(button("save", "Save", Kind::Primary, cx).on_click(cx.listener(|this, _, _, cx| this.save(cx)))),
            )
            .children(import_dialog)
    }
}

fn main() {
    let path = std::env::args_os().nth(1).map(PathBuf::from).unwrap_or_else(mc_exporter_config::default_path);
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(move |cx| {
        gpui_kit::init(cx);
        style::apply(cx);
        let bounds = Bounds::centered(None, size(px(1000.), px(660.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions { title: Some("Minecraft exporter".into()), ..Default::default() }),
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
