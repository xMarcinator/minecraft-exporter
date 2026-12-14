//! Desktop editor for the minecraft-exporter config file.
//!
//! It only reads and writes the TOML file; the exporter notices the change on
//! its next scrape. Usage: `minecraft-exporter-config [path/to/servers.toml]`.

mod style;

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::*;
use gpui_kit::*;
use mc_exporter_config::import::{self, Installation};
use mc_exporter_config::probe::{probe, Probe};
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
    /// Whether query uses its own port instead of the game port.
    query_custom: bool,
    query_port: Entity<InputState>,
    /// The last "Test connection" for this row.
    test: Test,
    /// Counts tests started, so a late answer to an older test is dropped.
    test_run: u64,
    _subscriptions: Vec<Subscription>,
}

enum Test {
    None,
    Running,
    Done(Probe),
}

/// What is wrong with one row, per field.
#[derive(Default)]
struct Problems {
    name: Option<String>,
    host: Option<String>,
    port: Option<String>,
    query: Option<String>,
}

impl Problems {
    fn any(&self) -> bool {
        self.name.is_some() || self.host.is_some() || self.port.is_some() || self.query.is_some()
    }
}

fn parse_port(text: &str) -> Option<u16> {
    text.parse().ok().filter(|p| *p != 0)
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
    /// True while asking what to do with unsaved changes before closing.
    confirm_close: bool,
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
        let mut this = Editor { path, rows: Vec::new(), next_id: 0, saved: saved.clone(), status, import: None, import_error: None, selected: None, confirm_close: false };
        for server in &saved.servers {
            this.add_row(Some(server), window, cx);
        }
        this.selected = this.rows.first().map(|r| r.id);

        // Closing with unsaved changes asks first.
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            weak.update(cx, |this, cx| {
                if !this.is_dirty(cx) {
                    return true;
                }
                this.confirm_close = true;
                this.import = None;
                cx.notify();
                false
            })
            .unwrap_or(true)
        });
        this
    }

    fn is_dirty(&self, cx: &App) -> bool {
        self.collect(cx).map(|c| c != self.saved).unwrap_or(true)
    }

    fn add_row(&mut self, server: Option<&Server>, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.next_id;
        let mut field = |placeholder: &'static str, value: String, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(value))
        };
        let name = field("Name shown in Grafana", server.map(|s| s.name.clone()).unwrap_or_default(), cx);
        let host = field("IP or hostname", server.map(|s| s.host.clone()).unwrap_or_default(), cx);
        let port = field("25565", server.filter(|s| s.port != DEFAULT_PORT).map(|s| s.port.to_string()).unwrap_or_default(), cx);
        let query_on = server.is_some_and(|s| s.query_port.is_some());
        let custom = server.and_then(|s| s.query_port.filter(|q| *q != s.port));
        let query_port = field("Same as the game port", custom.map(|p| p.to_string()).unwrap_or_default(), cx);

        // Enter moves on to the next field; any edit refreshes the view and drops a stale test result.
        let order = [name.clone(), host.clone(), port.clone(), query_port.clone()];
        let mut subscriptions = Vec::new();
        for (i, state) in order.iter().enumerate() {
            let next = order.get(i + 1).filter(|_| i < 2).cloned();
            subscriptions.push(cx.subscribe_in(state, window, move |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    if let Some(row) = this.rows.iter_mut().find(|r| r.id == id) {
                        row.test = Test::None;
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    if let Some(next) = &next {
                        next.update(cx, |state, cx| state.focus(window, cx));
                    }
                }
                _ => {}
            }));
        }
        self.rows.push(Row {
            id,
            name,
            host,
            port,
            query_on,
            query_custom: custom.is_some(),
            query_port,
            test: Test::None,
            test_run: 0,
            _subscriptions: subscriptions,
        });
        self.selected = Some(id);
        self.next_id += 1;
    }

    fn select(&mut self, id: usize, cx: &mut Context<Self>) {
        if self.selected != Some(id) {
            for row in &mut self.rows {
                row.test = Test::None;
            }
        }
        self.selected = Some(id);
        cx.notify();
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

    /// One row as typed. Fields that do not parse fall back to their defaults; see [`Self::problems`].
    fn server_of(&self, row: &Row, cx: &App) -> Server {
        let text = |state: &Entity<InputState>| state.read(cx).value().trim().to_string();
        let port = match text(&row.port).as_str() {
            "" => DEFAULT_PORT,
            p => parse_port(p).unwrap_or(DEFAULT_PORT),
        };
        let query_port = row.query_on.then(|| match text(&row.query_port).as_str() {
            p if row.query_custom && !p.is_empty() => parse_port(p).unwrap_or(port),
            _ => port,
        });
        Server { name: text(&row.name), host: text(&row.host), port, query_port }
    }

    /// What is wrong with each row, by row id. Rows without problems are left out.
    fn problems(&self, cx: &App) -> HashMap<usize, Problems> {
        let text = |state: &Entity<InputState>| state.read(cx).value().trim().to_string();
        let mut names: HashMap<String, usize> = HashMap::new();
        for row in &self.rows {
            *names.entry(text(&row.name)).or_default() += 1;
        }
        let mut out = HashMap::new();
        for row in &self.rows {
            let (name, host, port, query) = (text(&row.name), text(&row.host), text(&row.port), text(&row.query_port));
            let mut p = Problems::default();
            if name.is_empty() {
                p.name = Some("Give the server a name.".into());
            } else if names[&name] > 1 {
                p.name = Some("Another server already has this name.".into());
            }
            if host.is_empty() {
                p.host = Some("Enter the server's IP address or hostname.".into());
            } else if host.chars().any(char::is_whitespace) {
                p.host = Some("A host cannot contain spaces.".into());
            }
            if !port.is_empty() && parse_port(&port).is_none() {
                p.port = Some("Use a number from 1 to 65535.".into());
            }
            if row.query_on && row.query_custom && !query.is_empty() && parse_port(&query).is_none() {
                p.query = Some("Use a number from 1 to 65535.".into());
            }
            if p.any() {
                out.insert(row.id, p);
            }
        }
        out
    }

    /// The config as currently typed, or what is wrong with it.
    fn collect(&self, cx: &App) -> Result<Config, String> {
        let problems = self.problems(cx);
        for (i, row) in self.rows.iter().enumerate() {
            let Some(p) = problems.get(&row.id) else { continue };
            let name = row.name.read(cx).value().trim().to_string();
            let label = if name.is_empty() { format!("Server {}", i + 1) } else { name };
            let (field, message) = [("name", &p.name), ("host", &p.host), ("port", &p.port), ("query port", &p.query)]
                .into_iter()
                .find_map(|(f, m)| m.as_ref().map(|m| (f, m)))
                .expect("a listed row has a problem");
            return Err(format!("{label}, {field}: {message}"));
        }
        let cfg = Config { servers: self.rows.iter().map(|row| self.server_of(row, cx)).collect() };
        cfg.validate()?;
        Ok(cfg)
    }

    /// Pings the server as typed, off the UI thread, and shows what it answered.
    fn test_connection(&mut self, id: usize, cx: &mut Context<Self>) {
        let Some(index) = self.rows.iter().position(|r| r.id == id) else { return };
        let server = self.server_of(&self.rows[index], cx);
        let row = &mut self.rows[index];
        row.test_run += 1;
        row.test = Test::Running;
        let run = row.test_run;
        let task = cx.background_spawn(async move { probe(&server, Duration::from_secs(3)) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                if let Some(row) = this.rows.iter_mut().find(|r| r.id == id) {
                    if row.test_run == run && matches!(row.test, Test::Running) {
                        row.test = Test::Done(result);
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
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

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        if key.key == "s" && (key.modifiers.control || key.modifiers.platform) {
            self.save(cx);
        } else if key.key == "escape" && (self.confirm_close || self.import.is_some()) {
            self.confirm_close = false;
            self.import = None;
            self.import_error = None;
            cx.notify();
        }
    }

    /// The question asked when the window is closed with unsaved changes.
    fn render_confirm_close(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let dialog = v_flex()
            .w(px(460.))
            .max_w_full()
            .gap_2()
            .p(px(18.))
            .bg(color(style::SURFACE))
            .border_1()
            .border_color(color(style::BORDER))
            .rounded(px(16.))
            .shadow_lg()
            .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).child("Save your changes?"))
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(color(style::TEXT_SOFT))
                    .child("The server list has changes that are not saved yet. Closing without saving loses them."),
            )
            .child(
                h_flex()
                    .mt_3()
                    .gap_2()
                    .child(button("close-discard", "Discard changes", Kind::Danger, cx).on_click(cx.listener(
                        |_, _, window, _| window.remove_window(),
                    )))
                    .child(div().flex_1())
                    .child(button("close-cancel", "Cancel", Kind::Secondary, cx).on_click(cx.listener(|this, _, _, cx| {
                        this.confirm_close = false;
                        cx.notify();
                    })))
                    .child(button("close-save", "Save and close", Kind::Primary, cx).on_click(cx.listener(
                        |this, _, window, cx| {
                            this.save(cx);
                            this.confirm_close = false;
                            // A failed save stays open and shows why.
                            if !this.is_dirty(cx) && !matches!(this.status, Status::Error(_)) {
                                window.remove_window();
                            }
                        },
                    ))),
            );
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
    fn render_sidebar(&self, problems: &HashMap<usize, Problems>, cx: &mut Context<Self>) -> impl IntoElement {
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
                .on_click(cx.listener(move |this, _, _, cx| this.select(id, cx)));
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
            if problems.contains_key(&id) {
                heading = heading.child(div().flex_none().size(px(8.)).rounded_full().bg(color(style::DANGER)));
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
    fn render_detail(&self, problems: &HashMap<usize, Problems>, cx: &mut Context<Self>) -> AnyElement {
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
        let none = Problems::default();
        let problem = problems.get(&id).unwrap_or(&none);
        let label = |text: &'static str| {
            div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(color(style::TEXT_SOFT)).child(text)
        };
        let field = |title: &'static str, state: &Entity<InputState>, hint: &'static str, error: &Option<String>, mono: bool| {
            let input = Input::new(state).h_10().bg(color(style::SURFACE));
            let input = match error {
                Some(_) => div().rounded(px(style::RADIUS)).border_1().border_color(color(style::DANGER)).child(input),
                None => div().child(input),
            };
            let input = if mono { input.font_family(style::mono(cx)) } else { input };
            let below = match error {
                Some(e) => div().text_size(px(13.)).text_color(color(style::DANGER)).child(e.clone()),
                None => div().text_size(px(13.)).text_color(muted).child(hint),
            };
            v_flex().gap_1().child(label(title)).child(input).child(below)
        };

        let mut query = v_flex().flex_1().min_w_0().gap_1().child(label("Player names")).child(
            h_flex().h_10().items_center().child(
                Checkbox::new("query")
                    .label("Get the full list with query")
                    .checked(row.query_on)
                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                        if let Some(row) = this.rows.iter_mut().find(|r| r.id == id) {
                            row.query_on = *checked;
                            row.test = Test::None;
                        }
                        cx.notify();
                    })),
            ),
        );
        query = query.child(
            div()
                .text_size(px(13.))
                .text_color(muted)
                .child("Off: only a sample of about 12 names. On: the server needs enable-query=true."),
        );
        if row.query_on {
            query = query.child(
                h_flex().mt_1().h_8().items_center().child(
                    Checkbox::new("query-custom")
                        .label("Use a different query port")
                        .checked(row.query_custom)
                        .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                            if let Some(row) = this.rows.iter_mut().find(|r| r.id == id) {
                                row.query_custom = *checked;
                                row.test = Test::None;
                                if *checked {
                                    row.query_port.update(cx, |state, cx| state.focus(window, cx));
                                }
                            }
                            cx.notify();
                        })),
                ),
            );
            if row.query_custom {
                query = query.child(field(
                    "Query port",
                    &row.query_port,
                    "Leave empty to use the game port.",
                    &problem.query,
                    true,
                ));
            }
        }

        // The result of "Test connection".
        let result = match &row.test {
            Test::None => None,
            Test::Running => Some((style::TEXT_MUTED, "Testing…".to_string(), Vec::new())),
            Test::Done(p) => Some(match &p.status {
                None => (
                    style::DANGER,
                    "No answer".to_string(),
                    vec![format!(
                        "{}:{} did not answer the status ping: {}",
                        p.endpoint.0,
                        p.endpoint.1,
                        p.error.clone().unwrap_or_default()
                    )],
                ),
                Some(st) => {
                    let mut lines = vec![format!(
                        "{} of {} players · version {} · {} ms",
                        st.online,
                        st.max,
                        if st.version.is_empty() { "unknown" } else { st.version.as_str() },
                        st.latency.as_millis()
                    )];
                    let typed = self.server_of(row, cx);
                    if (p.endpoint.0.as_str(), p.endpoint.1) != (typed.host.as_str(), typed.port) {
                        lines.push(format!("Its DNS record points to {}:{}.", p.endpoint.0, p.endpoint.1));
                    }
                    if row.query_on {
                        lines.push(match &p.query_error {
                            None => format!("Query works: {} player names received.", st.players.len()),
                            Some(e) => format!("Query did not answer ({e}). Only the sample of names is available."),
                        });
                    }
                    let tone = if row.query_on && p.query_error.is_some() { style::WARN_TEXT } else { style::ACCENT_TEXT };
                    (tone, "Online".to_string(), lines)
                }
            }),
        };
        let result = result.map(|(tone, title, lines)| {
            let mut body = v_flex().flex_1().min_w_0().gap(px(2.)).child(
                div().font_weight(FontWeight::SEMIBOLD).text_color(color(tone)).child(title),
            );
            for line in lines {
                body = body.child(div().text_size(px(13.)).text_color(color(style::TEXT_SOFT)).child(line));
            }
            h_flex()
                .gap_3()
                .items_start()
                .px_4()
                .py_3()
                .rounded(px(style::CARD_RADIUS))
                .border_1()
                .border_color(color(style::BORDER))
                .bg(color(style::SURFACE))
                .child(div().flex_none().mt(px(6.)).size(px(8.)).rounded_full().bg(color(tone)))
                .child(body)
        });
        let can_test = problem.host.is_none() && problem.port.is_none() && problem.query.is_none();
        let testing = matches!(row.test, Test::Running);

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
                        .child(field("Name", &row.name, "Shown as the server label in Prometheus and Grafana.", &problem.name, false))
                        .child(field("Host", &row.host, "IP address or hostname of the Minecraft server.", &problem.host, true))
                        .child(
                            h_flex()
                                .gap_4()
                                .items_start()
                                .child(
                                    field("Port", &row.port, "The game port. Default 25565.", &problem.port, true)
                                        .flex_1()
                                        .min_w_0(),
                                )
                                .child(query),
                        )
                        .children(result),
                ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap_2()
                    .px(px(28.))
                    .pb_5()
                    .child(
                        button("remove", "Remove server", Kind::Danger, cx)
                            .icon(IconName::Delete)
                            .on_click(cx.listener(move |this, _, _, cx| this.remove(id, cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        button("test", if testing { "Testing…" } else { "Test connection" }, Kind::Secondary, cx)
                            .disabled(testing || !can_test)
                            .on_click(cx.listener(move |this, _, _, cx| this.test_connection(id, cx))),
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

        let problems = self.problems(cx);
        let import_dialog = self.import.clone().map(|step| self.render_import(&step, cx));
        let close_dialog = self.confirm_close.then(|| self.render_confirm_close(cx));

        v_flex()
            .relative()
            .size_full()
            .bg(color(style::GROUND))
            .text_color(color(style::TEXT))
            .on_key_down(cx.listener(Self::key_down))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .child(self.render_sidebar(&problems, cx))
                    .child(self.render_detail(&problems, cx)),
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
            .children(close_dialog)
    }
}

fn main() {
    let path = std::env::args_os().nth(1).map(PathBuf::from).unwrap_or_else(mc_exporter_config::default_path);
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(move |cx| {
        gpui_kit::init(cx);
        // IBM Plex ships inside the binary so the editor looks the same everywhere.
        cx.text_system()
            .add_fonts(vec![
                Cow::Borrowed(include_bytes!("../assets/fonts/IBMPlexSans-Regular.ttf").as_slice()),
                Cow::Borrowed(include_bytes!("../assets/fonts/IBMPlexSans-Medium.ttf").as_slice()),
                Cow::Borrowed(include_bytes!("../assets/fonts/IBMPlexSans-SemiBold.ttf").as_slice()),
                Cow::Borrowed(include_bytes!("../assets/fonts/IBMPlexMono-Regular.ttf").as_slice()),
                Cow::Borrowed(include_bytes!("../assets/fonts/IBMPlexMono-Medium.ttf").as_slice()),
            ])
            .expect("bundled fonts load");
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
