use crate::api::{Client, Credentials, DEFAULT_BASE_URL};
use crate::config::{self, Settings};
use crate::lint::{self, Issue};
use crate::model::{self, Config, FILE_NAME, Live};
use crate::plan::{self, Applied, Plan, Step};
use crate::theme::{self, Role, chip, dialog, field_label};
use eframe::egui::{self, Color32, CornerRadius, Margin, RichText};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const STARTER: &str = "# 1Claw access as code. Agents are referenced by name.
#   claw-plan plan    what would change
#   claw-plan apply   make it so
vaults:
  production:
    policies:
      - agent: deploy-bot
        path: db/**
        allow: [read]

agents:
  deploy-bot:
    vaults: [production]
";

#[derive(Clone, Copy, PartialEq)]
pub enum Tab {
    Plan,
    Access,
    Log,
}

pub enum Msg {
    Connected(Result<Client, String>),
    Live(Result<Live, String>),
    Imported(Result<Live, String>),
    Step(Step),
    Applied(Applied),
    Info(String),
}

pub struct Toast {
    pub text: String,
    pub error: bool,
    pub at: Instant,
}

pub struct Account {
    pub open: bool,
    pub key: String,
    pub error: Option<String>,
    pub busy: bool,
}

#[derive(Default)]
pub struct Browse {
    pub open: bool,
    pub dir: PathBuf,
    pub input: String,
}

pub struct App {
    pub settings: Settings,
    pub client: Option<Arc<Mutex<Client>>>,
    pub account: Account,
    pub tx: Sender<Msg>,
    rx: Receiver<Msg>,
    pub ctx: egui::Context,
    pub busy: usize,

    pub file: Option<PathBuf>,
    pub text: String,
    pub saved: String,
    /// text the lint/plan below were made from
    checked: Option<String>,
    pub cfg: Option<Config>,
    pub issues: Vec<Issue>,
    pub live: Option<Live>,
    pub fetched_at: Option<chrono::DateTime<chrono::Local>>,
    pub plan: Option<Plan>,

    pub tab: Tab,
    pub log: Vec<Step>,
    pub log_summary: Option<String>,
    pub applying: bool,
    pub confirm_apply: bool,
    pub confirm_import: bool,
    pub keys: Vec<(String, String)>,
    pub keys_path: String,
    pub browse: Browse,
    pub jump_to: Option<usize>,
    pub toast: Option<Toast>,
    sized: bool,
}

impl App {
    pub fn new(cc: &eframe::CreationContext) -> Self {
        let settings = Settings::load();
        theme::apply(&cc.egui_ctx, settings.seed, settings.dark);
        let (tx, rx) = channel();
        let mut app = Self {
            settings,
            client: None,
            account: Account { open: false, key: String::new(), error: None, busy: false },
            tx,
            rx,
            ctx: cc.egui_ctx.clone(),
            busy: 0,
            file: None,
            text: STARTER.into(),
            saved: String::new(),
            checked: None,
            cfg: None,
            issues: vec![],
            live: None,
            fetched_at: None,
            plan: None,
            tab: Tab::Plan,
            log: vec![],
            log_summary: None,
            applying: false,
            confirm_apply: false,
            confirm_import: false,
            keys: vec![],
            keys_path: String::new(),
            browse: Browse::default(),
            jump_to: None,
            toast: None,
            sized: false,
        };
        // a file or repo folder on the command line, else the last file
        let start = std::env::args().nth(1).map(|a| crate::cli::resolve(Some(&a))).or_else(|| app.settings.recent.first().map(PathBuf::from)).filter(|p| p.exists());
        if let Some(p) = start {
            app.open(p);
        }
        let env_key = std::env::var("ONECLAW_API_KEY").ok().filter(|k| !k.trim().is_empty());
        match env_key.or_else(|| (app.settings.remember && !app.settings.api_key.is_empty()).then(|| app.settings.api_key.clone())) {
            Some(k) => app.connect(k, false),
            None => app.account.open = true,
        }
        app
    }

    pub fn info(&mut self, t: impl Into<String>) {
        self.toast = Some(Toast { text: t.into(), error: false, at: Instant::now() });
    }

    pub fn error(&mut self, t: impl Into<String>) {
        self.toast = Some(Toast { text: t.into(), error: true, at: Instant::now() });
    }

    pub fn base_url(&self) -> String {
        std::env::var("ONECLAW_BASE_URL").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| {
            let b = self.settings.base_url.trim();
            if b.is_empty() { DEFAULT_BASE_URL.into() } else { b.to_string() }
        })
    }

    pub fn dirty(&self) -> bool {
        self.text != self.saved
    }

    pub fn file_label(&self) -> String {
        self.file.as_ref().map(|p| config::pretty(p)).unwrap_or_else(|| format!("untitled {FILE_NAME}"))
    }

    // --- file ---

    pub fn open(&mut self, p: PathBuf) {
        let p = if p.is_dir() { crate::cli::resolve(p.to_str()) } else { p };
        match std::fs::read_to_string(&p) {
            Ok(t) => {
                self.text = t.clone();
                self.saved = t;
            }
            Err(_) if !p.exists() => {
                // new file: start from the template, saving creates it
                self.text = STARTER.into();
                self.saved = String::new();
            }
            Err(e) => {
                self.error(format!("{}: {e}", config::pretty(&p)));
                return;
            }
        }
        self.settings.remember_file(&p);
        self.file = Some(p);
        self.checked = None;
    }

    pub fn save(&mut self) {
        let Some(p) = self.file.clone() else {
            self.browse_open();
            return;
        };
        match std::fs::write(&p, &self.text) {
            Ok(_) => {
                self.saved = self.text.clone();
                self.info(format!("Saved {}", config::pretty(&p)));
            }
            Err(e) => self.error(format!("couldn't save: {e}")),
        }
    }

    pub fn browse_open(&mut self) {
        let dir = self
            .file
            .as_ref()
            .and_then(|f| f.parent().map(|p| p.to_path_buf()))
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        self.browse = Browse { open: true, input: config::pretty(&dir.join(FILE_NAME)), dir };
    }

    /// lint + plan again when the text changed (both are cheap, no network)
    fn recheck(&mut self) {
        if self.checked.as_deref() == Some(self.text.as_str()) {
            return;
        }
        let (cfg, issues) = lint::check(&self.text, chrono::Utc::now());
        self.issues = issues;
        if cfg.is_some() {
            self.cfg = cfg;
        }
        self.replan();
        self.checked = Some(self.text.clone());
    }

    fn replan(&mut self) {
        self.plan = match (&self.cfg, &self.live) {
            (Some(c), Some(l)) if !lint::has_errors(&self.issues) => Some(plan::plan(c, l)),
            _ => None,
        };
    }

    // --- 1Claw ---

    pub fn connect(&mut self, key: String, from_form: bool) {
        if from_form {
            self.settings.api_key = if self.settings.remember { key.trim().to_string() } else { String::new() };
            self.settings.save();
        }
        self.account.busy = true;
        self.account.error = None;
        let creds = Credentials::new(&self.base_url(), &key);
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let mut c = Client::new(creds);
            let _ = tx.send(Msg::Connected(c.login().map(|_| c)));
            ctx.request_repaint();
        });
    }

    pub fn bg(&mut self, f: impl FnOnce(&mut Client, &Sender<Msg>) -> Vec<Msg> + Send + 'static) {
        let Some(c) = self.client.clone() else {
            self.account.open = true;
            return;
        };
        self.busy += 1;
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let msgs = f(&mut c.lock().unwrap(), &tx);
            for m in msgs {
                let _ = tx.send(m);
            }
            let _ = tx.send(Msg::Info(String::new()));
            ctx.request_repaint();
        });
    }

    pub fn refresh(&mut self) {
        self.bg(|c, _| vec![Msg::Live(plan::fetch(c))]);
    }

    pub fn import(&mut self) {
        self.confirm_import = false;
        self.bg(|c, _| vec![Msg::Imported(plan::fetch(c))]);
    }

    pub fn apply(&mut self) {
        self.confirm_apply = false;
        let (Some(p), Some(live)) = (self.plan.clone(), self.live.clone()) else { return };
        self.applying = true;
        self.log.clear();
        self.log_summary = None;
        self.tab = Tab::Log;
        let ctx = self.ctx.clone();
        self.bg(move |c, tx| {
            let done = plan::apply(c, &p, &live, &mut |s| {
                let _ = tx.send(Msg::Step(s.clone()));
                ctx.request_repaint();
            });
            // look again so the plan shows what's left (queued changes, failures)
            let after = plan::fetch(c);
            vec![Msg::Applied(done), Msg::Live(after)]
        });
    }

    fn handle(&mut self, m: Msg) {
        match m {
            Msg::Connected(Ok(c)) => {
                self.client = Some(Arc::new(Mutex::new(c)));
                self.account = Account { open: false, key: String::new(), error: None, busy: false };
                self.refresh();
            }
            Msg::Connected(Err(e)) => {
                self.account.busy = false;
                self.account.error = Some(e);
                self.account.open = true;
            }
            Msg::Live(Ok(l)) => {
                self.live = Some(l);
                self.fetched_at = Some(chrono::Local::now());
                self.replan();
            }
            Msg::Live(Err(e)) => self.error(format!("couldn't read the org: {e}")),
            Msg::Imported(Ok(l)) => {
                self.text = format!("{}{}", model::HEADER, model::import(&l).to_yaml());
                self.live = Some(l);
                self.fetched_at = Some(chrono::Local::now());
                self.checked = None;
                self.info("Imported the live org into the editor, save to keep it");
            }
            Msg::Imported(Err(e)) => self.error(format!("import failed: {e}")),
            Msg::Step(s) => self.log.push(s),
            Msg::Applied(a) => {
                self.applying = false;
                self.log_summary = Some(a.summary());
                if a.failed() {
                    self.error(a.summary());
                } else {
                    self.info(a.summary());
                }
                if !a.keys.is_empty() {
                    self.keys = a.keys;
                    self.keys_path = self.file.as_ref().and_then(|f| f.parent()).map(|d| config::pretty(&d.join("agent-keys.env"))).unwrap_or_default();
                }
            }
            Msg::Info(s) if s.is_empty() => self.busy = self.busy.saturating_sub(1),
            Msg::Info(s) => self.info(s),
        }
    }

    // --- chrome ---

    fn top_bar(&mut self, ctx: &egui::Context) {
        let sc = theme::scheme(ctx);
        egui::TopBottomPanel::top("top")
            .show_separator_line(false)
            .exact_height(60.0)
            .frame(sc.panel(sc.surface_container_low).inner_margin(Margin::symmetric(16, 0)))
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    theme::icon_tile(ui, &sc, "⚖", 36.0);
                    ui.label(RichText::new("Claw Plan").size(19.0).color(sc.on_surface));
                    ui.label(RichText::new("for 1Claw").color(sc.on_surface_variant));
                    ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 40.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.menu_button(RichText::new("🎨").size(16.0).color(sc.on_surface_variant), |ui| self.palette_menu(ui, ctx));
                        if self.client.is_some() {
                            let b = egui::Button::new(RichText::new("✔  1Claw connected").color(sc.on_success_container))
                                .fill(sc.success_container)
                                .corner_radius(CornerRadius::same(18))
                                .min_size(egui::vec2(0.0, 34.0));
                            if ui.add(b).clicked() {
                                self.account.open = true;
                            }
                        } else if ui.add(sc.filled("🔑  Connect 1Claw").min_size(egui::vec2(0.0, 36.0))).clicked() {
                            self.account.open = true;
                        }
                        if self.busy > 0 || self.account.busy {
                            ui.add(egui::Spinner::new().color(sc.primary));
                        }
                    });
                });
            });
    }

    fn palette_menu(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let sc = theme::scheme(ctx);
        ui.label(RichText::new("Color").small().color(sc.on_surface_variant));
        ui.horizontal(|ui| {
            let mine = [0x3F, 0x51, 0xB5];
            for (seed, name) in std::iter::once((&mine, "Indigo")).chain(theme::SEEDS.iter().map(|(s, n)| (s, *n))) {
                let c = Color32::from_rgb(seed[0], seed[1], seed[2]);
                if theme::swatch(ui, c, *seed == self.settings.seed, sc.on_surface).on_hover_text(name).clicked() {
                    self.settings.seed = *seed;
                    theme::apply(ctx, self.settings.seed, self.settings.dark);
                    self.settings.save();
                }
            }
        });
        ui.horizontal(|ui| {
            for (dark, lab) in [(false, "☀ Light"), (true, "🌙 Dark")] {
                if ui.selectable_label(self.settings.dark == dark, lab).clicked() {
                    self.settings.dark = dark;
                    theme::apply(ctx, self.settings.seed, dark);
                    self.settings.save();
                }
            }
        });
    }

    fn account_dialog(&mut self, ctx: &egui::Context) {
        if !self.account.open {
            return;
        }
        let sc = theme::scheme(ctx);
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut go = None;
        let mut disconnect = false;
        dialog(ctx, "1Claw account", |ui| {
            ui.set_width(430.0);
            if self.client.is_some() {
                ui.horizontal(|ui| {
                    chip(ui, &sc, "connected", Role::Success);
                    if let Some(l) = &self.live {
                        ui.label(RichText::new(format!("{} vaults · {} agents · {} policies", l.vaults.len(), l.agents.len(), l.policies.len())).color(sc.on_surface_variant));
                    }
                });
                ui.add_space(14.0);
                ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 40.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(sc.filled("Done")).clicked() {
                        close = true;
                    }
                    if ui.add(sc.text_button("Disconnect", sc.error)).clicked() {
                        disconnect = true;
                    }
                });
                return;
            }
            ui.label(RichText::new("Planning compares the file with your org, so it needs a 1Claw key. Editing and lint work offline.").color(sc.on_surface_variant));
            ui.add_space(10.0);
            field_label(ui, &sc, "API key");
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.account.key)
                    .password(true)
                    .hint_text("1ck_...")
                    .margin(Margin::symmetric(14, 10))
                    .desired_width(f32::INFINITY),
            );
            ui.checkbox(&mut self.settings.remember, "Remember me")
                .on_hover_text("Keeps the key in the settings file (plain text, readable only by you).");
            egui::CollapsingHeader::new(RichText::new("Advanced").color(sc.on_surface_variant)).show(ui, |ui| {
                field_label(ui, &sc, "API base URL");
                ui.add(egui::TextEdit::singleline(&mut self.settings.base_url).margin(Margin::symmetric(14, 10)).desired_width(f32::INFINITY));
            });
            if let Some(e) = &self.account.error {
                ui.add_space(6.0);
                egui::Frame::new().fill(sc.error_container).corner_radius(CornerRadius::same(12)).inner_margin(Margin::symmetric(12, 8)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(format!("⚠ {e}")).color(sc.on_error_container));
                });
            }
            ui.add_space(12.0);
            ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 40.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let ok = !self.account.key.trim().is_empty() && !self.account.busy;
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (ui.add_enabled(ok, sc.filled(if self.account.busy { "Connecting..." } else { "Connect" })).clicked() || enter) && ok {
                    go = Some(self.account.key.clone());
                }
                if ui.add(sc.text_button("Not now", sc.primary)).clicked() {
                    close = true;
                }
            });
        });
        if let Some(k) = go {
            self.connect(k, true);
        }
        if disconnect {
            self.client = None;
            self.live = None;
            self.plan = None;
            self.settings.api_key.clear();
            self.settings.save();
        }
        if close {
            self.account.open = false;
            self.settings.save();
        }
    }

    fn snackbar(&mut self, ctx: &egui::Context) {
        let Some(t) = &self.toast else { return };
        if t.at.elapsed() >= Duration::from_secs(if t.error { 8 } else { 5 }) {
            self.toast = None;
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(250));
        let sc = theme::scheme(ctx);
        let (bg, fg) = if t.error { (sc.error_container, sc.on_error_container) } else { (sc.on_surface, sc.surface) };
        let mut dismiss = false;
        egui::Area::new(egui::Id::new("snackbar"))
            .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -20.0])
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::new().fill(bg).corner_radius(CornerRadius::same(10)).inner_margin(Margin::symmetric(16, 12)).shadow(ctx.style().visuals.popup_shadow).show(ui, |ui| {
                    ui.set_max_width(560.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&t.text).color(fg));
                        ui.add_space(12.0);
                        if ui.add(sc.text_button("Dismiss", if t.error { sc.error } else { sc.primary_container })).clicked() {
                            dismiss = true;
                        }
                    });
                });
            });
        if dismiss {
            self.toast = None;
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(m) = self.rx.try_recv() {
            self.handle(m);
        }
        if !self.sized {
            self.sized = true;
            let r = ctx.screen_rect();
            if r.width() < 900.0 || r.height() < 540.0 {
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(1280.0, 800.0)));
            }
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::S)) {
            self.save();
        }
        self.recheck();

        self.top_bar(ctx);
        crate::ui::show(self, ctx);
        self.account_dialog(ctx);
        self.snackbar(ctx);
    }
}
